//! Suppression sûre (Alt-Suppr) : la déclaration sous le curseur (fonction, méthode, classe,
//! propriété, constante, paramètre) et ce qu'il faut retirer pour la supprimer. La recherche
//! des usages est celle d'Alt-F7 (côté application) ; pour un paramètre, ses lectures dans le
//! corps comptent, et les appels perdent l'argument (comme « changer la signature »).

use super::members::{removal, whole_lines, with_doc};
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeleteKind {
    Function,
    Method,
    Class,
    Property,
    Constant,
    Parameter,
}

impl DeleteKind {
    /// Le genre, en français (clé de traduction).
    pub fn label(self) -> &'static str {
        match self {
            DeleteKind::Function => "la fonction",
            DeleteKind::Method => "la méthode",
            DeleteKind::Class => "la classe",
            DeleteKind::Property => "la propriété",
            DeleteKind::Constant => "la constante",
            DeleteKind::Parameter => "le paramètre",
        }
    }
}

/// Ce que la suppression sûre retire.
#[derive(Clone, Debug)]
pub struct DeleteTarget {
    pub kind: DeleteKind,
    /// Le nom (sans `$` pour une propriété ; avec pour un paramètre PHP).
    pub name: String,
    /// La classe qui le déclare (membre), ou la fonction (paramètre).
    pub class: Option<String>,
    pub name_range: Range<usize>,
    /// Les remplacements du fichier de la déclaration.
    pub edits: Edits,
    /// Les lignes (à partir de 0) de la déclaration : ses propres usages ne comptent pas.
    pub lines: Range<usize>,
    /// Paramètre : la fonction et son rang.
    pub signature: Option<Signature>,
    pub param: Option<usize>,
    /// Paramètre : ses usages dans le corps (octets).
    pub local_uses: Vec<Range<usize>>,
    /// Une classe seule dans son fichier : c'est le fichier qu'on supprime.
    pub whole_file: bool,
}

fn decl_kind(f: Fam, n: Node) -> Option<DeleteKind> {
    Some(match (f, n.kind()) {
        (Fam::Php, "method_declaration") | (Fam::Js, "method_definition") => DeleteKind::Method,
        (Fam::Php, "function_definition") | (Fam::Js, "function_declaration" | "generator_function_declaration") => DeleteKind::Function,
        (Fam::Py, "function_definition") => {
            if n.parent().and_then(|b| b.parent()).is_some_and(|c| c.kind() == "class_definition") || n.parent().is_some_and(|d| d.kind() == "decorated_definition" && d.parent().and_then(|b| b.parent()).is_some_and(|c| c.kind() == "class_definition")) {
                DeleteKind::Method
            } else {
                DeleteKind::Function
            }
        }
        (Fam::Php, "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration") | (Fam::Js, "class_declaration" | "abstract_class_declaration" | "interface_declaration") | (Fam::Py, "class_definition") => DeleteKind::Class,
        (Fam::Php, "property_element") | (Fam::Js, "field_definition" | "public_field_definition") => DeleteKind::Property,
        (Fam::Php, "const_element") if n.parent().and_then(|d| d.parent()).is_some_and(|l| l.kind() == "declaration_list") => DeleteKind::Constant,
        _ => return None,
    })
}

fn is_param(f: Fam, n: Node) -> bool {
    match f {
        Fam::Php => matches!(n.kind(), "simple_parameter" | "variadic_parameter" | "property_promotion_parameter"),
        Fam::Js => n.parent().is_some_and(|p| p.kind() == "formal_parameters") && matches!(n.kind(), "identifier" | "assignment_pattern" | "required_parameter" | "optional_parameter" | "rest_pattern"),
        Fam::Py => n.parent().is_some_and(|p| p.kind() == "parameters") && matches!(n.kind(), "identifier" | "default_parameter" | "typed_parameter" | "typed_default_parameter" | "list_splat_pattern" | "dictionary_splat_pattern"),
    }
}

/// La déclaration à supprimer sous le curseur : sur son nom ou dans son en-tête (pas dans le
/// corps d'une fonction ou d'une classe).
pub fn delete_target(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<DeleteTarget> {
    let f = fam(lang)?;
    // Juste après un nom, aussi.
    let after_name = pos > 0 && src.get(pos - 1).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80);
    for p in [pos, pos - usize::from(after_name)].into_iter().take(1 + usize::from(after_name)) {
        let Some(n) = root.descendant_for_byte_range(p, p) else { continue };
        for a in ancestors_in(root, n) {
            if is_param(f, a) {
                if let Some(t) = parameter(f, lang, root, src, a) {
                    return Some(t);
                }
                break;
            }
            let Some(kind) = decl_kind(f, a) else {
                // Dans un corps : rien au-dessus ne compte.
                if is_block(f, a.kind()) && !matches!(a.kind(), "program" | "module") || matches!(a.kind(), "declaration_list" | "class_body") {
                    break;
                }
                continue;
            };
            if let Some(b) = a.child_by_field_name("body")
                && b.start_byte() < p
                && p < b.end_byte()
            {
                break;
            }
            return declaration(f, lang, root, src, a, kind);
        }
    }
    None
}

fn parameter(f: Fam, lang: Language, root: Node, src: &[u8], p: Node) -> Option<DeleteTarget> {
    let decl = ancestors_in(root, p).find(|a| is_decl(a.kind()))?;
    let sig = signature_of(f, decl, src)?;
    let name = param_name(f, text(p, src));
    let idx = sig.params.iter().position(|x| x.name == name)?;
    let params: Vec<NewParam> = sig.params.iter().enumerate().filter(|(i, _)| *i != idx).map(|(i, x)| NewParam { origin: Some(i), text: x.text.clone(), value: String::new() }).collect();
    let edits = change_signature_declaration(lang, root, src, &sig, &sig.name, &params);
    let mut local_uses = Vec::new();
    if let Some(body) = sig.body_range.clone() {
        let vars = variables(f, decl, src);
        for o in vars.get(name.as_str()).into_iter().flatten() {
            if body.contains(&o.node.start_byte()) {
                local_uses.push(o.node.byte_range());
            }
        }
    }
    let name_node = p.child_by_field_name("name").unwrap_or(p);
    Some(DeleteTarget {
        kind: DeleteKind::Parameter,
        name,
        class: Some(sig.name.clone()),
        name_range: name_node.byte_range(),
        edits,
        lines: p.start_position().row..p.end_position().row + 1,
        signature: Some(sig),
        param: Some(idx),
        local_uses,
        whole_file: false,
    })
}

fn declaration(f: Fam, lang: Language, root: Node, src: &[u8], a: Node, kind: DeleteKind) -> Option<DeleteTarget> {
    let name_node = match kind {
        DeleteKind::Property if f == Fam::Php => a.child_by_field_name("name").or_else(|| a.named_child(0))?,
        DeleteKind::Property => a.child_by_field_name("property").or_else(|| a.child_by_field_name("name"))?,
        DeleteKind::Constant => a.named_child(0)?,
        _ => a.child_by_field_name("name")?,
    };
    let name = text(name_node, src).trim_start_matches(if kind == DeleteKind::Property { "$" } else { "" }).to_string();
    let class = class_of(f, a).filter(|c| c.id() != a.id()).and_then(|c| c.child_by_field_name("name")).map(|n| text(n, src).to_string());
    // Le nœud qui porte la déclaration entière (décorateurs, export, liste d'éléments).
    let mut whole = a;
    if let Some(p) = a.parent()
        && matches!(p.kind(), "decorated_definition" | "export_statement")
    {
        whole = p;
    }
    let mut edits = Vec::new();
    if matches!(kind, DeleteKind::Property | DeleteKind::Constant) && f == Fam::Php {
        let list = a.parent()?;
        let elems: Vec<Node> = named_children(list).into_iter().filter(|e| e.kind() == a.kind()).collect();
        if elems.len() > 1 {
            let i = elems.iter().position(|e| e.id() == a.id())?;
            let r = if i + 1 < elems.len() { a.start_byte()..elems[i + 1].start_byte() } else { elems[i - 1].end_byte()..a.end_byte() };
            edits.push((r, String::new()));
        } else {
            whole = list;
        }
    }
    let start = with_doc(src, whole);
    if edits.is_empty() {
        edits.push((removal(src, whole_lines(src, start, whole.end_byte())), String::new()));
    }
    let first_row = src[..start].iter().filter(|&&b| b == b'\n').count();
    let whole_file = kind == DeleteKind::Class && f == Fam::Php && class_to_move(lang, root, src, a.start_byte()).is_some_and(|m| m.alone);
    Some(DeleteTarget { kind, name, class, name_range: name_node.byte_range(), edits, lines: first_row..whole.end_position().row + 1, signature: None, param: None, local_uses: Vec::new(), whole_file })
}

/// Les remplacements des appels d'une fonction dont on retire un paramètre (un fichier) :
/// (remplacements, appels modifiés, appels laissés tels quels).
pub fn drop_argument_calls(lang: Language, root: Node, src: &[u8], t: &DeleteTarget) -> (Edits, usize, usize) {
    let (Some(sig), Some(idx)) = (&t.signature, t.param) else { return (Vec::new(), 0, 0) };
    let params: Vec<NewParam> = sig.params.iter().enumerate().filter(|(i, _)| *i != idx).map(|(i, x)| NewParam { origin: Some(i), text: x.text.clone(), value: String::new() }).collect();
    change_signature_calls(lang, root, src, sig, &sig.name, &params)
}
