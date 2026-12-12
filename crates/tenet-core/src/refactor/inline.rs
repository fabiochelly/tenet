//! Intégrer une méthode (ou une fonction) : chaque appel, ou celui sous le curseur, reçoit le
//! corps, paramètres remplacés par les arguments (ou par une variable quand l'argument est
//! une expression lue plusieurs fois), variables locales renommées si l'appelant a les mêmes,
//! `$this` remplacé par le receveur. Un `return` final devient la valeur de l'appel ; les
//! autres cas (plusieurs `return`, récursion, générateur…) sont refusés.

use super::members::{removal, whole_lines, with_doc};
use super::*;

/// Ce qu'une occurrence du corps devient.
#[derive(Clone, Debug)]
enum Sub {
    /// Un paramètre ou une variable locale.
    Var(String),
    /// `$this`, `this`, `self`.
    This,
}

/// Un morceau du corps et ses occurrences à remplacer (positions relatives au texte).
#[derive(Clone, Debug, Default)]
struct Tpl {
    text: String,
    /// (plage, ce qu'elle devient, l'emplacement accepte n'importe quelle expression,
    /// dans une chaîne).
    subs: Vec<(Range<usize>, Sub, bool, bool)>,
}

#[derive(Clone, Debug)]
struct IParam {
    name: String,
    default: Option<String>,
    /// Affecté dans le corps, capturé par une closure : il lui faut une vraie variable.
    needs_var: bool,
    in_use_clause: bool,
}

/// La méthode à intégrer, analysée une fois pour tous ses appels.
#[derive(Clone, Debug)]
pub struct InlineSource {
    pub lang: Language,
    pub name: String,
    pub class: Option<String>,
    pub is_method: bool,
    params: Vec<IParam>,
    stmts: Option<Tpl>,
    result: Option<(Tpl, bool)>,
    /// Le nom du receveur dans le corps (`$this`, `this`, `self`).
    this_name: Option<String>,
    uses_scope: bool,
    uses_private: bool,
    /// Variables locales du corps (hors paramètres), et celles capturées par une closure.
    locals: Vec<String>,
    captured: Vec<String>,
    /// Les lignes (à partir de 0) de la déclaration, et ce qu'on retire pour la supprimer.
    pub lines: Range<usize>,
    pub decl_range: Range<usize>,
    pub name_range: Range<usize>,
}

fn call_kind(f: Fam, k: &str) -> bool {
    match f {
        Fam::Php => matches!(k, "function_call_expression" | "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression"),
        Fam::Js => k == "call_expression",
        Fam::Py => k == "call",
    }
}

fn same_name(f: Fam, a: &str, b: &str) -> bool {
    if f == Fam::Php { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// La déclaration de fonction ou de méthode dont le curseur est sur l'en-tête.
fn decl_at<'a>(root: Node<'a>, pos: usize) -> Option<Node<'a>> {
    let n = root.descendant_for_byte_range(pos, pos)?;
    let d = ancestors_in(root, n).find(|a| is_decl(a.kind()))?;
    d.child_by_field_name("body").is_none_or(|b| pos <= b.start_byte()).then_some(d)
}

/// Le curseur est-il sur l'en-tête d'une fonction ou sur un appel ? (Alt-Entrée.)
pub fn inline_offered(lang: Language, root: Node, src: &[u8], pos: usize) -> bool {
    fam(lang).is_some() && (decl_at(root, pos).is_some_and(|d| d.child_by_field_name("body").is_some()) || called_name_at(lang, root, src, pos).is_some())
}

/// La méthode à intégrer, depuis l'en-tête de sa déclaration sous le curseur.
pub fn inline_source(lang: Language, root: Node, src: &[u8], pos: usize) -> Res<InlineSource> {
    fam(lang).ok_or("Langage non pris en charge")?;
    let d = decl_at(root, pos).ok_or("Placez le curseur sur une méthode ou sur un appel")?;
    analyze(lang, root, src, d)
}

/// La méthode à intégrer, déclarée à cette ligne (fichier trouvé par l'index).
pub fn inline_source_on_line(lang: Language, root: Node, src: &[u8], line: usize, name: &str) -> Res<InlineSource> {
    let sig = signature_on_line(lang, root, src, line, name).ok_or("Déclaration introuvable")?;
    let n = root.descendant_for_byte_range(sig.name_range.start, sig.name_range.start).ok_or("Déclaration introuvable")?;
    let d = ancestors_in(root, n).find(|a| is_decl(a.kind())).ok_or("Déclaration introuvable")?;
    analyze(lang, root, src, d)
}

fn has_kind(n: Node, pred: &dyn Fn(Node) -> bool, skip_functions: Option<Fam>) -> bool {
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if pred(x) {
            return true;
        }
        if let Some(f) = skip_functions
            && x.id() != n.id()
            && is_function(f, x.kind())
        {
            continue;
        }
        let mut c = x.walk();
        stack.extend(x.children(&mut c));
    }
    false
}

fn analyze(lang: Language, root: Node, src: &[u8], d: Node) -> Res<InlineSource> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let sig = signature_of(f, d, src).ok_or("Placez le curseur sur une méthode ou sur un appel")?;
    let body = d.child_by_field_name("body").ok_or("La méthode n'a pas de corps")?;
    if sig.constructor {
        return Err("Un constructeur ne s'intègre pas");
    }
    if f == Fam::Py
        && let Some(dd) = d.parent().filter(|p| p.kind() == "decorated_definition")
        && named_children(dd).iter().filter(|c| c.kind() == "decorator").any(|c| !matches!(text(*c, src).trim_start_matches('@').trim(), "staticmethod" | "classmethod"))
    {
        return Err("La méthode a des décorateurs");
    }
    // Paramètres.
    let mut params = Vec::new();
    for p in &sig.params {
        let t = p.text.trim();
        if t.contains("...") || t.starts_with('*') {
            return Err("La méthode a un paramètre variadique");
        }
        if f == Fam::Php && (t.contains('&') || ["public ", "protected ", "private ", "readonly "].iter().any(|v| t.starts_with(v))) {
            return Err("La méthode a un paramètre par référence ou promu");
        }
        if f == Fam::Js && (t.starts_with('{') || t.starts_with('[')) {
            return Err("La méthode a un paramètre déstructuré");
        }
        params.push(IParam { name: p.name.clone(), default: p.default.clone(), needs_var: false, in_use_clause: false });
    }
    // Le corps : ses instructions, le `return` final à part.
    let mut kids: Vec<Node> = {
        let mut c = body.walk();
        body.named_children(&mut c).collect()
    };
    if f == Fam::Py && kids.first().is_some_and(|k| k.kind() == "expression_statement" && k.named_child(0).is_some_and(|s| s.kind() == "string")) {
        kids.remove(0);
    }
    let code: Vec<Node> = kids.iter().copied().filter(|k| k.kind() != "comment").collect();
    let returns = returns_in(f, &code);
    let last = code.last().copied();
    let final_return = last.filter(|l| l.kind() == "return_statement");
    match (returns.len(), final_return) {
        (0, _) => {}
        (1, Some(r)) if returns[0].id() == r.id() => {}
        (1, _) => return Err("Le return n'est pas à la fin de la méthode"),
        _ => return Err("La méthode a plusieurs return"),
    }
    if has_kind(body, &|x| matches!(x.kind(), "yield_expression" | "yield"), Some(f)) {
        return Err("La méthode est un générateur");
    }
    let name = sig.name.clone();
    if has_kind(body, &|x| call_kind(f, x.kind()) && callee_name(f, x, src).is_some_and(|c| same_name(f, c, &name)), None) {
        return Err("La méthode est récursive");
    }
    match f {
        Fam::Php => {
            if has_kind(body, &|x| matches!(x.kind(), "static_variable_declaration" | "global_declaration") || x.kind() == "function_call_expression" && x.child_by_field_name("function").is_some_and(|fun| matches!(text(fun, src).to_ascii_lowercase().as_str(), "func_get_args" | "func_num_args" | "func_get_arg" | "compact" | "extract" | "get_defined_vars")), Some(f)) {
                return Err("La méthode utilise func_get_args(), compact(), static ou global");
            }
        }
        Fam::Js => {
            if has_kind(body, &|x| x.kind() == "identifier" && text(x, src) == "arguments", Some(f)) {
                return Err("La fonction utilise arguments");
            }
        }
        Fam::Py => {
            if has_kind(body, &|x| matches!(x.kind(), "global_statement" | "nonlocal_statement"), Some(f)) {
                return Err("La méthode utilise global ou nonlocal");
            }
        }
    }
    let uses_scope = has_kind(
        body,
        &|x| match f {
            Fam::Php => x.kind() == "relative_scope",
            Fam::Js => x.kind() == "super",
            Fam::Py => x.kind() == "identifier" && text(x, src) == "super",
        },
        None,
    );
    let this_name = match f {
        Fam::Php if sig.is_method => Some("$this".to_string()),
        Fam::Js if sig.is_method => Some("this".to_string()),
        Fam::Py => sig.receiver.as_ref().map(|r| param_name(f, r)),
        _ => None,
    };
    // Membres non publics de la classe, cités par le corps.
    let mut private: Vec<String> = Vec::new();
    if let Some(c) = class_of(f, d).filter(|c| c.id() != d.id())
        && f == Fam::Php
        && let Some(cb) = c.child_by_field_name("body")
    {
        for m in named_children(cb) {
            let mut vc = m.walk();
            let vis = m.children(&mut vc).find(|x| x.kind() == "visibility_modifier").map(|v| text(v, src).to_ascii_lowercase());
            if !vis.is_some_and(|v| v == "private" || v == "protected") {
                continue;
            }
            match m.kind() {
                "method_declaration" => private.extend(m.child_by_field_name("name").map(|n| text(n, src).to_ascii_lowercase())),
                "property_declaration" => private.extend(named_children(m).into_iter().filter(|e| e.kind() == "property_element").filter_map(|e| e.child_by_field_name("name")).map(|v| text(v, src).trim_start_matches('$').to_ascii_lowercase())),
                "const_declaration" => private.extend(named_children(m).into_iter().filter(|e| e.kind() == "const_element").filter_map(|e| e.named_child(0)).map(|v| text(v, src).to_ascii_lowercase())),
                _ => {}
            }
        }
    }
    let uses_private = has_kind(
        body,
        &|x| match f {
            Fam::Php => matches!(x.kind(), "member_access_expression" | "member_call_expression" | "nullsafe_member_access_expression" | "nullsafe_member_call_expression") && x.child_by_field_name("object").is_some_and(|o| text(o, src) == "$this") && x.child_by_field_name("name").is_some_and(|n| private.contains(&text(n, src).to_ascii_lowercase())),
            Fam::Js => x.kind() == "private_property_identifier",
            Fam::Py => false,
        },
        None,
    );
    // Les morceaux : instructions (sans le return final), valeur rendue.
    let stmt_nodes: Vec<Node> = kids.iter().copied().filter(|k| final_return.is_none_or(|r| r.id() != k.id())).collect();
    let stmts_range = match (stmt_nodes.first(), stmt_nodes.iter().rev().find(|k| k.kind() != "comment").or(stmt_nodes.last())) {
        (Some(a), Some(b)) => Some(line_start(src, a.start_byte())..b.end_byte()),
        _ => None,
    };
    let result_node = final_return.and_then(|r| r.named_child(0)).filter(|v| v.kind() != "comment");
    let result_node = match result_node {
        // `return (a, b)` en Python reste un tuple : la valeur telle qu'écrite.
        Some(v) if f == Fam::Py && v.kind() == "expression_list" => Some(v),
        v => v,
    };
    let mut stmts = stmts_range.clone().map(|r| Tpl { text: slice(src, r).to_string(), subs: Vec::new() });
    let mut result = result_node.map(|v| (Tpl { text: text(v, src).to_string(), subs: Vec::new() }, atomic(f, v.kind())));
    let mut place = |r: Range<usize>, sub: Sub, whole: bool, in_str: bool| {
        if let (Some(sr), Some(t)) = (&stmts_range, stmts.as_mut())
            && sr.contains(&r.start)
        {
            t.subs.push((r.start - sr.start..r.end - sr.start, sub, whole, in_str));
        } else if let (Some(v), Some((t, _))) = (result_node, result.as_mut())
            && v.byte_range().contains(&r.start)
        {
            t.subs.push((r.start - v.start_byte()..r.end - v.start_byte(), sub, whole, in_str));
        }
    };
    let vars = variables(f, d, src);
    let body_range = body.byte_range();
    let mut locals = Vec::new();
    let mut captured = Vec::new();
    for (vname, occs) in &vars {
        let in_body: Vec<&Occ> = occs.iter().filter(|o| body_range.contains(&o.node.start_byte())).collect();
        if in_body.is_empty() {
            continue;
        }
        let param = params.iter().position(|p| p.name == *vname);
        let local_decl = match f {
            Fam::Php => true,
            _ => in_body.iter().any(|o| o.access != Access::Read),
        };
        if param.is_none() && !local_decl {
            continue;
        }
        if this_name.as_deref() == Some(*vname) {
            continue;
        }
        for o in &in_body {
            let parent = o.node.parent();
            let in_use = f == Fam::Php && parent.is_some_and(|p| p.kind() == "anonymous_function_use_clause" || p.kind() == "by_ref" && p.parent().is_some_and(|g| g.kind() == "anonymous_function_use_clause"));
            let in_str = f == Fam::Php && ancestors_in(root, o.node).take(3).any(|a| matches!(a.kind(), "encapsed_string" | "heredoc_body" | "heredoc"));
            if let Some(i) = param {
                if o.access != Access::Read {
                    params[i].needs_var = true;
                }
                if in_use {
                    params[i].needs_var = true;
                    params[i].in_use_clause = true;
                }
            } else if in_use && !captured.contains(&vname.to_string()) {
                captured.push(vname.to_string());
            }
            if f == Fam::Js && o.node.kind() == "shorthand_property_identifier" {
                // `{ a }` : écrit `{ a: valeur }` au remplacement.
                place(o.node.byte_range(), Sub::Var(format!("{{{vname}}}")), true, false);
                continue;
            }
            place(o.node.byte_range(), Sub::Var(vname.to_string()), whole_value_context(f, o.node), in_str);
        }
        if param.is_none() {
            locals.push(vname.to_string());
        }
    }
    // Le receveur.
    if let Some(this) = &this_name {
        let mut stack = vec![body];
        while let Some(x) = stack.pop() {
            let is_this = match f {
                Fam::Php => x.kind() == "variable_name" && text(x, src) == "$this",
                Fam::Js => x.kind() == "this",
                Fam::Py => x.kind() == "identifier" && text(x, src) == this && !x.parent().is_some_and(|p| p.kind() == "attribute" && field_is(p, "attribute", x)),
            };
            if is_this {
                place(x.byte_range(), Sub::This, false, false);
                continue;
            }
            // Une fonction JS ordinaire a son propre `this`.
            if f == Fam::Js && x.id() != body.id() && matches!(x.kind(), "function_expression" | "function_declaration" | "generator_function" | "class") {
                continue;
            }
            let mut c = x.walk();
            stack.extend(x.named_children(&mut c));
        }
    }
    for t in stmts.iter_mut().chain(result.iter_mut().map(|(t, _)| t)) {
        t.subs.sort_by_key(|s| s.0.start);
    }
    locals.sort();
    let start = with_doc(src, d.parent().filter(|p| matches!(p.kind(), "decorated_definition" | "export_statement")).unwrap_or(d));
    let whole = d.parent().filter(|p| matches!(p.kind(), "decorated_definition" | "export_statement")).unwrap_or(d);
    Ok(InlineSource {
        lang,
        name,
        class: sig.class.clone(),
        is_method: sig.is_method,
        params,
        stmts,
        result,
        this_name,
        uses_scope,
        uses_private,
        locals,
        captured,
        lines: whole.start_position().row..whole.end_position().row + 1,
        decl_range: removal(src, whole_lines(src, start, whole.end_byte())),
        name_range: sig.name_range.clone(),
    })
}

/// Les appels de la méthode dans un texte (par le nom : pour les tests, et sans index).
pub fn call_positions(lang: Language, root: Node, src: &[u8], s: &InlineSource) -> Vec<usize> {
    let Some(f) = fam(lang) else { return Vec::new() };
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if call_kind(f, n.kind())
            && let Some(nm) = callee_node(f, n)
            && same_name(f, last_ident(text(nm, src)), &s.name)
        {
            let is_member = !matches!(n.kind(), "function_call_expression") && !(f != Fam::Php && n.child_by_field_name("function").is_some_and(|x| x.kind() == "identifier"));
            if is_member == s.is_method {
                out.push(nm.end_byte() - last_ident(text(nm, src)).len());
            }
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    out.sort();
    out
}

fn callee_node<'a>(f: Fam, call: Node<'a>) -> Option<Node<'a>> {
    match (f, call.kind()) {
        (Fam::Php, "function_call_expression") => call.child_by_field_name("function"),
        (Fam::Php, _) => call.child_by_field_name("name"),
        (Fam::Js, _) => call.child_by_field_name("function").map(|c| if c.kind() == "member_expression" { c.child_by_field_name("property").unwrap_or(c) } else { c }),
        (Fam::Py, _) => call.child_by_field_name("function").map(|c| if c.kind() == "attribute" { c.child_by_field_name("attribute").unwrap_or(c) } else { c }),
    }
}

/// Un argument qu'on peut recopier à chaque usage : variable ou littéral.
fn simple_arg(f: Fam, n: Node, src: &[u8]) -> bool {
    match f {
        Fam::Php => matches!(n.kind(), "variable_name" | "integer" | "float" | "boolean" | "null" | "class_constant_access_expression") || n.kind() == "string" && !text(n, src).contains('$') || n.kind() == "name" && matches!(text(n, src).to_ascii_lowercase().as_str(), "true" | "false" | "null"),
        Fam::Js => matches!(n.kind(), "identifier" | "number" | "string" | "true" | "false" | "null" | "undefined" | "this"),
        Fam::Py => matches!(n.kind(), "identifier" | "integer" | "float" | "true" | "false" | "none") || n.kind() == "string" && !text(n, src).starts_with(['f', 'F']),
    }
}

/// Les nœuds de l'appel à l'instruction : l'appel est-il évalué à coup sûr, une fois, juste
/// avant elle ? (Sinon on ne peut pas sortir du code devant l'instruction.)
fn evaluated_once(f: Fam, root: Node, call: Node, stmt: Node) -> bool {
    let path: Vec<Node> = ancestors_in(root, call).take_while(|a| a.id() != stmt.id()).collect();
    let mut child = call;
    for p in path.iter().skip(1).copied().chain(std::iter::once(stmt)) {
        let k = p.kind();
        let ok = match k {
            "if_statement" => field_is(p, "condition", child),
            "foreach_statement" => p.named_child(0).is_some_and(|c| c.id() == child.id()),
            "for_in_statement" | "for_statement" if f != Fam::Php => field_is(p, "right", child),
            "while_statement" | "do_statement" | "for_statement" | "else_clause" | "else_if_clause" | "elif_clause" | "match_conditional_expression" | "match_default_expression" | "list_comprehension" | "dictionary_comprehension" | "set_comprehension" | "generator_expression" => false,
            "binary_expression" => !(field_is(p, "right", child) && p.child_by_field_name("operator").is_some_and(|o| matches!(o.kind(), "&&" | "||" | "??" | "and" | "or" | "xor"))),
            "boolean_operator" => !field_is(p, "right", child),
            "conditional_expression" if f == Fam::Py => named_children(p).get(1).is_some_and(|c| c.id() == child.id()),
            "conditional_expression" | "ternary_expression" => field_is(p, "condition", child),
            "switch_statement" | "match_expression" => field_is(p, "condition", child) || field_is(p, "value", child),
            k if is_function(f, k) => false,
            k if is_block(f, k) => false,
            _ => true,
        };
        if !ok {
            return false;
        }
        child = p;
    }
    true
}

/// Intègre l'appel dont le nom commence à `pos` : un remplacement.
pub fn inline_call(lang: Language, root: Node, src: &[u8], s: &InlineSource, pos: usize) -> Res<(Range<usize>, String)> {
    inline_call_at(lang, root, src, s, pos).map(|d| (d.range, d.text))
}

/// Un appel intégré : le remplacement, et de quoi recaler les autres appels du texte.
struct Inlined {
    range: Range<usize>,
    text: String,
    /// Où commence l'ancienne instruction dans `text` (code inséré devant elle).
    head: Option<usize>,
    call: Range<usize>,
    /// La longueur de ce qui remplace l'appel dans l'instruction.
    value_len: usize,
}

/// [`inline_call`], avec de quoi recaler les autres appels.
fn inline_call_at(lang: Language, root: Node, src: &[u8], s: &InlineSource, pos: usize) -> Res<Inlined> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let n = root.descendant_for_byte_range(pos, pos).ok_or("Pas d'appel ici")?;
    let call = ancestors_in(root, n)
        .take(5)
        .find(|a| call_kind(f, a.kind()) && callee_node(f, *a).is_some_and(|c| c.byte_range().contains(&pos) && same_name(f, last_ident(text(c, src)), &s.name)))
        .ok_or("Pas d'appel ici")?;
    if call.kind() == "nullsafe_member_call_expression" || f == Fam::Js && call.child_by_field_name("function").is_some_and(|x| text(x, src).contains("?.")) {
        return Err("Appel nullsafe (?->) : intégration impossible");
    }
    // Le receveur.
    let receiver: Option<Node> = match (f, call.kind()) {
        (Fam::Php, "member_call_expression") => call.child_by_field_name("object"),
        (Fam::Php, _) => None,
        (Fam::Js, _) => call.child_by_field_name("function").filter(|x| x.kind() == "member_expression").and_then(|m| m.child_by_field_name("object")),
        (Fam::Py, _) => call.child_by_field_name("function").filter(|x| x.kind() == "attribute").and_then(|m| m.child_by_field_name("object")),
    };
    let static_call = call.kind() == "scoped_call_expression";
    let caller_class = class_of(f, call).and_then(|c| c.child_by_field_name("name")).map(|n| text(n, src).to_string());
    let same_class = caller_class.is_some() && caller_class.as_deref().map(|c| c.to_ascii_lowercase()) == s.class.as_deref().map(|c| c.to_ascii_lowercase());
    let caller_this = match f {
        Fam::Php => "$this".to_string(),
        Fam::Js => "this".to_string(),
        Fam::Py => ancestors_in(root, call).find(|a| a.kind() == "function_definition").and_then(|d| d.child_by_field_name("parameters")).and_then(|p| p.named_child(0)).map(|p| text(p, src).to_string()).unwrap_or_else(|| "self".into()),
    };
    let receiver_is_this = receiver.is_some_and(|r| text(r, src) == caller_this) && same_class;
    if s.uses_scope && !same_class {
        return Err("La méthode utilise self::, static::, parent:: ou super, et l'appel est hors de sa classe");
    }
    if s.uses_private && !receiver_is_this && !same_class {
        return Err("La méthode utilise des membres privés, et l'appel est hors de sa classe");
    }
    let this_used = s.stmts.iter().chain(s.result.iter().map(|(t, _)| t)).flat_map(|t| t.subs.iter()).filter(|x| matches!(x.1, Sub::This)).count();
    // `self::m()`, `static::m()` dans la classe : le receveur reste `$this`.
    let own_static = static_call && same_class && call.child_by_field_name("scope").is_some_and(|sc| matches!(text(sc, src).to_ascii_lowercase().as_str(), "self" | "static"));
    if this_used > 0 && receiver.is_none() && !own_static && !(f == Fam::Py && s.this_name.as_deref() == Some("cls")) {
        return Err("L'appel n'a pas de receveur, et la méthode utilise $this");
    }
    // Les arguments.
    let args = call.child_by_field_name("arguments").ok_or("Pas d'appel ici")?;
    let mut positional: Vec<Node> = Vec::new();
    let mut named: Vec<(String, Node)> = Vec::new();
    for a in named_children(args) {
        match (f, a.kind()) {
            (Fam::Php, "variadic_unpacking") | (Fam::Js, "spread_element") | (Fam::Py, "list_splat" | "dictionary_splat") => return Err("Argument déplié : intégration impossible"),
            (Fam::Php, "argument") => {
                let t = text(a, src);
                if t.starts_with("...") {
                    return Err("Argument déplié : intégration impossible");
                }
                let value = a.named_children(&mut a.walk()).last().ok_or("Pas d'appel ici")?;
                if let Some(nm) = a.child_by_field_name("name") {
                    named.push((format!("${}", text(nm, src)), value));
                } else {
                    if !named.is_empty() {
                        return Err("Argument positionnel après un argument nommé");
                    }
                    positional.push(value);
                }
            }
            (Fam::Py, "keyword_argument") => {
                let (Some(k), Some(v)) = (a.child_by_field_name("name"), a.child_by_field_name("value")) else { return Err("Pas d'appel ici") };
                named.push((text(k, src).to_string(), v));
            }
            _ => {
                if !named.is_empty() {
                    return Err("Argument positionnel après un argument nommé");
                }
                positional.push(a);
            }
        }
    }
    if positional.len() > s.params.len() {
        return Err("Trop d'arguments");
    }
    // L'instruction qui contient l'appel.
    let stmt = ancestors_in(root, call).find(|a| a.parent().is_some_and(|p| is_block(f, p.kind()))).ok_or("Pas d'instruction autour de l'appel")?;
    let scope = scope_of(f, call);
    // Les variables de l'appelant (pas celles des fonctions imbriquées, en Python et en JS).
    let mut caller_vars = variables(f, scope, src);
    caller_vars.retain(|_, occs| occs.iter().any(|o| scope_of(f, o.node).id() == scope.id()));
    let mut taken: HashSet<String> = caller_vars.keys().map(|k| k.to_string()).collect();
    for p in &s.params {
        taken.insert(p.name.clone());
    }
    for l in &s.locals {
        taken.insert(l.clone());
    }
    // Variables locales du corps renommées si l'appelant a les mêmes.
    let mut rename: HashMap<String, String> = HashMap::new();
    for l in &s.locals {
        if caller_vars.contains_key(l.as_str()) {
            if s.captured.contains(l) {
                return Err("Une closure de la méthode capture une variable à renommer");
            }
            let new = free_name(l, &|n: &str| taken.contains(n));
            taken.insert(new.clone());
            rename.insert(l.clone(), new);
        }
    }
    let decl_kw = |n: &str, v: &str, written: bool| -> String {
        match f {
            Fam::Php => format!("{n} = {v};"),
            Fam::Js if written => format!("let {n} = {v};"),
            Fam::Js => format!("const {n} = {v};"),
            Fam::Py => format!("{n} = {v}"),
        }
    };
    let mut temps: Vec<String> = Vec::new();
    // Paramètres : (texte de remplacement, il faut des parenthèses s'il est complexe).
    let mut values: HashMap<String, (String, bool)> = HashMap::new();
    let uses_of = |name: &str| s.stmts.iter().chain(s.result.iter().map(|(t, _)| t)).flat_map(|t| t.subs.iter()).filter(|x| matches!(&x.1, Sub::Var(v) if v == name || v.trim_matches(['{', '}']) == name)).count();
    let in_string = |name: &str| s.stmts.iter().chain(s.result.iter().map(|(t, _)| t)).flat_map(|t| t.subs.iter()).any(|x| x.3 && matches!(&x.1, Sub::Var(v) if v == name));
    for p in &s.params {
        let bare = p.name.trim_start_matches('$');
        let arg: Option<Node> = positional.get(values.len()).copied().or_else(|| named.iter().find(|(k, _)| k == &p.name || k.trim_start_matches('$') == bare).map(|(_, v)| *v));
        let (atext, simple, atom, is_var) = match arg {
            Some(a) => (text(a, src).to_string(), simple_arg(f, a, src), atomic(f, a.kind()), var_name(f, a, src).is_some()),
            None => match &p.default {
                Some(d) => (d.clone(), true, true, false),
                None => return Err("Argument manquant"),
            },
        };
        let n = uses_of(&p.name);
        let needs_var = p.needs_var || (in_string(&p.name) && !is_var);
        let direct = !needs_var && (simple || n == 1) || n == 0 && simple;
        if p.needs_var && is_var && atext == p.name && !p.in_use_clause {
            values.insert(p.name.clone(), (atext, false));
            continue;
        }
        if direct {
            values.insert(p.name.clone(), (atext, !atom));
            continue;
        }
        // Une variable : le nom du paramètre, sauf s'il est pris.
        let tname = if caller_vars.contains_key(p.name.as_str()) && !(is_var && atext == p.name) { free_name(&p.name, &|x: &str| taken.contains(x)) } else { p.name.clone() };
        if p.in_use_clause && tname != p.name {
            return Err("Une closure de la méthode capture un paramètre à renommer");
        }
        taken.insert(tname.clone());
        if !(is_var && atext == tname) {
            temps.push(decl_kw(&tname, &atext, p.needs_var));
        }
        values.insert(p.name.clone(), (tname, false));
    }
    // Le receveur : recopié, ou dans une variable s'il est complexe et cité plusieurs fois.
    let this_text: String = match receiver {
        Some(_) if receiver_is_this => caller_this.clone(),
        Some(r) => {
            let t = text(r, src).to_string();
            if this_used > 1 && !simple_arg(f, r, src) && !matches!(r.kind(), "member_access_expression" | "member_expression" | "attribute") {
                let base = match f {
                    Fam::Php => "$object",
                    _ => "obj",
                };
                let tname = free_name(base, &|x: &str| taken.contains(x));
                taken.insert(tname.clone());
                temps.push(decl_kw(&tname, &t, false));
                tname
            } else if atomic(f, r.kind()) {
                t
            } else {
                format!("({t})")
            }
        }
        None if own_static => caller_this.clone(),
        None => match (f, call.kind()) {
            (Fam::Php, "scoped_call_expression") => text(call.child_by_field_name("scope").ok_or("Pas d'appel ici")?, src).to_string(),
            _ => caller_this.clone(),
        },
    };
    let render = |t: &Tpl| -> String {
        let mut out = t.text.clone();
        for (r, sub, whole, _) in t.subs.iter().rev() {
            let rep = match sub {
                Sub::This => this_text.clone(),
                Sub::Var(v) if v.starts_with('{') => {
                    let name = v.trim_matches(['{', '}']);
                    match values.get(name) {
                        Some((val, _)) if val != name => format!("{name}: {val}"),
                        _ => rename.get(name).map_or(name.to_string(), |nn| format!("{name}: {nn}")),
                    }
                }
                Sub::Var(v) => match values.get(v) {
                    Some((val, complex)) if *complex && !*whole => format!("({val})"),
                    Some((val, _)) => val.clone(),
                    None => rename.get(v).cloned().unwrap_or_else(|| v.clone()),
                },
            };
            out.replace_range(r.clone(), &rep);
        }
        out
    };
    let body_text = s.stmts.as_ref().map(&render);
    let result_text = s.result.as_ref().map(|(t, atom)| (render(t), *atom));
    let mut prefix_lines: Vec<String> = temps;
    if let Some(b) = body_text.filter(|b| !b.trim().is_empty()) {
        prefix_lines.push(b);
    }
    let indent = indent_at(src, stmt.start_byte());
    let prefix = if prefix_lines.is_empty() {
        String::new()
    } else {
        let joined = prefix_lines.iter().map(|l| super::members::reindent_text(l, &indent)).collect::<Vec<_>>().join("\n");
        joined.trim_start().to_string()
    };
    // Le cas de l'appel : une instruction à lui seul, ou une valeur dans une expression.
    let expr_stmt = stmt.kind() == "expression_statement" && named_children(stmt).first().is_some_and(|e| e.id() == call.id());
    if !prefix.is_empty() && !evaluated_once(f, root, call, stmt) {
        return Err("L'appel est dans une condition ou une boucle : intégration impossible");
    }
    if !prefix.is_empty() && !starts_line(src, stmt.start_byte()) {
        return Err("L'instruction n'est pas seule sur sa ligne");
    }
    if expr_stmt {
        // La valeur rendue, si elle fait quelque chose, reste en instruction.
        let tail = match &result_text {
            Some((r, atom)) if !*atom || r.contains('(') => Some(match f {
                Fam::Py => r.clone(),
                _ => format!("{r};"),
            }),
            _ => None,
        };
        let new = match (prefix.is_empty(), tail) {
            (true, None) => return Ok(Inlined { range: statement_lines(src, stmt), text: String::new(), head: None, call: call.byte_range(), value_len: 0 }),
            (true, Some(t)) => t,
            (false, None) => prefix,
            (false, Some(t)) => format!("{prefix}\n{indent}{t}"),
        };
        return Ok(Inlined { range: stmt.byte_range(), text: new, head: None, call: call.byte_range(), value_len: 0 });
    }
    let Some((value, atom)) = result_text else {
        return Err("La méthode ne rend pas de valeur");
    };
    let value = if atom || whole_value_context(f, call) || value.trim().is_empty() { value } else { format!("({value})") };
    if prefix.is_empty() {
        return Ok(Inlined { range: call.byte_range(), value_len: value.len(), text: value, head: None, call: call.byte_range() });
    }
    let mut stmt_text = text(stmt, src).to_string();
    let (a, b) = (call.start_byte() - stmt.start_byte(), call.end_byte() - stmt.start_byte());
    stmt_text.replace_range(a..b, &value);
    let head = prefix.len() + 1 + indent.len();
    Ok(Inlined { range: stmt.byte_range(), text: format!("{prefix}\n{indent}{stmt_text}"), head: Some(head), call: call.byte_range(), value_len: value.len() })
}

/// Intègre les appels aux positions données (débuts des noms) d'un texte, dans l'ordre ;
/// rend le nouveau texte, le nombre d'appels intégrés et les refus (position, raison).
pub fn inline_all(lang: Language, text_: &str, s: &InlineSource, positions: &[usize]) -> (String, usize, Vec<(usize, &'static str)>) {
    let mut pos: Vec<usize> = positions.to_vec();
    pos.sort();
    pos.dedup();
    pos.reverse();
    let mut cur = text_.to_string();
    let mut done = 0;
    let mut refused = Vec::new();
    while let Some(p) = pos.pop() {
        let Some(tree) = parse(lang, &cur) else {
            refused.push((p, "Analyse impossible"));
            continue;
        };
        match inline_call_at(lang, tree.root_node(), cur.as_bytes(), s, p) {
            Ok(d) => {
                // Les appels suivants : décalés ; ceux qui étaient dans l'appel ont disparu.
                let grow = d.text.len() as isize - d.range.len() as isize;
                let mut kept = Vec::new();
                for q in pos.drain(..) {
                    let moved = if q >= d.range.end {
                        Some((q as isize + grow) as usize)
                    } else if q >= d.call.end
                        && let Some(h) = d.head
                    {
                        Some((q as isize + h as isize + d.value_len as isize - d.call.len() as isize) as usize)
                    } else {
                        None
                    };
                    match moved {
                        Some(m) => kept.push(m),
                        None => refused.push((q, "Appel imbriqué dans un autre appel")),
                    }
                }
                pos = kept;
                cur.replace_range(d.range, &d.text);
                done += 1;
            }
            Err(e) => refused.push((p, e)),
        }
    }
    (cur, done, refused)
}

/// Retire la déclaration de la méthode d'un texte (après intégration de ses appels).
pub fn remove_declaration(lang: Language, text_: &str, s: &InlineSource) -> Option<String> {
    let tree = parse(lang, text_)?;
    let root = tree.root_node();
    let src = text_.as_bytes();
    let f = fam(lang)?;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if is_decl(n.kind())
            && let Some(sig) = signature_of(f, n, src)
            && same_name(f, &sig.name, &s.name)
            && sig.class.as_deref().map(str::to_ascii_lowercase) == s.class.as_deref().map(str::to_ascii_lowercase)
        {
            let whole = n.parent().filter(|p| matches!(p.kind(), "decorated_definition" | "export_statement")).unwrap_or(n);
            let r = removal(src, whole_lines(src, with_doc(src, whole), whole.end_byte()));
            let mut out = text_.to_string();
            out.replace_range(r, "");
            return Some(out);
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    None
}
