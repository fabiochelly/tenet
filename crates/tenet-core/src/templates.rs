//! Modèles de code (« live templates » d'IntelliJ), complétion postfixe et « entourer de ».
//!
//! Un modèle a une abréviation (`fore`), une description et un corps où `$NOM$` marque un
//! champ à remplir (même nom : même texte, édité par plusieurs curseurs à la fois), `$END$` la
//! place du curseur à la fin, `$SELECTION$` le texte entouré, `$EXPR$` l'expression d'un
//! postfixe, et `$$` un `$` littéral. Un nom de champ s'écrit en majuscules : `$this` ou `$row`
//! dans le corps restent du code. Une tabulation en début de ligne vaut un niveau
//! d'indentation du fichier.
//!
//! Les modèles de l'utilisateur sont dans `<config>/tenet/templates.json`, écrit avec les
//! modèles par défaut au premier usage.

use std::ops::Range;

use crate::Language;

#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    pub abbr: String,
    pub desc: String,
    pub body: String,
    /// Valeurs par défaut des champs.
    pub vars: Vec<(String, String)>,
}

/// La famille de modèles d'un langage (clé du fichier JSON).
pub fn family(lang: Language) -> Option<&'static str> {
    match lang {
        Language::Php => Some("php"),
        Language::Python => Some("python"),
        Language::JavaScript | Language::TypeScript | Language::Tsx => Some("javascript"),
        _ => None,
    }
}

/// Le texte du fichier par défaut.
pub fn default_json() -> String {
    let mut root = serde_json::Map::new();
    for (fam, list) in DEFAULTS {
        let arr: Vec<serde_json::Value> = list
            .iter()
            .map(|(abbr, desc, body, vars)| {
                let mut o = serde_json::Map::new();
                o.insert("abbr".into(), (*abbr).into());
                o.insert("desc".into(), (*desc).into());
                o.insert("body".into(), (*body).into());
                if !vars.is_empty() {
                    let v: serde_json::Map<String, serde_json::Value> = vars.iter().map(|(k, v)| (k.to_string(), serde_json::Value::from(*v))).collect();
                    o.insert("vars".into(), v.into());
                }
                serde_json::Value::Object(o)
            })
            .collect();
        root.insert(fam.to_string(), arr.into());
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(root)).unwrap_or_default() + "\n"
}

/// Lit un fichier de modèles : (famille, modèle). Une erreur de syntaxe est renvoyée.
pub fn parse(json: &str) -> Result<Vec<(String, Template)>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let obj = v.as_object().ok_or("objet attendu")?;
    let mut out = Vec::new();
    for (fam, list) in obj {
        for t in list.as_array().into_iter().flatten() {
            let s = |k: &str| t.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let vars = t.get("vars").and_then(|v| v.as_object()).map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
            let tpl = Template { abbr: s("abbr"), desc: s("desc"), body: s("body"), vars };
            if !tpl.abbr.is_empty() && !tpl.body.is_empty() {
                out.push((fam.clone(), tpl));
            }
        }
    }
    Ok(out)
}

/// Les modèles par défaut d'une famille.
pub fn defaults(fam: &str) -> Vec<Template> {
    DEFAULTS
        .iter()
        .filter(|(f, _)| *f == fam)
        .flat_map(|(_, l)| l.iter())
        .map(|(abbr, desc, body, vars)| Template { abbr: abbr.to_string(), desc: desc.to_string(), body: body.to_string(), vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() })
        .collect()
}

type Def = (&'static str, &'static str, &'static str, &'static [(&'static str, &'static str)]);

const PHP: &[Def] = &[
    ("fore", "foreach ($tableau as $valeur)", "foreach ($ARRAY$ as $VALUE$) {\n\t$END$\n}", &[("ARRAY", "$rows"), ("VALUE", "$row")]),
    ("forek", "foreach ($tableau as $clé => $valeur)", "foreach ($ARRAY$ as $KEY$ => $VALUE$) {\n\t$END$\n}", &[("ARRAY", "$rows"), ("KEY", "$key"), ("VALUE", "$row")]),
    ("fori", "for ($i = 0; $i < n; $i++)", "for ($I$ = 0; $I$ < $LIMIT$; $I$++) {\n\t$END$\n}", &[("I", "$i"), ("LIMIT", "$n")]),
    ("ife", "if … else", "if ($COND$) {\n\t$END$\n} else {\n}", &[]),
    ("pubf", "public function", "public function $NAME$($PARAMS$)$RET$\n{\n\t$END$\n}", &[("NAME", "name"), ("RET", ": void")]),
    ("prof", "protected function", "protected function $NAME$($PARAMS$)$RET$\n{\n\t$END$\n}", &[("NAME", "name"), ("RET", ": void")]),
    ("prif", "private function", "private function $NAME$($PARAMS$)$RET$\n{\n\t$END$\n}", &[("NAME", "name"), ("RET", ": void")]),
    ("pubsf", "public static function", "public static function $NAME$($PARAMS$)$RET$\n{\n\t$END$\n}", &[("NAME", "name"), ("RET", ": void")]),
    ("fn", "fonction fléchée", "fn($PARAMS$) => $END$", &[]),
    ("cls", "classe", "class $NAME$\n{\n\tpublic function __construct()\n\t{\n\t\t$END$\n\t}\n}", &[("NAME", "Name")]),
    ("try", "try … catch", "try {\n\t$END$\n} catch ($EXCEPTION$ $$e) {\n\t\n}", &[("EXCEPTION", "\\Throwable")]),
    ("thr", "throw new", "throw new $EXCEPTION$('$MESSAGE$');$END$", &[("EXCEPTION", "\\RuntimeException")]),
    ("vd", "var_dump", "var_dump($VAR$);$END$", &[]),
    ("pr", "print_r lisible", "echo '<pre>' . print_r($VAR$, true) . '</pre>';$END$", &[]),
    ("dbrow", "une ligne : db::row()", "$ROW$ = db::row(\"SELECT $COLUMNS$ FROM $TABLE$ WHERE $WHERE$\");$END$", &[("ROW", "$row"), ("COLUMNS", "*"), ("WHERE", "id=$id")]),
    ("dbrows", "boucle sur db::rows()", "foreach (db::rows(\"SELECT $COLUMNS$ FROM $TABLE$ WHERE $WHERE$\") as $ROW$) {\n\t$END$\n}", &[("ROW", "$row"), ("COLUMNS", "*"), ("WHERE", "1")]),
    ("doc", "bloc PHPDoc", "/**\n * $END$\n */", &[]),
];

const PYTHON: &[Def] = &[
    ("main", "if __name__ == \"__main__\"", "if __name__ == \"__main__\":\n\t$END$", &[]),
    ("def", "fonction", "def $NAME$($PARAMS$)$RET$:\n\t$END$", &[("NAME", "name")]),
    ("defm", "méthode", "def $NAME$(self$PARAMS$)$RET$:\n\t$END$", &[("NAME", "name")]),
    ("cls", "classe", "class $NAME$:\n\tdef __init__(self$PARAMS$):\n\t\t$END$", &[("NAME", "Name")]),
    ("for", "for … in", "for $VALUE$ in $ITERABLE$:\n\t$END$", &[("VALUE", "item"), ("ITERABLE", "items")]),
    ("fori", "for i in range()", "for $I$ in range($N$):\n\t$END$", &[("I", "i"), ("N", "n")]),
    ("try", "try … except", "try:\n\t$END$\nexcept $EXCEPTION$ as e:\n\traise", &[("EXCEPTION", "Exception")]),
    ("with", "with … as", "with $EXPR$ as $NAME$:\n\t$END$", &[("EXPR", "open(path)"), ("NAME", "f")]),
    ("prop", "@property", "@property\ndef $NAME$(self)$RET$:\n\treturn self._$NAME$$END$", &[("NAME", "name")]),
    ("lc", "liste en compréhension", "[$EXPR$ for $VALUE$ in $ITERABLE$]$END$", &[("EXPR", "x"), ("VALUE", "x"), ("ITERABLE", "items")]),
    ("pf", "print(f\"…\")", "print(f\"$END$\")", &[]),
];

const JAVASCRIPT: &[Def] = &[
    ("log", "console.log()", "console.log($END$);", &[]),
    ("fn", "function", "function $NAME$($PARAMS$) {\n\t$END$\n}", &[("NAME", "name")]),
    ("afn", "fonction fléchée", "($PARAMS$) => {\n\t$END$\n}", &[]),
    ("for", "for … of", "for (const $VALUE$ of $ITERABLE$) {\n\t$END$\n}", &[("VALUE", "item"), ("ITERABLE", "items")]),
    ("fori", "for (let i = 0; …)", "for (let $I$ = 0; $I$ < $LIMIT$; $I$++) {\n\t$END$\n}", &[("I", "i"), ("LIMIT", "items.length")]),
    ("forin", "for … in", "for (const $KEY$ in $OBJECT$) {\n\t$END$\n}", &[("KEY", "key"), ("OBJECT", "obj")]),
    ("try", "try … catch", "try {\n\t$END$\n} catch (e) {\n\tconsole.error(e);\n}", &[]),
    ("cls", "classe", "class $NAME$ {\n\tconstructor($PARAMS$) {\n\t\t$END$\n\t}\n}", &[("NAME", "Name")]),
    ("imp", "import", "import { $NAMES$ } from '$MODULE$';$END$", &[]),
    ("iife", "fonction exécutée aussitôt", "(() => {\n\t$END$\n})();", &[]),
    ("timeout", "setTimeout", "setTimeout(() => {\n\t$END$\n}, $DELAY$);", &[("DELAY", "0")]),
    ("qs", "document.querySelector", "document.querySelector('$SELECTOR$')$END$", &[]),
    ("ael", "addEventListener", "$TARGET$.addEventListener('$EVENT$', (e) => {\n\t$END$\n});", &[("TARGET", "el"), ("EVENT", "click")]),
    ("afetch", "fetch JSON", "const $RES$ = await fetch($URL$);\nconst $DATA$ = await $RES$.json();$END$", &[("RES", "res"), ("URL", "url"), ("DATA", "data")]),
];

const DEFAULTS: &[(&str, &[Def])] = &[("php", PHP), ("python", PYTHON), ("javascript", JAVASCRIPT)];

// ---------------------------------------------------------------- expansion

/// Un modèle déployé : le texte, ses champs (dans l'ordre de passage, plages en caractères du
/// texte), et la place finale du curseur.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Expansion {
    pub text: String,
    pub fields: Vec<Vec<Range<usize>>>,
    pub end: Option<usize>,
}

enum Seg {
    Text(String),
    Var(String),
}

fn segments(body: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '$' {
            if chars.get(i + 1) == Some(&'$') {
                lit.push('$');
                i += 2;
                continue;
            }
            // `$NOM$` : majuscules, chiffres, soulignés.
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_uppercase() || chars[j].is_ascii_digit() || chars[j] == '_') {
                j += 1;
            }
            if j > i + 1 && chars.get(j) == Some(&'$') && chars[i + 1].is_ascii_uppercase() {
                if !lit.is_empty() {
                    out.push(Seg::Text(std::mem::take(&mut lit)));
                }
                out.push(Seg::Var(chars[i + 1..j].iter().collect()));
                i = j + 1;
                continue;
            }
        }
        lit.push(c);
        i += 1;
    }
    if !lit.is_empty() {
        out.push(Seg::Text(lit));
    }
    out
}

/// Ce qui remplit un déploiement.
#[derive(Clone, Debug, Default)]
pub struct Fill<'a> {
    /// Indentation de la ligne où le modèle s'insère.
    pub indent: &'a str,
    /// Un niveau d'indentation (`\t` ou quatre espaces).
    pub unit: &'a str,
    pub selection: Option<&'a str>,
    pub expr: Option<&'a str>,
    /// Valeurs des champs (celles du modèle, puis celles calculées).
    pub vars: Vec<(String, String)>,
}

/// Déploie un corps de modèle.
pub fn expand(body: &str, fill: &Fill) -> Expansion {
    let mut out = String::new();
    let mut len = 0usize; // en caractères
    let mut fields: Vec<(String, Vec<Range<usize>>)> = Vec::new();
    let mut end = None;
    // Début de la ligne en cours dans `out` (octets), pour réindenter la sélection.
    let mut line_start = 0usize;
    let mut at_line_start = true;
    let push = |out: &mut String, len: &mut usize, s: &str| {
        out.push_str(s);
        *len += s.chars().count();
    };
    for seg in segments(body) {
        match seg {
            Seg::Text(t) => {
                for c in t.chars() {
                    if c == '\n' {
                        push(&mut out, &mut len, "\n");
                        push(&mut out, &mut len, fill.indent);
                        line_start = out.len() - fill.indent.len();
                        at_line_start = true;
                    } else if c == '\t' && at_line_start {
                        push(&mut out, &mut len, fill.unit);
                    } else {
                        at_line_start = false;
                        let mut b = [0u8; 4];
                        push(&mut out, &mut len, c.encode_utf8(&mut b));
                    }
                }
            }
            Seg::Var(name) => match name.as_str() {
                "END" => end = Some(len),
                "SELECTION" => {
                    let prefix: String = out[line_start..].chars().take_while(|c| c.is_whitespace()).collect();
                    let sel = fill.selection.unwrap_or("");
                    for (k, l) in sel.split('\n').enumerate() {
                        if k > 0 {
                            push(&mut out, &mut len, "\n");
                            line_start = out.len();
                            if !l.trim().is_empty() {
                                push(&mut out, &mut len, &prefix);
                            }
                        }
                        push(&mut out, &mut len, l);
                    }
                    at_line_start = false;
                }
                "EXPR" => {
                    push(&mut out, &mut len, fill.expr.unwrap_or(""));
                    at_line_start = false;
                }
                _ => {
                    let value = fill.vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str()).unwrap_or("");
                    let start = len;
                    push(&mut out, &mut len, value);
                    match fields.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, r)) => r.push(start..len),
                        None => fields.push((name, vec![start..len])),
                    }
                    at_line_start = false;
                }
            },
        }
    }
    Expansion { text: out, fields: fields.into_iter().map(|(_, r)| r).collect(), end }
}

/// Déploie un modèle à l'endroit d'une ligne indentée par `indent`.
pub fn expand_template(t: &Template, indent: &str, unit: &str, selection: Option<&str>) -> Expansion {
    expand(&t.body, &Fill { indent, unit, selection, expr: None, vars: t.vars.clone() })
}

// ---------------------------------------------------------------- postfixe

/// Un modèle postfixe : `expr.clé` devient le corps, `$EXPR$` y prenant l'expression.
pub struct Postfix {
    pub key: &'static str,
    pub desc: &'static str,
    pub body: &'static str,
}

const fn pf(key: &'static str, desc: &'static str, body: &'static str) -> Postfix {
    Postfix { key, desc, body }
}

const PHP_POSTFIX: &[Postfix] = &[
    pf("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}"),
    pf("else", "if (!expr)", "if (!$EXPR$) {\n\t$END$\n}"),
    pf("not", "!expr", "!$EXPR$$END$"),
    pf("foreach", "foreach (expr as $v)", "foreach ($EXPR$ as $VALUE$) {\n\t$END$\n}"),
    pf("forek", "foreach (expr as $k => $v)", "foreach ($EXPR$ as $KEY$ => $VALUE$) {\n\t$END$\n}"),
    pf("var", "$nom = expr;", "$NAME$ = $EXPR$;$END$"),
    pf("return", "return expr;", "return $EXPR$;$END$"),
    pf("isset", "isset(expr)", "isset($EXPR$)$END$"),
    pf("empty", "empty(expr)", "empty($EXPR$)$END$"),
    pf("null", "if (expr === null)", "if ($EXPR$ === null) {\n\t$END$\n}"),
    pf("notnull", "if (expr !== null)", "if ($EXPR$ !== null) {\n\t$END$\n}"),
    pf("par", "(expr)", "($EXPR$)$END$"),
    pf("count", "count(expr)", "count($EXPR$)$END$"),
    pf("echo", "echo expr;", "echo $EXPR$;$END$"),
    pf("throw", "throw expr;", "throw $EXPR$;$END$"),
    pf("dump", "var_dump(expr);", "var_dump($EXPR$);$END$"),
];

const PY_POSTFIX: &[Postfix] = &[
    pf("if", "if expr:", "if $EXPR$:\n\t$END$"),
    pf("else", "if not expr:", "if not $EXPR$:\n\t$END$"),
    pf("not", "not expr", "not $EXPR$$END$"),
    pf("for", "for v in expr:", "for $VALUE$ in $EXPR$:\n\t$END$"),
    pf("foreach", "for v in expr:", "for $VALUE$ in $EXPR$:\n\t$END$"),
    pf("while", "while expr:", "while $EXPR$:\n\t$END$"),
    pf("var", "nom = expr", "$NAME$ = $EXPR$$END$"),
    pf("return", "return expr", "return $EXPR$$END$"),
    pf("null", "if expr is None:", "if $EXPR$ is None:\n\t$END$"),
    pf("notnull", "if expr is not None:", "if $EXPR$ is not None:\n\t$END$"),
    pf("par", "(expr)", "($EXPR$)$END$"),
    pf("len", "len(expr)", "len($EXPR$)$END$"),
    pf("print", "print(expr)", "print($EXPR$)$END$"),
    pf("log", "print(expr)", "print($EXPR$)$END$"),
];

const JS_POSTFIX: &[Postfix] = &[
    pf("if", "if (expr)", "if ($EXPR$) {\n\t$END$\n}"),
    pf("else", "if (!expr)", "if (!$EXPR$) {\n\t$END$\n}"),
    pf("not", "!expr", "!$EXPR$$END$"),
    // Les trois boucles : par indice (longueur lue une fois), méthode forEach, for … of.
    pf("for", "for (let i = 0, len = expr.length; i < len; i++)", "for (let i = 0, len = $EXPR$.length; i < len; i++) {\n\t$END$\n}"),
    pf("forEach", "expr.forEach(v => {})", "$EXPR$.forEach($VALUE$ => {\n\t$END$\n});"),
    pf("forof", "for (const v of expr)", "for (const $VALUE$ of $EXPR$) {\n\t$END$\n}"),
    pf("var", "const nom = expr;", "const $NAME$ = $EXPR$;$END$"),
    pf("let", "let nom = expr;", "let $NAME$ = $EXPR$;$END$"),
    pf("return", "return expr;", "return $EXPR$;$END$"),
    pf("null", "if (expr === null)", "if ($EXPR$ === null) {\n\t$END$\n}"),
    pf("notnull", "if (expr != null)", "if ($EXPR$ != null) {\n\t$END$\n}"),
    pf("par", "(expr)", "($EXPR$)$END$"),
    pf("await", "await expr", "await $EXPR$$END$"),
    pf("log", "console.log(expr);", "console.log($EXPR$);$END$"),
    pf("dump", "console.log(expr);", "console.log($EXPR$);$END$"),
];

pub fn postfixes(lang: Language) -> &'static [Postfix] {
    match lang {
        Language::Php => PHP_POSTFIX,
        Language::Python => PY_POSTFIX,
        Language::JavaScript | Language::TypeScript | Language::Tsx => JS_POSTFIX,
        _ => &[],
    }
}

/// Le début (octet) de l'expression qui se termine à la fin de `line` (texte avant le `.`
/// d'un postfixe) : noms, appels, indexations, chaînes, accès aux membres.
pub fn expr_start(line: &str, lang: Language) -> Option<usize> {
    let b = line.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 || c == b'$' || (c == b'\\' && lang == Language::Php);
    let mut i = b.len();
    let mut any = false;
    while i > 0 {
        let c = b[i - 1];
        if c == b')' || c == b']' {
            let (open, close) = if c == b')' { (b'(', b')') } else { (b'[', b']') };
            let mut depth = 0;
            let mut j = i;
            let mut found = false;
            while j > 0 {
                let d = b[j - 1];
                if d == b'"' || d == b'\'' || d == b'`' {
                    j -= 1;
                    while j > 0 && !(b[j - 1] == d && (j < 2 || b[j - 2] != b'\\')) {
                        j -= 1;
                    }
                    j = j.saturating_sub(1);
                    continue;
                }
                if d == close {
                    depth += 1;
                } else if d == open {
                    depth -= 1;
                    if depth == 0 {
                        j -= 1;
                        found = true;
                        break;
                    }
                }
                j -= 1;
            }
            if !found {
                return None;
            }
            i = j;
            any = true;
            continue;
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            let mut j = i - 1;
            while j > 0 && !(b[j - 1] == c && (j < 2 || b[j - 2] != b'\\')) {
                j -= 1;
            }
            if j == 0 {
                return None;
            }
            i = j - 1;
            any = true;
            continue;
        }
        if ident(c) {
            while i > 0 && ident(b[i - 1]) {
                i -= 1;
            }
            any = true;
            // Accès aux membres : la chaîne continue.
            if i >= 2 && (&b[i - 2..i] == b"->" || &b[i - 2..i] == b"::" || &b[i - 2..i] == b"?.") {
                i -= 2;
                if i > 0 && b[i - 1] == b'?' {
                    i -= 1;
                }
                continue;
            }
            if i >= 1 && b[i - 1] == b'.' && lang != Language::Php {
                i -= 1;
                continue;
            }
            // `new X(…)`.
            if i >= 4 && &b[i - 4..i] == b"new " {
                i -= 4;
            }
            break;
        }
        break;
    }
    (any && i < b.len()).then_some(i)
}

/// Un nom de variable tiré d'une expression : `$this->getUsers()` → `users`, et au
/// singulier pour un élément (`$rows` → `row`).
pub fn suggest_name(expr: &str, element: bool) -> String {
    // Arguments et indices de fin enlevés : `db::rows($sql)` → `db::rows`.
    let mut expr = expr.trim();
    while expr.ends_with(')') || expr.ends_with(']') {
        let (open, close) = if expr.ends_with(')') { ('(', ')') } else { ('[', ']') };
        let mut depth = 0;
        let mut cut = None;
        for (i, c) in expr.char_indices().rev() {
            if c == close {
                depth += 1;
            } else if c == open {
                depth -= 1;
                if depth == 0 {
                    cut = Some(i);
                    break;
                }
            }
        }
        match cut {
            Some(i) if i > 0 => expr = expr[..i].trim_end(),
            _ => break,
        }
    }
    let mut last = String::new();
    let mut cur = String::new();
    for c in expr.chars() {
        if c.is_alphanumeric() || c == '_' {
            cur.push(c);
        } else {
            if !cur.is_empty() && !cur.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                last = std::mem::take(&mut cur);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() && !cur.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        last = cur;
    }
    let mut name = last;
    for p in ["get", "find", "fetch", "load", "list", "all"] {
        if name.len() > p.len() && name.starts_with(p) && name[p.len()..].starts_with(|c: char| c.is_uppercase() || c == '_') {
            name = name[p.len()..].trim_start_matches('_').to_string();
            break;
        }
    }
    if let Some(f) = name.chars().next() {
        name = f.to_lowercase().collect::<String>() + &name[f.len_utf8()..];
    }
    if matches!(name.as_str(), "" | "this" | "self" | "db" | "rows" | "row") && !element {
        return if name.is_empty() || name == "this" || name == "self" { "value".into() } else { name };
    }
    if element {
        return singular(&name).unwrap_or_else(|| "item".into());
    }
    name
}

fn singular(w: &str) -> Option<String> {
    let l = w.to_lowercase();
    if l.ends_with("ies") && w.len() > 3 {
        return Some(format!("{}y", &w[..w.len() - 3]));
    }
    for suf in ["sses", "shes", "ches", "xes", "zes"] {
        if l.ends_with(suf) {
            return Some(w[..w.len() - 2].to_string());
        }
    }
    if l.ends_with('s') && !l.ends_with("ss") && w.len() > 2 {
        return Some(w[..w.len() - 1].to_string());
    }
    if l.ends_with("list") && w.len() > 4 {
        return Some(w[..w.len() - 4].trim_end_matches('_').to_string()).filter(|s| !s.is_empty());
    }
    None
}

/// Déploie un postfixe sur `expr` : les champs prennent un nom tiré de l'expression.
pub fn expand_postfix(p: &Postfix, lang: Language, expr: &str, indent: &str, unit: &str) -> Expansion {
    let dollar = if lang == Language::Php { "$" } else { "" };
    let vars = vec![
        ("VALUE".to_string(), format!("{dollar}{}", suggest_name(expr, true))),
        ("KEY".to_string(), format!("{dollar}key")),
        ("NAME".to_string(), format!("{dollar}{}", suggest_name(expr, false))),
    ];
    expand(p.body, &Fill { indent, unit, selection: None, expr: Some(expr), vars })
}

// ---------------------------------------------------------------- entourer de

pub struct Surround {
    pub title: &'static str,
    pub body: &'static str,
}

const fn sr(title: &'static str, body: &'static str) -> Surround {
    Surround { title, body }
}

const PHP_SURROUND: &[Surround] = &[
    sr("if", "if ($COND$) {\n\t$SELECTION$\n}$END$"),
    sr("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}"),
    sr("foreach", "foreach ($ARRAY$ as $VALUE$) {\n\t$SELECTION$\n}$END$"),
    sr("for", "for ($$i = 0; $$i < $LIMIT$; $$i++) {\n\t$SELECTION$\n}$END$"),
    sr("while", "while ($COND$) {\n\t$SELECTION$\n}$END$"),
    sr("try / catch", "try {\n\t$SELECTION$\n} catch ($EXCEPTION$ $$e) {\n\t$END$\n}"),
    sr("try / finally", "try {\n\t$SELECTION$\n} finally {\n\t$END$\n}"),
    sr("function", "function $NAME$() {\n\t$SELECTION$\n}$END$"),
    sr("region", "// region $NAME$\n$SELECTION$\n// endregion$END$"),
];

const PY_SURROUND: &[Surround] = &[
    sr("if", "if $COND$:\n\t$SELECTION$\n$END$"),
    sr("if / else", "if $COND$:\n\t$SELECTION$\nelse:\n\t$END$"),
    sr("for", "for $VALUE$ in $ITERABLE$:\n\t$SELECTION$\n$END$"),
    sr("while", "while $COND$:\n\t$SELECTION$\n$END$"),
    sr("try / except", "try:\n\t$SELECTION$\nexcept $EXCEPTION$ as e:\n\t$END$"),
    sr("try / finally", "try:\n\t$SELECTION$\nfinally:\n\t$END$"),
    sr("with", "with $EXPR$ as $NAME$:\n\t$SELECTION$\n$END$"),
    sr("def", "def $NAME$():\n\t$SELECTION$\n$END$"),
    sr("region", "# region $NAME$\n$SELECTION$\n# endregion$END$"),
];

const JS_SURROUND: &[Surround] = &[
    sr("if", "if ($COND$) {\n\t$SELECTION$\n}$END$"),
    sr("if / else", "if ($COND$) {\n\t$SELECTION$\n} else {\n\t$END$\n}"),
    sr("for … of", "for (const $VALUE$ of $ITERABLE$) {\n\t$SELECTION$\n}$END$"),
    sr("while", "while ($COND$) {\n\t$SELECTION$\n}$END$"),
    sr("try / catch", "try {\n\t$SELECTION$\n} catch (e) {\n\t$END$\n}"),
    sr("try / finally", "try {\n\t$SELECTION$\n} finally {\n\t$END$\n}"),
    sr("function", "function $NAME$() {\n\t$SELECTION$\n}$END$"),
    sr("arrow", "($PARAMS$) => {\n\t$SELECTION$\n}$END$"),
    sr("region", "// region $NAME$\n$SELECTION$\n// endregion$END$"),
];

pub fn surrounds(lang: Language) -> &'static [Surround] {
    match lang {
        Language::Php => PHP_SURROUND,
        Language::Python => PY_SURROUND,
        Language::JavaScript | Language::TypeScript | Language::Tsx => JS_SURROUND,
        _ => &[],
    }
}

/// Entoure des lignes entières (`lines` : leur texte, fin de ligne comprise ou non) : le
/// résultat remplace ces lignes. Les champs gardent leurs valeurs par défaut du langage.
pub fn surround(s: &Surround, lang: Language, lines: &str, unit: &str) -> Expansion {
    let trailing_nl = lines.ends_with('\n');
    let body = lines.strip_suffix('\n').unwrap_or(lines);
    let indent: String = body.lines().find(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).collect()).unwrap_or_default();
    // La sélection, sans l'indentation commune.
    let dedented: Vec<&str> = body.lines().map(|l| l.strip_prefix(indent.as_str()).unwrap_or(l.trim_start())).collect();
    let dedented = dedented.join("\n");
    let d = if lang == Language::Php { "$" } else { "" };
    let vars = vec![
        ("COND".to_string(), String::new()),
        ("VALUE".to_string(), format!("{d}item")),
        ("ARRAY".to_string(), format!("{d}items")),
        ("ITERABLE".to_string(), "items".to_string()),
        ("LIMIT".to_string(), if lang == Language::Php { "$n".into() } else { "n".into() }),
        ("EXCEPTION".to_string(), if lang == Language::Php { "\\Throwable".into() } else { "Exception".into() }),
        ("NAME".to_string(), if s.title == "region" { "Description".into() } else { "name".into() }),
        ("EXPR".to_string(), "open(path)".into()),
    ];
    let mut e = expand(s.body, &Fill { indent: &indent, unit, selection: Some(&dedented), expr: None, vars });
    e.text = format!("{indent}{}", e.text);
    let shift = indent.chars().count();
    for f in &mut e.fields {
        for r in f.iter_mut() {
            *r = r.start + shift..r.end + shift;
        }
    }
    e.end = e.end.map(|x| x + shift);
    if trailing_nl {
        e.text.push('\n');
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_fields_mirrors_and_end() {
        let t = defaults("php").into_iter().find(|t| t.abbr == "fori").unwrap();
        let e = expand_template(&t, "    ", "    ", None);
        assert_eq!(e.text, "for ($i = 0; $i < $n; $i++) {\n        \n    }");
        // `$I$` trois fois : un seul champ, trois curseurs.
        assert_eq!(e.fields.len(), 2);
        assert_eq!(e.fields[0].len(), 3);
        assert_eq!(&e.text[e.fields[0][1].clone()], "$i");
        assert_eq!(e.end, Some("for ($i = 0; $i < $n; $i++) {\n        ".chars().count()));
        // Le code PHP du corps reste du code ; `$$` est un dollar.
        let e = expand("$$x = $this->a($VAL$);$END$", &Fill { vars: vec![("VAL".into(), "1".into())], ..Default::default() });
        assert_eq!(e.text, "$x = $this->a(1);");
        assert_eq!(e.fields, vec![vec![14..15]]);
    }

    #[test]
    fn default_file_round_trips() {
        let json = default_json();
        let all = parse(&json).unwrap();
        assert!(all.iter().any(|(f, t)| f == "php" && t.abbr == "fore" && t.vars.iter().any(|(k, v)| k == "VALUE" && v == "$row")));
        assert!(all.iter().any(|(f, t)| f == "python" && t.abbr == "main"));
        assert!(all.iter().any(|(f, t)| f == "javascript" && t.abbr == "log"));
        assert!(parse("{ nope").is_err());
    }

    #[test]
    fn postfix_expressions_and_names() {
        let line = "        $total = $this->getInvoices()";
        let s = expr_start(line, Language::Php).unwrap();
        assert_eq!(&line[s..], "$this->getInvoices()");
        let line = "    echo 'a' . $rows[0]['x']";
        assert_eq!(&line[expr_start(line, Language::Php).unwrap()..], "$rows[0]['x']");
        let line = "  items.filter(x => x.ok)";
        assert_eq!(&line[expr_start(line, Language::JavaScript).unwrap()..], "items.filter(x => x.ok)");
        assert_eq!(suggest_name("$this->getInvoices()", true), "invoice");
        assert_eq!(suggest_name("$this->getInvoices()", false), "invoices");
        assert_eq!(suggest_name("$categories", true), "category");
        assert_eq!(suggest_name("db::rows($sql)", true), "row");
        let p = postfixes(Language::Php).iter().find(|p| p.key == "foreach").unwrap();
        let e = expand_postfix(p, Language::Php, "$clients", "", "    ");
        assert_eq!(e.text, "foreach ($clients as $client) {\n    \n}");
        let p = postfixes(Language::Php).iter().find(|p| p.key == "var").unwrap();
        assert_eq!(expand_postfix(p, Language::Php, "new DateTime()", "", "    ").text, "$dateTime = new DateTime();");
    }

    #[test]
    fn surrounds_lines_with_indentation() {
        let s = surrounds(Language::Php).iter().find(|s| s.title == "try / catch").unwrap();
        let e = surround(s, Language::Php, "    $a = 1;\n      $b = 2;\n", "    ");
        assert_eq!(e.text, "    try {\n        $a = 1;\n          $b = 2;\n    } catch (\\Throwable $e) {\n        \n    }\n");
        assert_eq!(&e.text[byte(&e.text, e.fields[0][0].start)..byte(&e.text, e.fields[0][0].end)], "\\Throwable");
        let s = surrounds(Language::Python).iter().find(|s| s.title == "if").unwrap();
        let e = surround(s, Language::Python, "x = 1\ny = 2", "    ");
        assert_eq!(e.text, "if :\n    x = 1\n    y = 2\n");
        assert_eq!(e.fields[0], vec![3..3]);
    }

    fn byte(s: &str, chars: usize) -> usize {
        s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i)
    }

    #[test]
    fn javascript_has_the_three_loops() {
        let get = |k: &str| postfixes(Language::JavaScript).iter().find(|p| p.key == k).unwrap();
        let x = |k: &str| expand_postfix(get(k), Language::JavaScript, "users", "", "\t").text;
        assert_eq!(x("for"), "for (let i = 0, len = users.length; i < len; i++) {\n\t\n}");
        assert_eq!(x("forEach"), "users.forEach(user => {\n\t\n});");
        assert_eq!(x("forof"), "for (const user of users) {\n\t\n}");
    }
}
