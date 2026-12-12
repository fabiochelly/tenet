//! Emmet : les abréviations (`ul>li.item$*3`, `m10`, `df`) déployées en HTML, JSX ou CSS.
//!
//! Analyseur et rendu en Rust, sans Node. La syntaxe est celle du guide d'Emmet
//! (https://docs.emmet.io/cheat-sheet/) : `>` enfant, `+` frère, `^` remonter, `*N` répéter,
//! `$` numéroter (`$$` sur deux chiffres, `$@-` à rebours, `$@3` à partir de 3), `#id`,
//! `.classe`, `[attr=val]`, `{texte}`, groupes `()`, éléments implicites (`ul>.item` → `li`),
//! balises auto-fermantes (`br`, `img`, `nom/`), `!` (squelette HTML5), `lorem` et `loremN`.
//! Les alias (`a`, `inp`, `link:css`, `btn:s`…) et les abréviations CSS viennent des fichiers
//! d'Emmet (licence MIT), `emmet/html.json` et `emmet/css.json`.
//!
//! Le résultat est un corps de modèle (`templates`) : un champ par attribut vide et par
//! élément vide, parcourus avec Tab, `$END$` à la fin, une tabulation par niveau d'indentation.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::templates::{self, Template};

/// Ce qu'on produit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syntax {
    Html,
    /// HTML dans du JavaScript : `className`, `htmlFor`, balises vides fermées par ` />`.
    Jsx,
    Css,
}

/// Le langage du fichier, pour savoir où l'on est (`syntax_at`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    /// HTML, Twig, Vue : du balisage partout, du CSS dans `<style>`.
    Html,
    /// PHP, Blade : du balisage hors de `<?php … ?>`.
    Php,
    /// JavaScript avec JSX, TSX.
    Jsx,
    /// CSS, SCSS, Less : dans un bloc `{ … }`.
    Css,
}

// ------------------------------------------------------------------ données

fn table(json: &str) -> HashMap<String, String> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let mut out = HashMap::new();
    for (k, v) in v.as_object().into_iter().flatten() {
        if let Some(s) = v.as_str() {
            for key in k.split('|') {
                out.insert(key.to_string(), s.to_string());
            }
        }
    }
    out
}

fn html_snippets() -> &'static HashMap<String, String> {
    static T: OnceLock<HashMap<String, String>> = OnceLock::new();
    T.get_or_init(|| table(include_str!("emmet/html.json")))
}

fn css_snippets() -> &'static HashMap<String, String> {
    static T: OnceLock<HashMap<String, String>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = table(include_str!("emmet/css.json"));
        // Alias courants d'autres éditeurs.
        for (k, v) in [("fz", "font-size"), ("bgs", "background-size:contain|cover"), ("ac", "align-content:start|end|flex-start|flex-end|center|space-between|space-around|stretch|space-evenly")] {
            t.entry(k.to_string()).or_insert_with(|| v.to_string());
        }
        t
    })
}

/// Les éléments HTML (une abréviation d'un seul mot doit en être un pour se déployer).
const TAGS: &[&str] = &[
    "a", "abbr", "address", "area", "article", "aside", "audio", "b", "base", "bdi", "bdo", "blockquote", "body", "br", "button", "canvas", "caption", "cite", "code", "col", "colgroup", "data", "datalist", "dd",
    "del", "details", "dfn", "dialog", "div", "dl", "dt", "em", "embed", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "head", "header", "hgroup", "hr", "html", "i",
    "iframe", "img", "input", "ins", "kbd", "label", "legend", "li", "link", "main", "map", "mark", "menu", "meta", "meter", "nav", "noscript", "object", "ol", "optgroup", "option", "output", "p", "param",
    "picture", "pre", "progress", "q", "rp", "rt", "ruby", "s", "samp", "script", "search", "section", "select", "slot", "small", "source", "span", "strong", "style", "sub", "summary", "sup", "svg", "table",
    "tbody", "td", "template", "textarea", "tfoot", "th", "thead", "time", "title", "tr", "track", "u", "ul", "var", "video", "wbr",
];

const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr", "basefont", "frame", "isindex", "keygen", "command"];

const INLINE: &[&str] = &[
    "a", "abbr", "acronym", "applet", "b", "basefont", "bdo", "big", "br", "button", "cite", "code", "del", "dfn", "em", "font", "i", "iframe", "img", "input", "ins", "kbd", "label", "map", "object", "q", "s",
    "samp", "select", "small", "span", "strike", "strong", "sub", "sup", "textarea", "tt", "u", "var",
];

fn implicit_child(parent: &str) -> &'static str {
    match parent.to_ascii_lowercase().as_str() {
        "p" => "span",
        "ul" | "ol" => "li",
        "table" | "tbody" | "thead" | "tfoot" => "tr",
        "tr" => "td",
        "colgroup" => "col",
        "select" | "optgroup" => "option",
        "audio" | "video" => "source",
        "object" => "param",
        "map" => "area",
        p if INLINE.contains(&p) => "span",
        _ => "div",
    }
}

fn variable(name: &str) -> Option<&'static str> {
    Some(match name {
        "lang" => "en",
        "locale" => "en-US",
        "charset" => "UTF-8",
        _ => return None,
    })
}

// ------------------------------------------------------------------ analyse

#[derive(Clone, Debug, Default, PartialEq)]
struct Attr {
    name: String,
    value: Option<String>,
    /// `[disabled.]` : sans valeur.
    boolean: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Node {
    /// Vide : élément implicite (ou texte seul, ou groupe).
    name: String,
    attrs: Vec<Attr>,
    text: Option<String>,
    repeat: Option<usize>,
    self_close: bool,
    group: bool,
    children: Vec<Node>,
}

impl Node {
    fn set_attr(&mut self, name: &str, value: Option<String>, boolean: bool) {
        if name == "class"
            && let Some(a) = self.attrs.iter_mut().find(|a| a.name == "class")
        {
            let v = [a.value.take().unwrap_or_default(), value.unwrap_or_default()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ");
            a.value = Some(v);
            return;
        }
        match self.attrs.iter_mut().find(|a| a.name == name) {
            Some(a) => {
                a.value = value;
                a.boolean = boolean;
            }
            None => self.attrs.push(Attr { name: name.to_string(), value, boolean }),
        }
    }
}

struct Parser {
    s: Vec<char>,
    i: usize,
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | ':' | '_' | '!' | '$' | '@')
}

fn is_ident_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '.' | '#' | '[' | ']' | '{' | '}' | '>' | '+' | '^' | '*' | '(' | ')' | '/')
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn seq(&mut self) -> Option<Vec<Node>> {
        let mut root: Vec<Node> = Vec::new();
        let mut path: Vec<usize> = Vec::new();
        loop {
            let node = self.term()?;
            let list = children_at(&mut root, &path)?;
            list.push(node);
            let last = list.len() - 1;
            match self.peek() {
                Some('>') => {
                    self.i += 1;
                    path.push(last);
                }
                Some('+') => self.i += 1,
                Some('^') => {
                    while self.peek() == Some('^') {
                        self.i += 1;
                        path.pop();
                    }
                }
                _ => break,
            }
        }
        Some(root)
    }

    fn term(&mut self) -> Option<Node> {
        if self.peek() == Some('(') {
            self.i += 1;
            let children = self.seq()?;
            if self.peek() != Some(')') {
                return None;
            }
            self.i += 1;
            let mut n = Node { group: true, children, ..Default::default() };
            n.repeat = self.repeat()?;
            return Some(n);
        }
        let mut n = Node::default();
        let start = self.i;
        while let Some(c) = self.peek() {
            // `@` : seulement après `$` (`$@-`) ; ailleurs, c'est la fin du nom.
            if !is_name_char(c) || c == '@' && (self.i == start || self.s[self.i - 1] != '$') {
                break;
            }
            self.i += 1;
        }
        n.name = self.s[start..self.i].iter().collect();
        let mut any = !n.name.is_empty();
        loop {
            match self.peek() {
                Some('#') => {
                    self.i += 1;
                    let v = self.ident()?;
                    n.set_attr("id", Some(v), false);
                }
                Some('.') => {
                    self.i += 1;
                    let v = self.ident()?;
                    n.set_attr("class", Some(v), false);
                }
                Some('[') => {
                    self.i += 1;
                    self.attrs(&mut n)?;
                }
                Some('{') => {
                    self.i += 1;
                    let t = self.braced()?;
                    n.text = Some(t);
                }
                _ => break,
            }
            any = true;
        }
        if !any {
            return None;
        }
        n.repeat = self.repeat()?;
        if self.peek() == Some('/') {
            self.i += 1;
            n.self_close = true;
        }
        Some(n)
    }

    fn repeat(&mut self) -> Option<Option<usize>> {
        if self.peek() != Some('*') {
            return Some(None);
        }
        self.i += 1;
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let n: usize = self.s[start..self.i].iter().collect::<String>().parse().ok()?;
        (1..=1000).contains(&n).then_some(Some(n))
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.i;
        while self.peek().is_some_and(is_ident_char) {
            self.i += 1;
        }
        (self.i > start).then(|| self.s[start..self.i].iter().collect())
    }

    /// Le texte jusqu'à l'accolade fermante (les accolades imbriquées comptées).
    fn braced(&mut self) -> Option<String> {
        let start = self.i;
        let mut depth = 1;
        while let Some(c) = self.peek() {
            match c {
                '\\' => self.i += 1,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let t = self.s[start..self.i].iter().collect();
                        self.i += 1;
                        return Some(t);
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
        None
    }

    fn attrs(&mut self, n: &mut Node) -> Option<()> {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.i += 1;
            }
            match self.peek()? {
                ']' => {
                    self.i += 1;
                    return Some(());
                }
                _ => {}
            }
            let start = self.i;
            while self.peek().is_some_and(|c| !c.is_whitespace() && c != '=' && c != ']') {
                self.i += 1;
            }
            let mut name: String = self.s[start..self.i].iter().collect();
            if name.is_empty() {
                return None;
            }
            let boolean = name.ends_with('.');
            if boolean {
                name.pop();
            }
            let mut value = None;
            if self.peek() == Some('=') {
                self.i += 1;
                value = Some(match self.peek()? {
                    q @ ('"' | '\'') => {
                        self.i += 1;
                        let s = self.i;
                        while self.peek()? != q {
                            self.i += 1;
                        }
                        let v = self.s[s..self.i].iter().collect();
                        self.i += 1;
                        v
                    }
                    '{' => {
                        self.i += 1;
                        format!("{{{}}}", self.braced()?)
                    }
                    _ => {
                        // `${1:text}` reste entier, même avec ses deux-points.
                        let s = self.i;
                        let mut depth = 0;
                        while let Some(c) = self.peek() {
                            if depth == 0 && (c.is_whitespace() || c == ']') {
                                break;
                            }
                            match c {
                                '{' => depth += 1,
                                '}' => depth -= 1,
                                _ => {}
                            }
                            self.i += 1;
                        }
                        self.s[s..self.i].iter().collect()
                    }
                });
            }
            n.set_attr(&name, value, boolean);
        }
    }
}

fn children_at<'a>(root: &'a mut Vec<Node>, path: &[usize]) -> Option<&'a mut Vec<Node>> {
    let mut list = root;
    for &i in path {
        list = &mut list.get_mut(i)?.children;
    }
    Some(list)
}

fn parse(abbr: &str) -> Option<Vec<Node>> {
    let mut p = Parser { s: abbr.chars().collect(), i: 0 };
    if p.s.is_empty() {
        return None;
    }
    let nodes = p.seq()?;
    (p.i == p.s.len()).then_some(nodes)
}

// ------------------------------------------------------------------ alias

/// Remplace un nom d'alias (`a`, `inp`, `!`) par son abréviation, fusionnée avec ce qui a été
/// écrit (attributs, classes, enfants). `seen` : les alias déjà suivis (`input` → `input`).
fn resolve(node: Node, seen: &mut Vec<String>, uses: &mut usize) -> Vec<Node> {
    let mut node = node;
    node.children = node.children.into_iter().flat_map(|c| resolve(c, &mut Vec::new(), uses)).collect();
    if node.group || node.name.is_empty() || seen.contains(&node.name) {
        return vec![node];
    }
    let Some(snip) = html_snippets().get(&node.name) else { return vec![node] };
    // Les champs numérotés d'un alias lui sont propres : `${1}` de `inp` n'est pas `${1}` de `input`.
    *uses += 1;
    let snip = snip.replace("${", &format!("${{a{uses}_"));
    let Some(parsed) = parse(&snip) else { return vec![node] };
    seen.push(node.name.clone());
    let mut out: Vec<Node> = parsed.into_iter().flat_map(|n| resolve(n, seen, uses)).collect();
    seen.pop();
    if out.len() == 1 && !out[0].group {
        let mut s = out.pop().unwrap_or_default();
        for a in node.attrs {
            s.set_attr(&a.name, a.value, a.boolean);
        }
        if node.text.is_some() {
            s.text = node.text;
        }
        s.repeat = node.repeat.or(s.repeat);
        s.self_close |= node.self_close;
        s.children.extend(node.children);
        return vec![s];
    }
    // Plusieurs éléments (`!`, `ri:a`) : la répétition porte sur l'ensemble.
    if node.repeat.is_some() {
        return vec![Node { group: true, repeat: node.repeat, children: out, ..Default::default() }];
    }
    out
}

// ------------------------------------------------------------------ rendu

/// Les champs du modèle produit.
#[derive(Default)]
struct Fields {
    /// (nom, valeur par défaut)
    list: Vec<(String, String)>,
    /// Champs nommés d'un alias (`${1}`), par (application de l'alias, numéro).
    named: HashMap<(usize, String), String>,
}

impl Fields {
    fn new_field(&mut self, default: &str) -> String {
        let name = format!("F{}", self.list.len() + 1);
        self.list.push((name.clone(), default.to_string()));
        format!("${name}$")
    }
}

/// La numérotation en cours : (rang, nombre).
type Num = Option<(usize, usize)>;

/// Un texte de l'abréviation, prêt pour le modèle : `$` numérotés, `${1:défaut}` en champs,
/// `\` échappe, les autres `$` doublés.
fn text_of(s: &str, num: Num, scope: usize, f: &mut Fields) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if i + 1 < c.len() => {
                if c[i + 1] == '$' {
                    out.push_str("$$");
                } else {
                    out.push(c[i + 1]);
                }
                i += 2;
            }
            '$' if c.get(i + 1) == Some(&'{') => {
                // `${1}`, `${1:défaut}`, `${lang}`.
                let mut j = i + 2;
                let mut depth = 1;
                while j < c.len() {
                    match c[j] {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                let inner: String = c[i + 2..j.min(c.len())].iter().collect();
                let (key, default) = inner.split_once(':').unwrap_or((inner.as_str(), ""));
                // `a3_lang` : la variable `lang` d'un alias.
                let bare = key.split_once('_').filter(|(a, _)| a.starts_with('a') && a[1..].bytes().all(|b| b.is_ascii_digit())).map_or(key, |(_, k)| k);
                if let Some(v) = variable(bare) {
                    out.push_str(v);
                } else {
                    let default = default.replace('$', "$$");
                    let id = (scope, key.to_string());
                    let field = match f.named.get(&id) {
                        Some(name) => name.clone(),
                        None => {
                            let name = f.new_field(&default);
                            f.named.insert(id, name.clone());
                            name
                        }
                    };
                    out.push_str(&field);
                }
                i = j + 1;
            }
            '$' => {
                let mut j = i;
                while j < c.len() && c[j] == '$' {
                    j += 1;
                }
                let width = j - i;
                let mut reverse = false;
                let mut base = 1usize;
                if c.get(j) == Some(&'@') {
                    j += 1;
                    if c.get(j) == Some(&'-') {
                        reverse = true;
                        j += 1;
                    }
                    let s = j;
                    while j < c.len() && c[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > s {
                        base = c[s..j].iter().collect::<String>().parse().unwrap_or(1);
                    }
                }
                let (k, n) = num.unwrap_or((0, 1));
                let v = if reverse { base + n - 1 - k } else { base + k };
                out.push_str(&format!("{v:0width$}"));
                i = j;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Un élément concret, après répétitions et alias.
enum Inst {
    Text(String),
    Elem { name: String, attrs: String, self_close: bool, content: Option<String>, children: Vec<Inst> },
}

struct Ctx {
    syntax: Syntax,
    fields: Fields,
    scope: usize,
    lorem: u64,
}

fn is_inline(name: &str) -> bool {
    INLINE.contains(&name.to_ascii_lowercase().as_str())
}

fn lorem_count(name: &str) -> Option<usize> {
    let rest = name.strip_prefix("lorem").or_else(|| name.strip_prefix("lipsum"))?;
    if rest.is_empty() {
        return Some(30);
    }
    rest.parse().ok().filter(|n| (1..=2000).contains(n))
}

const LOREM: &[&str] = &[
    "lorem", "ipsum", "dolor", "sit", "amet", "consectetur", "adipisicing", "elit", "sed", "do", "eiusmod", "tempor", "incididunt", "ut", "labore", "et", "dolore", "magna", "aliqua", "enim", "ad", "minim",
    "veniam", "quis", "nostrud", "exercitation", "ullamco", "laboris", "nisi", "aliquip", "ex", "ea", "commodo", "consequat", "duis", "aute", "irure", "in", "reprehenderit", "voluptate", "velit", "esse",
    "cillum", "fugiat", "nulla", "pariatur", "excepteur", "sint", "occaecat", "cupidatat", "non", "proident", "sunt", "culpa", "qui", "officia", "deserunt", "mollit", "anim", "id", "est", "laborum", "perspiciatis",
    "unde", "omnis", "iste", "natus", "error", "voluptatem", "accusantium", "doloremque", "laudantium", "totam", "rem", "aperiam", "eaque", "ipsa", "quae", "ab", "illo", "inventore", "veritatis", "quasi",
    "architecto", "beatae", "vitae", "dicta", "explicabo", "nemo", "ipsam", "quia", "voluptas", "aspernatur", "aut", "odit", "fugit", "consequuntur", "magni", "dolores", "eos", "ratione", "sequi", "nesciunt",
];

/// `n` mots de faux texte, en phrases ; le premier texte commence par « Lorem ipsum ».
fn lorem(n: usize, seed: u64) -> String {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut words: Vec<String> = Vec::with_capacity(n);
    for i in 0..n {
        let w = if seed == 0 && i < 5 { LOREM[i] } else { LOREM[(next() % LOREM.len() as u64) as usize] };
        words.push(w.to_string());
    }
    // Des phrases de 5 à 12 mots, avec une majuscule et un point (une virgule de temps en temps).
    let mut out = String::new();
    let mut in_sentence = 0usize;
    let mut len = 5 + (next() % 8) as usize;
    for (i, w) in words.iter().enumerate() {
        if in_sentence == 0 {
            let mut c = w.chars();
            if let Some(f) = c.next() {
                out.extend(f.to_uppercase());
                out.push_str(c.as_str());
            }
        } else {
            out.push_str(w);
        }
        in_sentence += 1;
        let last = i + 1 == n;
        if last || in_sentence >= len {
            out.push('.');
            in_sentence = 0;
            len = 5 + (next() % 8) as usize;
        } else if in_sentence == 3 && len > 8 {
            out.push(',');
        }
        if !last {
            out.push(' ');
        }
    }
    out
}

fn instantiate(nodes: &[Node], parent: &str, num: Num, cx: &mut Ctx) -> Vec<Inst> {
    let mut out = Vec::new();
    for n in nodes {
        let count = n.repeat.unwrap_or(1);
        for k in 0..count {
            let num = if n.repeat.is_some() { Some((k, count)) } else { num };
            if n.group {
                out.extend(instantiate(&n.children, parent, num, cx));
                continue;
            }
            if let Some(words) = lorem_count(&n.name).filter(|_| n.attrs.is_empty()) {
                let seed = cx.lorem;
                cx.lorem += 1;
                out.push(Inst::Text(lorem(words, seed).replace('$', "$$")));
                continue;
            }
            cx.scope += 1;
            let scope = cx.scope;
            if n.name.is_empty() && n.attrs.is_empty() {
                // Texte seul.
                out.push(Inst::Text(text_of(n.text.as_deref().unwrap_or(""), num, scope, &mut cx.fields)));
                out.extend(instantiate(&n.children, parent, num, cx));
                continue;
            }
            let name = if n.name.is_empty() { implicit_child(parent).to_string() } else { text_of(&n.name, num, scope, &mut cx.fields) };
            let mut attrs = String::new();
            for a in &n.attrs {
                let key = match (cx.syntax, a.name.as_str()) {
                    (Syntax::Jsx, "class") => "className",
                    (Syntax::Jsx, "for") => "htmlFor",
                    (_, k) => k,
                };
                attrs.push(' ');
                attrs.push_str(key);
                if a.boolean {
                    continue;
                }
                let v = match &a.value {
                    Some(v) if !v.is_empty() => text_of(v, num, scope, &mut cx.fields),
                    _ => cx.fields.new_field(""),
                };
                if cx.syntax == Syntax::Jsx && v.starts_with('{') && v.ends_with('}') {
                    attrs.push('=');
                    attrs.push_str(&v);
                } else {
                    attrs.push_str(&format!("=\"{v}\""));
                }
            }
            let void = n.self_close || VOID.contains(&name.to_ascii_lowercase().as_str());
            let content = n.text.as_ref().map(|t| text_of(t, num, scope, &mut cx.fields));
            let children = instantiate(&n.children, &name, num, cx);
            out.push(Inst::Elem { name, attrs, self_close: void, content, children });
        }
    }
    out
}

fn inst_inline(i: &Inst) -> bool {
    match i {
        Inst::Text(_) => true,
        Inst::Elem { name, .. } => is_inline(name),
    }
}

/// Les enfants vont-ils chacun sur sa ligne ? Oui s'il y a un élément de bloc, ou au moins
/// trois éléments en ligne côte à côte.
fn multiline(list: &[Inst]) -> bool {
    list.iter().any(|i| !inst_inline(i)) || list.iter().filter(|i| matches!(i, Inst::Elem { .. })).count() >= 3
}

fn render(list: &[Inst], depth: usize, cx: &mut Ctx, out: &mut String) {
    let multi = multiline(list);
    for (k, i) in list.iter().enumerate() {
        if multi && k > 0 {
            out.push('\n');
        }
        if multi {
            out.push_str(&"\t".repeat(depth));
        }
        render_one(i, depth, cx, out);
    }
}

fn render_one(i: &Inst, depth: usize, cx: &mut Ctx, out: &mut String) {
    match i {
        Inst::Text(t) => out.push_str(t),
        Inst::Elem { name, attrs, self_close, content, children } => {
            out.push('<');
            out.push_str(name);
            out.push_str(attrs);
            if *self_close {
                out.push_str(if cx.syntax == Syntax::Jsx { " />" } else { ">" });
                return;
            }
            out.push('>');
            let lower = name.to_ascii_lowercase();
            // Le contenu de `html` n'est pas indenté ; celui de `head` et `body` est sur ses lignes.
            let inner_depth = if lower == "html" { depth } else { depth + 1 };
            let always_block = matches!(lower.as_str(), "html" | "head" | "body");
            let mut inner: Vec<&Inst> = Vec::new();
            let text_inst;
            if let Some(t) = content {
                text_inst = Inst::Text(t.clone());
                inner.push(&text_inst);
            }
            inner.extend(children.iter());
            if inner.is_empty() {
                let f = cx.fields.new_field("");
                if always_block {
                    out.push_str(&format!("\n{}{f}\n{}", "\t".repeat(inner_depth), "\t".repeat(depth)));
                } else {
                    out.push_str(&f);
                }
            } else {
                let owned: Vec<Inst> = inner.iter().map(|i| clone_inst(i)).collect();
                if always_block || multiline(&owned) {
                    out.push('\n');
                    render_lines(&owned, inner_depth, cx, out);
                    out.push('\n');
                    out.push_str(&"\t".repeat(depth));
                } else {
                    render(&owned, inner_depth, cx, out);
                }
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        }
    }
}

/// Chaque élément sur sa ligne, indenté.
fn render_lines(list: &[Inst], depth: usize, cx: &mut Ctx, out: &mut String) {
    for (k, i) in list.iter().enumerate() {
        if k > 0 {
            out.push('\n');
        }
        out.push_str(&"\t".repeat(depth));
        render_one(i, depth, cx, out);
    }
}

fn clone_inst(i: &Inst) -> Inst {
    match i {
        Inst::Text(t) => Inst::Text(t.clone()),
        Inst::Elem { name, attrs, self_close, content, children } => {
            Inst::Elem { name: name.clone(), attrs: attrs.clone(), self_close: *self_close, content: content.clone(), children: children.iter().map(clone_inst).collect() }
        }
    }
}

/// Le modèle final : un seul arrêt vide devient la place du curseur ; sinon, les champs dans
/// l'ordre, puis `$END$` à la fin.
fn finish(abbr: &str, mut body: String, fields: Fields) -> Template {
    let mut vars: Vec<(String, String)> = fields.list.iter().filter(|(_, d)| !d.is_empty()).cloned().collect();
    if fields.list.len() == 1 && fields.list[0].1.is_empty() {
        body = body.replace(&format!("${}$", fields.list[0].0), "$END$");
        vars.clear();
    } else if !fields.list.is_empty() {
        body.push_str("$END$");
    }
    Template { abbr: abbr.to_string(), desc: "Emmet".into(), body, vars }
}

fn expand_markup(abbr: &str, syntax: Syntax) -> Option<Template> {
    let nodes = parse(abbr)?;
    let mut uses = 0;
    let nodes: Vec<Node> = nodes.into_iter().flat_map(|n| resolve(n, &mut Vec::new(), &mut uses)).collect();
    let mut cx = Ctx { syntax, fields: Fields::default(), scope: 0, lorem: 0 };
    let list = instantiate(&nodes, "", None, &mut cx);
    if list.is_empty() {
        return None;
    }
    let mut out = String::new();
    if multiline(&list) {
        render_lines(&list, 0, &mut cx, &mut out);
    } else {
        render(&list, 0, &mut cx, &mut out);
    }
    Some(finish(abbr, out, cx.fields))
}

// ------------------------------------------------------------------ CSS

const UNITLESS: &[&str] = &["z-index", "line-height", "opacity", "font-weight", "zoom", "flex", "flex-grow", "flex-shrink", "order", "orphans", "widows", "fill-opacity", "stroke-opacity", "columns", "column-count"];

const KEYWORD_ALIASES: &[(&str, &str)] = &[("a", "auto"), ("i", "inherit"), ("s", "solid"), ("da", "dashed"), ("do", "dotted"), ("t", "transparent"), ("n", "none")];

/// Une propriété : son nom, ses mots-clés (`block|none|flex`) ou sa valeur modèle.
struct Prop {
    name: String,
    keywords: Vec<String>,
    template: Option<String>,
}

fn prop_of(snippet: &str) -> Prop {
    let (name, rest) = match snippet.split_once(':') {
        Some((n, r)) => (n.trim().to_string(), r.trim().to_string()),
        None => (snippet.trim().to_string(), String::new()),
    };
    if rest.is_empty() {
        return Prop { name, keywords: Vec::new(), template: None };
    }
    let parts: Vec<String> = rest.split('|').map(str::to_string).collect();
    let first = parts[0].clone();
    if first.contains("${") || parts.len() == 1 {
        Prop { name, keywords: parts[1..].to_vec(), template: Some(first) }
    } else {
        Prop { name, keywords: parts, template: None }
    }
}

/// Le mot-clé qu'une abréviation désigne : exact, initiales (`ib` → inline-block), début,
/// lettres dans l'ordre.
fn match_keyword(abbr: &str, keywords: &[String]) -> Option<String> {
    let plain: Vec<&String> = keywords.iter().filter(|k| !k.contains("${")).collect();
    if let Some(k) = plain.iter().find(|k| k.as_str() == abbr) {
        return Some((*k).clone());
    }
    if let Some(k) = plain.iter().find(|k| k.contains('-') && k.split('-').filter_map(|p| p.chars().next()).collect::<String>() == abbr) {
        return Some((*k).clone());
    }
    if let Some(k) = plain.iter().find(|k| k.starts_with(abbr)) {
        return Some((*k).clone());
    }
    if let Some((_, v)) = KEYWORD_ALIASES.iter().find(|(a, _)| *a == abbr) {
        return Some(v.to_string());
    }
    plain
        .iter()
        .find(|k| {
            let mut it = k.chars();
            k.starts_with(abbr.chars().next().unwrap_or(' ')) && abbr.chars().all(|c| it.any(|x| x == c))
        })
        .map(|k| (*k).clone())
}

/// `10`, `-10`, `1.5`, `10p`, `100vh`, `10-20`, `10--20` : les valeurs numériques.
fn numeric_values(s: &str, prop: &str) -> Option<String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut values = Vec::new();
    while i < c.len() {
        let mut v = String::new();
        if c[i] == '-' {
            v.push('-');
            i += 1;
        }
        let start = i;
        while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
            i += 1;
        }
        if i == start {
            return None;
        }
        let number: String = c[start..i].iter().collect();
        number.parse::<f64>().ok()?;
        v.push_str(&number);
        let us = i;
        while i < c.len() && (c[i].is_ascii_alphabetic() || c[i] == '%') {
            i += 1;
        }
        let unit: String = c[us..i].iter().collect();
        let unit = match unit.as_str() {
            "" if number.trim_start_matches(['0', '.']).is_empty() => "",
            "" if UNITLESS.contains(&prop) => "",
            "" if number.contains('.') => "em",
            "" => "px",
            "p" => "%",
            "e" => "em",
            "x" => "ex",
            "r" => "rem",
            u => u,
        };
        v.push_str(unit);
        values.push(v);
        if i < c.len() {
            if c[i] != '-' {
                return None;
            }
            // `10-20` : séparateur ; `10--20` : séparateur puis négatif.
            i += 1;
            if i >= c.len() {
                return None;
            }
        }
    }
    (!values.is_empty()).then(|| values.join(" "))
}

fn color(s: &str) -> Option<String> {
    let hex = s.strip_prefix('#')?;
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(match hex.len() {
        1 => format!("#{}", hex.repeat(3)),
        2 => format!("#{}", hex.repeat(3)),
        3 | 4 | 6 | 8 => format!("#{hex}"),
        _ => return None,
    })
}

/// Une valeur abrégée pour une propriété.
fn value_for(v: &str, prop: &Prop) -> Option<String> {
    if v.is_empty() {
        return None;
    }
    if let Some(c) = color(v) {
        return Some(c);
    }
    if let Some(n) = numeric_values(v, &prop.name) {
        return Some(n);
    }
    if v.chars().all(|c| c.is_ascii_alphabetic() || c == '-') {
        return match_keyword(v, &prop.keywords);
    }
    None
}

fn css_line(part: &str, f: &mut Fields, scope: usize) -> Option<String> {
    let (part, important) = match part.strip_suffix('!') {
        Some(p) => (p, true),
        None => (part, false),
    };
    if part.is_empty() {
        return None;
    }
    let snippets = css_snippets();
    let imp = if important { " !important" } else { "" };
    // Un alias entier (`@m`, `bg:n`, `d`).
    if let Some(s) = snippets.get(part) {
        if s.contains('{') && !s.contains("${") || s.starts_with('@') || s.contains('\n') || part.starts_with('@') || s.starts_with("/*") {
            return Some(text_of(s, None, scope, f));
        }
        let prop = prop_of(s);
        let value = match (&prop.template, prop.keywords.first()) {
            (Some(t), _) => text_of(t, None, scope, f),
            (None, Some(k)) => f.new_field(k),
            (None, None) => f.new_field(""),
        };
        return Some(format!("{}: {value}{imp};", prop.name));
    }
    // `prop:valeur` (`d:f`, `w:auto`).
    if let Some((p, v)) = part.split_once(':')
        && let Some(s) = snippets.get(p)
    {
        let prop = prop_of(s);
        let value = value_for(v, &prop).unwrap_or_else(|| v.to_string());
        return Some(format!("{}: {value}{imp};", prop.name));
    }
    // Le plus long début connu, la suite étant une valeur (`m10`, `df`, `posa`, `c#f`).
    let chars: Vec<(usize, char)> = part.char_indices().collect();
    for k in (1..chars.len()).rev() {
        let (b, _) = chars[k];
        let (p, v) = part.split_at(b);
        let Some(s) = snippets.get(p) else { continue };
        let prop = prop_of(s);
        if let Some(value) = value_for(v, &prop) {
            return Some(format!("{}: {value}{imp};", prop.name));
        }
    }
    None
}

fn expand_css(abbr: &str) -> Option<Template> {
    let mut f = Fields::default();
    let mut lines = Vec::new();
    // `m10+p5` : plusieurs propriétés ; `+` en tête ou doublé n'en est pas une.
    for (k, part) in abbr.split('+').enumerate() {
        lines.push(css_line(part, &mut f, k + 1)?);
    }
    let body = lines.join("\n");
    Some(finish(abbr, body, f))
}

// ------------------------------------------------------------------ entrée

/// Déploie une abréviation : un modèle à insérer (`templates::expand_template`).
pub fn expand(abbr: &str, syntax: Syntax) -> Option<Template> {
    match syntax {
        Syntax::Css => expand_css(abbr),
        Syntax::Html | Syntax::Jsx => expand_markup(abbr, syntax),
    }
}

/// Une abréviation que Tab déploie : valide, et pas un simple mot quelconque (un mot seul doit
/// être une balise, un alias ou `lorem`).
pub fn expandable(abbr: &str, syntax: Syntax) -> Option<Template> {
    if abbr.is_empty() || abbr.len() > 500 {
        return None;
    }
    if syntax == Syntax::Css {
        return expand_css(abbr);
    }
    let first = abbr.chars().next()?;
    if !(first.is_alphabetic() || matches!(first, '.' | '#' | '[' | '{' | '(' | '!')) {
        return None;
    }
    let structured = abbr.contains(['>', '+', '^', '*', '#', '.', '[', '{', '(', '!']);
    if !structured {
        let name = abbr.strip_suffix('/').unwrap_or(abbr);
        let known = TAGS.contains(&name) || html_snippets().contains_key(name) || lorem_count(name).is_some();
        if !known {
            return None;
        }
    }
    expand_markup(abbr, syntax)
}

fn abbr_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '#' | '>' | '+' | '^' | '*' | '$' | '@' | '-' | '_' | ':' | '!' | '/' | '%')
}

/// Le début (octet) de l'abréviation qui se termine à la fin de `line` (le texte avant le
/// curseur), ou rien.
pub fn extract(line: &str, syntax: Syntax) -> Option<usize> {
    if syntax == Syntax::Css {
        let start = line.char_indices().rev().take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, ':' | '#' | '!' | '.' | '%' | '+' | '-' | '@')).last().map(|(i, _)| i)?;
        let abbr = &line[start..];
        return (abbr.chars().next()?.is_ascii_alphabetic() || abbr.starts_with('@')).then_some(start);
    }
    let mut brace = 0i32;
    let mut bracket = 0i32;
    let mut paren = 0i32;
    let mut start = 0;
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices().rev() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if bracket > 0 && (c == '"' || c == '\'') {
            quote = Some(c);
            continue;
        }
        match c {
            '}' => brace += 1,
            ']' if brace == 0 => bracket += 1,
            ')' if brace == 0 && bracket == 0 => paren += 1,
            // Dans un texte ou des attributs pas encore fermés : rien à déployer.
            '{' => {
                brace -= 1;
                if brace < 0 {
                    return None;
                }
            }
            '[' if brace == 0 => {
                bracket -= 1;
                if bracket < 0 {
                    return None;
                }
            }
            '(' if brace == 0 && bracket == 0 => {
                paren -= 1;
                if paren < 0 {
                    start = i + 1;
                    break;
                }
            }
            _ if brace > 0 || bracket > 0 => {}
            _ if abbr_char(c) => {}
            _ => {
                start = i + c.len_utf8();
                break;
            }
        }
    }
    if brace > 0 || bracket > 0 {
        return None;
    }
    let mut abbr = &line[start..];
    // Juste après `<div` ou `</p` : le nom d'une balise, pas une abréviation ; après `<div>`,
    // l'abréviation commence après le `>`.
    let before = &line[..start];
    if before.ends_with('<') || before.ends_with("</") {
        let gt = abbr.find('>')?;
        start += gt + 1;
        abbr = &line[start..];
    }
    while let Some(rest) = abbr.strip_prefix(['>', '+', '^']) {
        start += 1;
        abbr = rest;
    }
    (!abbr.is_empty()).then_some(start)
}

/// La position du dernier `open` non refermé par `close` dans `text`.
fn open_after(text: &str, open: &str, close: &str) -> Option<usize> {
    let o = text.rfind(open)?;
    match text.rfind(close) {
        Some(c) if c > o => None,
        _ => Some(o),
    }
}

/// Profondeur des accolades (commentaires `/* */` sautés).
fn brace_depth(text: &str) -> i32 {
    let mut depth = 0;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("/*") {
            rest = r.find("*/").map_or("", |e| &r[e + 2..]);
            continue;
        }
        let mut it = rest.chars();
        match it.next() {
            Some('{') => depth += 1,
            Some('}') => depth = (depth - 1).max(0),
            _ => {}
        }
        rest = it.as_str();
    }
    depth
}

/// Ce qu'Emmet produit au curseur, d'après le texte qui le précède (quelques dizaines de
/// milliers de caractères suffisent) : rien dans du PHP, une balise, un commentaire, un
/// `<script>`, ou du CSS hors d'un bloc.
pub fn syntax_at(host: Host, before: &str) -> Option<Syntax> {
    match host {
        Host::Css => (brace_depth(before) > 0).then_some(Syntax::Css),
        Host::Jsx => {
            let line = before.rsplit('\n').next().unwrap_or("");
            if open_after(before, "/*", "*/").is_some() || line.contains("//") {
                return None;
            }
            // Une chaîne ouverte sur la ligne (la coloration ne la voit pas toujours avant sa fin).
            if ['"', '\'', '`'].iter().any(|q| line.matches(*q).count() % 2 == 1) {
                return None;
            }
            if inside_tag(before) {
                return None;
            }
            Some(Syntax::Jsx)
        }
        Host::Html | Host::Php => {
            if host == Host::Php {
                let open = before.rfind("<?");
                let close = before.rfind("?>");
                if open.is_some_and(|o| close.is_none_or(|c| c < o)) {
                    return None;
                }
            }
            // Twig, Blade : `{{ … }}`, `{% … %}`, `{# … #}`.
            if open_after(before, "{{", "}}").is_some() || open_after(before, "{%", "%}").is_some() || open_after(before, "{#", "#}").is_some() || open_after(before, "{!!", "!!}").is_some() {
                return None;
            }
            if open_after(before, "<!--", "-->").is_some() {
                return None;
            }
            let lower = before.to_ascii_lowercase();
            if open_after(&lower, "<script", "</script").is_some() {
                return None;
            }
            if let Some(o) = open_after(&lower, "<style", "</style") {
                let inner = before[o..].find('>').map(|g| &before[o + g + 1..])?;
                return (brace_depth(inner) > 0).then_some(Syntax::Css);
            }
            if inside_tag(before) {
                return None;
            }
            Some(Syntax::Html)
        }
    }
}

/// Le curseur est-il dans une balise (`<div cla|`) ?
fn inside_tag(before: &str) -> bool {
    let b = before.as_bytes();
    let gt = before.rfind('>');
    let mut i = before.len();
    while let Some(lt) = before[..i].rfind('<') {
        if gt.is_some_and(|g| g > lt) {
            return false;
        }
        if b.get(lt + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/') {
            return true;
        }
        i = lt;
    }
    false
}

/// Le texte d'un modèle déployé, champs remplis de leurs valeurs par défaut (aperçu).
pub fn preview(t: &Template, unit: &str) -> String {
    templates::expand_template(t, "", unit, None).text
}

#[cfg(test)]
mod tests;
