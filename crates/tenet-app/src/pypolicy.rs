//! Les alertes des analyseurs de types Python (basedpyright, pyright, ty) réduites à ce qui
//! signale un vrai bug dans du code non annoté.
//!
//! Mesuré sur un corpus de code éprouvé (bibliothèque standard de Python 3.14, 30
//! bibliothèques installées, les scripts de l'utilisateur : 900 000 lignes) et sur 309 bugs
//! injectés un à un (fautes de frappe de variable, d'attribut, de module, import supprimé,
//! argument manquant ou en trop, mot-clé faux, `await` oublié) : basedpyright y signale 460
//! constats pour 1 000 lignes saines, presque tous venus de l'inférence de types (« type
//! inconnu », « peut-être None », « peut-être non définie », résultat d'appel ignoré) et
//! n'attrapant aucun bug. Gardés au premier plan : les noms inconnus, les erreurs de nombre ou
//! de nom d'arguments, les fautes de frappe d'attribut, les coroutines jamais attendues ; avec
//! les motifs ci-dessous, 0,7 constat pour 1 000 lignes sur la bibliothèque standard, 0,07 sur
//! les bibliothèques, pour 3 bugs injectés sur 4 attrapés. Le reste passe en discret ; les
//! règles du mode strict de basedpyright disparaissent. Un projet qui configure pyright
//! (pyrightconfig.json, `[tool.pyright]`, `[tool.basedpyright]`) garde ses règles telles quelles.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::editor::{Diagnostic, Severity};

/// Les règles que basedpyright active par défaut (mode « recommended ») mais que le mode
/// « standard » de pyright laisse de côté : sur du code non annoté, du bruit pur.
pub const PYRIGHT_STRICT_RULES: &[&str] = &[
    "reportAny", "reportExplicitAny", "reportUnknownArgumentType", "reportUnknownVariableType", "reportUnknownMemberType", "reportUnknownParameterType", "reportUnknownLambdaType",
    "reportUnusedCallResult", "reportUnannotatedClassAttribute", "reportMissingTypeArgument", "reportImplicitStringConcatenation", "reportMissingParameterType", "reportUnusedParameter",
    "reportMissingTypeStubs", "reportImportCycles", "reportUninitializedInstanceVariable", "reportImplicitOverride", "reportUnusedImport", "reportUnusedVariable", "reportUnusedClass",
    "reportUnusedFunction", "reportPrivateUsage", "reportPrivateLocalImportUsage", "reportUnnecessaryIsInstance", "reportUnnecessaryCast", "reportUnnecessaryComparison",
    "reportUnnecessaryContains", "reportUnnecessaryTypeIgnoreComment", "reportIgnoreCommentWithoutRule", "reportMissingSuperCall", "reportUnreachable", "reportUnsafeMultipleInheritance",
    "reportShadowedImports", "reportPropertyTypeMismatch", "reportUntypedFunctionDecorator", "reportUntypedClassDecorator", "reportUntypedBaseClass", "reportUntypedNamedTuple",
    "reportConstantRedefinition", "reportDeprecated", "reportImplicitAbstractClass", "reportInvalidCast", "reportCallInDefaultInitializer", "reportMatchNotExhaustive",
    "reportTypeCommentUsage", "reportImplicitRelativeImport", "reportInconsistentConstructor", "reportMissingModuleSource",
];

/// Les modules de la bibliothèque standard : un nom inconnu qui en est un vient d'un import
/// oublié, même employé partout.
const STDLIB: &[&str] = &["abc", "annotationlib", "antigravity", "argparse", "array", "ast", "asyncio", "atexit", "base64", "bdb", "binascii", "bisect", "builtins", "bz2", "cProfile", "calendar", "cmath", "cmd", "code", "codecs", "codeop", "collections", "colorsys", "compileall", "compression", "concurrent", "configparser", "contextlib", "contextvars", "copy", "copyreg", "csv", "ctypes", "curses", "dataclasses", "datetime", "dbm", "decimal", "difflib", "dis", "doctest", "email", "encodings", "ensurepip", "enum", "errno", "faulthandler", "fcntl", "filecmp", "fileinput", "fnmatch", "fractions", "ftplib", "functools", "gc", "genericpath", "getopt", "getpass", "gettext", "glob", "graphlib", "grp", "gzip", "hashlib", "heapq", "hmac", "html", "http", "idlelib", "imaplib", "importlib", "inspect", "io", "ipaddress", "itertools", "json", "keyword", "linecache", "locale", "logging", "lzma", "mailbox", "marshal", "math", "mimetypes", "mmap", "modulefinder", "msvcrt", "multiprocessing", "netrc", "nt", "ntpath", "nturl2path", "numbers", "opcode", "operator", "optparse", "os", "pathlib", "pdb", "pickle", "pickletools", "pkgutil", "platform", "plistlib", "poplib", "posix", "posixpath", "pprint", "profile", "pstats", "pty", "pwd", "py_compile", "pyclbr", "pydoc", "pydoc_data", "pyexpat", "queue", "quopri", "random", "re", "readline", "reprlib", "resource", "rlcompleter", "runpy", "sched", "secrets", "select", "selectors", "shelve", "shlex", "shutil", "signal", "site", "smtplib", "socket", "socketserver", "sqlite3", "sre_compile", "sre_constants", "sre_parse", "ssl", "stat", "statistics", "string", "stringprep", "struct", "subprocess", "symtable", "sys", "sysconfig", "syslog", "tabnanny", "tarfile", "tempfile", "termios", "textwrap", "this", "threading", "time", "timeit", "tkinter", "token", "tokenize", "tomllib", "trace", "traceback", "tracemalloc", "tty", "turtle", "turtledemo", "types", "typing", "unicodedata", "unittest", "urllib", "uuid", "venv", "warnings", "wave", "weakref", "webbrowser", "winreg", "winsound", "wsgiref", "xml", "xmlrpc", "zipapp", "zipfile", "zipimport", "zlib", "zoneinfo"];

/// Le projet de `path` configure pyright : ses règles s'appliquent telles quelles.
pub fn pyright_configured(path: &Path, root: &Path) -> bool {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d.join("pyrightconfig.json").is_file() {
            return true;
        }
        if std::fs::read_to_string(d.join("pyproject.toml")).is_ok_and(|t| t.contains("[tool.pyright") || t.contains("[tool.basedpyright")) {
            return true;
        }
        if d == root || !d.starts_with(root) {
            break;
        }
        dir = d.parent();
    }
    false
}

/// La règle d'un message (`… [reportAny]`, `… [unresolved-reference]`), sur sa première ligne.
fn rule_of(message: &str) -> &str {
    // Sur la première ligne (`… [rule]`) ; pyright met ses explications sur plusieurs lignes
    // et la règle à la fin de la dernière (`… [reportAttributeAccessIssue]`).
    fn rule(line: &str) -> Option<&str> {
        match line.trim_end().strip_suffix(']').and_then(|f| f.rsplit_once('[')) {
            Some((_, r)) if !r.is_empty() && !r.contains(' ') => Some(r),
            _ => None,
        }
    }
    let mut lines = message.lines().filter(|l| !l.starts_with("→ "));
    let first = lines.next().unwrap_or("");
    rule(first).or_else(|| lines.last().and_then(rule)).unwrap_or("")
}

/// Le texte d'origine de l'analyseur : ty le garde après « → ty : » quand le message est
/// reformulé.
fn original(message: &str) -> &str {
    match message.split_once("\n→ ty : ") {
        Some((_, raw)) => raw.lines().next().unwrap_or(""),
        None => message.lines().next().unwrap_or(""),
    }
}

/// Les noms cités dans un message, entre "…" ou `…`.
fn quoted(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for q in ['"', '`'] {
        let mut parts = s.split(q);
        parts.next();
        while let Some(inner) = parts.next() {
            out.push(inner);
            parts.next();
        }
    }
    out
}

/// Distance de Damerau-Levenshtein d'au plus 1 (une lettre ajoutée, retirée, changée ou deux
/// voisines échangées), hors simple différence de casse.
fn one_typo(a: &str, b: &str) -> bool {
    if a == b || a.eq_ignore_ascii_case(b) {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    match a.len() as isize - b.len() as isize {
        0 => {
            let d: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
            d.len() == 1 || (d.len() == 2 && d[1] == d[0] + 1 && a[d[0]] == b[d[1]] && a[d[1]] == b[d[0]])
        }
        1 | -1 => {
            let (s, l) = if a.len() < b.len() { (&a, &b) } else { (&b, &a) };
            (0..l.len()).any(|i| l[..i] == s[..i] && l[i + 1..] == s[i..])
        }
        _ => false,
    }
}

/// Ce que le texte du fichier dit pour juger un constat : combien de fois chaque nom y
/// figure, les attributs employés (`.nom`), un `from … import *`.
struct Text<'a> {
    lines: Vec<&'a str>,
    count: HashMap<&'a str, usize>,
    attrs: HashSet<&'a str>,
    star_import: bool,
}

impl<'a> Text<'a> {
    fn new(text: &'a str) -> Self {
        let mut count: HashMap<&str, usize> = HashMap::new();
        let mut attrs = HashSet::new();
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let w = &text[s..i];
                *count.entry(w).or_default() += 1;
                if s > 0 && b[s - 1] == b'.' {
                    attrs.insert(w);
                }
            } else {
                i += 1;
            }
        }
        let star_import = text.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("from ") && l.trim_end().ends_with("import *")
        });
        Text { lines: text.lines().collect(), count, attrs, star_import }
    }

    /// Un attribut voisin d'une lettre est employé ailleurs dans le fichier : `name` en est
    /// sans doute une faute de frappe.
    fn near_attribute(&self, name: &str) -> bool {
        name.len() >= 4 && self.attrs.iter().any(|a| a.len().abs_diff(name.len()) <= 1 && a.trim_start_matches('_') != name.trim_start_matches('_') && one_typo(a, name))
    }
}

/// Le type d'un receveur que l'inférence devine mal : None, `object`, un type de base ou un
/// conteneur (`list[Unknown]`, unions de dict et de list).
fn vague_type(class: &str) -> bool {
    let base = class.split('[').next().unwrap_or(class).trim_end_matches('*');
    class.contains("None") || class.contains('|') || matches!(base, "object" | "int" | "str" | "float" | "list" | "dict" | "bytes" | "tuple" | "bool" | "set")
}

/// Un constat certain : il reste au premier plan ; les autres passent en discret.
fn sure(d: &Diagnostic, t: &Text) -> bool {
    if d.breaks_syntax() {
        return true;
    }
    let first = original(&d.message);
    let line = t.lines.get(d.line).copied().unwrap_or("");
    let names = quoted(first);
    let name = names.first().copied().unwrap_or("");
    match rule_of(&d.message) {
        // Nom inconnu : une faute de frappe apparaît une ou deux fois ; un nom employé partout
        // vient de l'hôte (globaux fournis par l'application) ou d'un `import *`. Un module de
        // la bibliothèque standard : un import oublié.
        "reportUndefinedVariable" | "unresolved-reference" => !t.star_import && (t.count.get(name).copied().unwrap_or(0) <= 2 || STDLIB.contains(&name)),
        "reportUnboundVariable" | "reportUnusedCoroutine" | "unused-coroutine" => true,
        // Erreur de syntaxe de pyright (sans règle).
        "" => d.source != "ty" && d.severity == Severity::Error,
        // Le nombre ou le nom des arguments, pas leur type ; sans `*args` dépaqueté (sa
        // longueur n'est pas connue).
        "reportCallIssue" => ["Expected ", "Argument missing for parameter", "No parameter named"].iter().any(|k| first.contains(k)) && !first.contains("overload") && !line.contains("(*") && !line.contains(", *"),
        "missing-argument" | "unknown-argument" | "too-many-positional-arguments" => !line.contains("(*") && !line.contains(", *"),
        // Attribut inconnu : une faute de frappe (un voisin d'une lettre est employé ailleurs),
        // pas un attribut privé de module ni un receveur au type incertain.
        "reportAttributeAccessIssue" => {
            let module = first.contains("is not a known attribute of module");
            let access = first.starts_with("Cannot access attribute");
            let class = names.get(1).copied().unwrap_or("");
            (module && !name.starts_with('_') || access && !vague_type(class)) && t.near_attribute(name)
        }
        "unresolved-attribute" | "missing-attribute" => {
            let attr = names.iter().rev().find(|n| !n.contains(' ') && !n.contains('[')).copied().unwrap_or("");
            let class = names.first().copied().unwrap_or("");
            !vague_type(class) && t.near_attribute(attr)
        }
        _ => false,
    }
}

/// pyright explique un type refusé sur plusieurs lignes (`ConvertibleToInt`, `Buffer`, les
/// protocoles…) et met sa règle à la fin : la première ligne suffit, suivie de la règle (que
/// les filtres lisent là). Un même constat répété au même endroit n'est gardé qu'une fois.
fn shorten(list: &mut Vec<Diagnostic>) {
    for d in list.iter_mut() {
        let rule = rule_of(&d.message).to_string();
        let mut lines = d.message.lines();
        let first = lines.next().unwrap_or("").trim_end();
        if rule.is_empty() || first.ends_with(']') || !d.message.contains('\n') {
            continue;
        }
        let notes: Vec<&str> = lines.filter(|l| l.starts_with("→ ")).collect();
        let mut m = format!("{first} [{rule}]");
        for n in notes {
            m.push('\n');
            m.push_str(n);
        }
        d.message = m;
    }
    let mut seen = HashSet::new();
    list.retain(|d| seen.insert((d.line, d.col, d.end_line, d.end_col, d.message.clone())));
}

/// Les constats d'un analyseur de types Python sur `text` : sans configuration de pyright dans
/// le projet, les règles strictes de basedpyright retirées et le doute mis en discret.
pub fn apply(list: &mut Vec<Diagnostic>, text: &str, configured: bool) {
    shorten(list);
    if configured {
        return;
    }
    list.retain(|d| !PYRIGHT_STRICT_RULES.contains(&rule_of(&d.message)));
    let t = Text::new(text);
    for d in list.iter_mut() {
        if d.severity >= Severity::Warning && !sure(d, &t) {
            d.severity = Severity::Weak;
        }
    }
}

/// L'indentation d'une ligne (espaces et tabulations).
fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

/// Une expression seule évaluée pour l'exception qu'elle lève : dans le corps d'un `try:` qui
/// a un `except` (`try: intern` / `except NameError:`), ou d'un `with` qui attend une exception
/// (`pytest.raises`, `assertRaises`, `contextlib.suppress`).
fn probes_exception(lines: &[&str], at: usize) -> bool {
    let Some(own) = lines.get(at).map(|l| indent(l)) else { return false };
    let code = |l: &&str| !l.trim().is_empty() && !l.trim_start().starts_with('#');
    let Some((h, header)) = lines[..at].iter().enumerate().rev().find(|(_, l)| code(l) && indent(l) < own) else { return false };
    let head = header.trim();
    if head.starts_with("with ") || head.starts_with("async with ") {
        let h = head.to_ascii_lowercase();
        return h.contains("raises(") || h.contains("raisesregex(") || h.contains("suppress(");
    }
    if head == "try:" {
        let level = indent(header);
        return lines[h + 1..].iter().find(|l| code(l) && indent(l) <= level).is_some_and(|l| indent(l) == level && l.trim_start().starts_with("except"));
    }
    false
}

/// ruff : ce que le texte et l'emplacement du fichier disent de certains constats.
/// - une expression sans effet qui sert à provoquer une exception (B018) : discrète ;
/// - un import relatif inutilisé dans un `__init__.py` (F401) : c'est ce que le paquet expose
///   (`from .module import nom`), discret.
pub fn ruff(list: &mut [Diagnostic], path: &Path, text: &str) {
    let init = path.file_name().is_some_and(|n| n == "__init__.py");
    let mut lines: Option<Vec<&str>> = None;
    for d in list.iter_mut() {
        match rule_of(&d.message) {
            "B018" => {
                let lines = lines.get_or_insert_with(|| text.lines().collect());
                if probes_exception(lines, d.line) {
                    d.severity = Severity::Info;
                }
            }
            "F401" if init && quoted(d.message.lines().next().unwrap_or("")).first().is_some_and(|m| m.starts_with('.')) => d.severity = Severity::Info,
            _ => {}
        }
    }
}

/// Le fichier déclare un encodage autre que l'UTF-8 sur sa première ou sa deuxième ligne
/// (PEP 263 : `# -*- coding: latin-1 -*-`) : Python le lit.
fn declares_encoding(head: &[u8]) -> bool {
    let mut lines = head.split(|&b| b == b'\n').map(String::from_utf8_lossy);
    let cookie = |l: &str| -> Option<String> {
        let t = l.trim_start_matches([' ', '\t', '\x0c']);
        if !t.starts_with('#') {
            return None;
        }
        let (i, _) = t.match_indices("coding").find(|(i, _)| t[i + 6..].starts_with([':', '=']))?;
        let name: String = t[i + 7..].trim_start_matches([' ', '\t']).chars().take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.')).collect();
        (!name.is_empty()).then_some(name)
    };
    let first = lines.next().unwrap_or_default();
    let found = cookie(&first).or_else(|| {
        // La deuxième ligne ne compte que si la première est un commentaire ou vide.
        let t = first.trim();
        if t.is_empty() || t.starts_with('#') { lines.next().and_then(|l| cookie(&l)) } else { None }
    });
    found.is_some_and(|n| !matches!(n.to_ascii_lowercase().replace('_', "-").as_str(), "utf-8" | "utf8"))
}

/// Un module relatif (`.text`, `..pkg.mod`, `.`) importé par `file` existe sur le disque. ty ne
/// sait pas placer un paquet rangé sous un dossier qui n'est pas un nom de module
/// (`tools/import-analyzer/analyzer/`) : il le dit introuvable alors que Python l'importe.
fn relative_exists(file: &Path, module: &str, line: &str) -> bool {
    let rest = module.trim_start_matches('.');
    let mut base = file.parent();
    for _ in 1..module.len() - rest.len() {
        base = base.and_then(Path::parent);
    }
    let Some(base) = base else { return false };
    let found = |p: &Path| p.with_extension("py").is_file() || p.with_extension("pyi").is_file() || p.is_dir();
    if !rest.is_empty() {
        return found(&base.join(rest.replace('.', "/")));
    }
    // `from . import a, b` : chaque nom est un module du paquet ou figure dans son __init__.py.
    let init = std::fs::read_to_string(base.join("__init__.py")).unwrap_or_default();
    let init = Text::new(&init);
    let Some((_, names)) = line.split_once(" import ") else { return false };
    let names: Vec<&str> = names.split(',').map(|n| n.split(" as ").next().unwrap_or("").trim_matches(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == '\\')).collect();
    !names.is_empty() && names.iter().all(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_') && (found(&base.join(n)) || init.count.contains_key(n)))
}

/// ty : ce que le disque dit de certains constats (après [`apply`]).
/// - « fichier illisible » (pas de l'UTF-8) : retiré si le fichier déclare son encodage (ty ne
///   lit que l'UTF-8, Python lit l'encodage déclaré) ; sinon Python 3 refuse aussi de le lire :
///   expliqué, au premier plan ;
/// - un module relatif dit introuvable mais présent sur le disque : retiré.
pub fn ty_on_disk(list: &mut Vec<Diagnostic>, path: &Path, text: &str) {
    if !list.iter().any(|d| matches!(rule_of(&d.message), "io" | "import-not-found")) {
        return;
    }
    let lines: Vec<&str> = text.lines().collect();
    list.retain_mut(|d| match rule_of(&d.message) {
        "io" if d.message.contains("UTF-8") => {
            let mut head = [0u8; 1024];
            let n = std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
            if declares_encoding(&head[..n]) {
                return false;
            }
            let raw = original(&d.message).trim_end_matches(" [io]").to_string();
            d.message = format!("{} [io]\n→ ty : {raw}", crate::i18n::t("Fichier qui n'est pas en UTF-8 et ne déclare pas son encodage : Python 3 refuse de le lire. Convertissez-le en UTF-8 ou déclarez l'encodage en tête (# -*- coding: latin-1 -*-)"));
            d.severity = d.severity.max(Severity::Warning);
            true
        }
        "import-not-found" => {
            let module = quoted(original(&d.message)).first().copied().unwrap_or("");
            !(module.starts_with('.') && relative_exists(path, module, lines.get(d.line).copied().unwrap_or("")))
        }
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(line: usize, message: &str) -> Diagnostic {
        Diagnostic { line, col: 0, end_line: line, end_col: 1, severity: Severity::Error, message: message.to_string(), source: "basedpyright", related: Vec::new() }
    }

    fn kept(text: &str, line: usize, message: &str) -> bool {
        let mut l = vec![diag(line, message)];
        apply(&mut l, text, false);
        l.first().is_some_and(|d| d.severity >= Severity::Warning)
    }

    /// Les faux positifs relevés sur le corpus passent en discret ; les bugs injectés restent.
    #[test]
    fn only_real_bugs_stay_in_front() {
        // Résultat d'appel ignoré (mode strict) : retiré.
        let mut l = vec![diag(0, "Result of call expression is of type \"int\" and is not used [reportUnusedCallResult]")];
        apply(&mut l, "os.write(1, b'x')\n", false);
        assert!(l.is_empty());
        // Peut-être None (Popen.stdout avec stdout=PIPE) : discret.
        assert!(!kept("p.stdout.close()\n", 0, "\"close\" is not a known attribute of \"None\" [reportOptionalMemberAccess]"));
        assert!(!kept("x = base\n", 0, "\"base\" is possibly unbound [reportPossiblyUnboundVariable]"));
        // Faute de frappe de variable : gardée ; global de l'hôte employé partout : discret.
        assert!(kept("total = 1\nprint(totla)\n", 1, "\"totla\" is not defined [reportUndefinedVariable]"));
        let host = "a = CreateComponent(1)\nb = CreateComponent(2)\nc = CreateComponent(3)\n";
        assert!(!kept(host, 0, "\"CreateComponent\" is not defined [reportUndefinedVariable]"));
        // Import oublié d'un module de la bibliothèque standard, même employé partout : gardé.
        assert!(kept("os.getcwd()\nos.sep\nos.sep\n", 0, "\"os\" is not defined [reportUndefinedVariable]"));
        // Nombre d'arguments : gardé ; avec *args dépaqueté : discret.
        assert!(kept("f(1, 2)\n", 0, "Expected 1 positional argument [reportCallIssue]"));
        assert!(!kept("f(*a[:-1], 2)\n", 0, "Expected 7 positional arguments [reportCallIssue]"));
        // Faute de frappe d'attribut (voisin employé ailleurs) : gardée ; attribut privé de
        // module, receveur incertain, nom sans voisin : discret.
        assert!(kept("self.total = 0\nself.totla += 1\n", 1, "Cannot access attribute \"totla\" for class \"Acc*\" [reportAttributeAccessIssue]"));
        assert!(kept("os.path.join(a)\nos.path.joinx(b)\n", 1, "\"joinx\" is not a known attribute of module \"os.path\" [reportAttributeAccessIssue]"));
        assert!(!kept("socket._GLOBAL_DEFAULT_TIMEOUT\n", 0, "\"_GLOBAL_DEFAULT_TIMEOUT\" is not a known attribute of module \"socket\" [reportAttributeAccessIssue]"));
        assert!(!kept("x.gets()\nx.get(1)\n", 1, "Cannot access attribute \"gets\" for class \"list[Unknown]\" [reportAttributeAccessIssue]"));
        assert!(!kept("self.sock = self._context.wrap()\n", 0, "Cannot access attribute \"_context\" for class \"Conn*\" [reportAttributeAccessIssue]"));
    }

    /// pyright : la règle à la fin d'un message sur plusieurs lignes (deploy.py).
    #[test]
    fn multiline_pyright_messages() {
        let m = "Cannot assign to attribute \"log_label\" for class \"Step*\"\n  Expression of type \"Literal['files']\" cannot be assigned to attribute \"log_label\" of class \"Step\"\n    \"Literal['files']\" is not assignable to \"None\" [reportAttributeAccessIssue]";
        assert_eq!(rule_of(m), "reportAttributeAccessIssue");
        let mut l = vec![diag(0, m), diag(0, m)];
        apply(&mut l, "", true);
        assert_eq!(l.len(), 1, "doublon exact fusionné");
        assert_eq!(l[0].message, "Cannot assign to attribute \"log_label\" for class \"Step*\" [reportAttributeAccessIssue]");
        assert!(!kept("STEP.log_label = 'files'\n", 0, m));
        let m = "Argument of type \"str | None\" cannot be assigned to parameter \"s\" of type \"str\" in function \"die\"\n  \"None\" is not assignable to \"str\" [reportArgumentType]";
        assert!(!kept("die(prepare_error())\n", 0, m));
        // Une vraie erreur de syntaxe (sans règle) reste.
        assert!(kept("def (:\n", 0, "Expected expression"));
    }

    #[test]
    fn ty_messages_use_the_original_text() {
        let mut l = vec![Diagnostic { source: "ty", ..diag(1, "Attribut inconnu [unresolved-attribute]\n→ ty : Object of type `Acc` has no attribute `totla`") }];
        apply(&mut l, "self.total = 0\nself.totla += 1\n", false);
        assert_eq!(l[0].severity, Severity::Error);
        assert_eq!(rule_of("x: list[int] is wrong"), "");
        assert_eq!(rule_of("Expected expression"), "");
    }

    fn ruff_diag(line: usize, sev: Severity, message: &str) -> Diagnostic {
        Diagnostic { source: "ruff", severity: sev, ..diag(line, message) }
    }

    /// Une expression évaluée pour l'exception qu'elle lève n'est pas « sans effet » ; une
    /// vraie expression oubliée reste.
    #[test]
    fn ruff_useless_expression_that_probes_an_exception() {
        let text = "try:\n    unicode\nexcept NameError:\n    unicode = str\n\ndef test(p):\n    with pytest.raises(ValueError):\n        p.size\n    with self.assertRaises(KeyError):\n        d['k']\n    p.size\n    try:\n        p.size\n    finally:\n        pass\n";
        let mut l: Vec<Diagnostic> = [1, 7, 9, 10, 12].iter().map(|&i| ruff_diag(i, Severity::Warning, "Found useless expression. [B018]")).collect();
        ruff(&mut l, Path::new("a.py"), text);
        let sev: Vec<Severity> = l.iter().map(|d| d.severity).collect();
        assert_eq!(sev, [Severity::Info, Severity::Info, Severity::Info, Severity::Warning, Severity::Warning]);
    }

    /// Un `__init__.py` expose ses modules : `from .mod import nom` n'y est pas un import oublié ;
    /// un module tiers importé pour rien, si.
    #[test]
    fn ruff_reexports_in_package_init() {
        let mut l = vec![ruff_diag(0, Severity::Weak, "`.core.run` est importé mais jamais utilisé [F401]\n→ ruff : `.core.run` imported but unused"), ruff_diag(1, Severity::Weak, "`os` est importé mais jamais utilisé [F401]\n→ ruff : `os` imported but unused")];
        let text = "from .core import run\nimport os\n";
        let mut other = l.clone();
        ruff(&mut l, Path::new("pkg/__init__.py"), text);
        assert_eq!((l[0].severity, l[1].severity), (Severity::Info, Severity::Weak));
        ruff(&mut other, Path::new("pkg/main.py"), text);
        assert_eq!(other[0].severity, Severity::Weak);
    }

    #[test]
    fn encoding_declarations() {
        assert!(declares_encoding(b"# -*- coding: latin-1 -*-\nx = 1\n"));
        assert!(declares_encoding(b"#!/usr/bin/env python\n# vim: set fileencoding=cp1252 :\n"));
        // Ni `coding = …` (espace avant le signe), ni sur la deuxième ligne après du code, ni UTF-8.
        assert!(!declares_encoding(b"#coding = iso-8859-1\n"));
        assert!(!declares_encoding(b"x = 1\n# coding: latin-1\n"));
        assert!(!declares_encoding(b"# coding: utf-8\n"));
        assert!(!declares_encoding(b"x = 1\n"));
    }

    #[test]
    fn ty_on_disk_checks_encoding_and_relative_modules() {
        let dir = std::env::temp_dir().join(format!("tenet-ty-disk-{}", std::process::id()));
        let pkg = dir.join("tools/my-tool/pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("__init__.py"), "VERSION = 1\n").unwrap();
        std::fs::write(pkg.join("text.py"), "X = 1\n").unwrap();
        let file = pkg.join("m.py");
        let text = "from .text import X\nfrom . import text, VERSION\nfrom .nope import Y\nfrom . import missing\n";
        std::fs::write(&file, text).unwrap();
        let nf = |line: usize, m: &str| Diagnostic { source: "ty", severity: Severity::Weak, ..diag(line, &format!("Module `{m}` introuvable [import-not-found]\n→ ty : Cannot resolve imported module `{m}`")) };
        let mut l = vec![nf(0, ".text"), nf(1, "."), nf(2, ".nope"), nf(3, ".")];
        ty_on_disk(&mut l, &file, text);
        assert_eq!(l.iter().map(|d| d.line).collect::<Vec<_>>(), [2, 3], "seuls les modules absents restent");

        let io = || vec![Diagnostic { source: "ty", severity: Severity::Weak, ..diag(0, "Failed to read file: stream did not contain valid UTF-8 [io]") }];
        let latin = dir.join("l.py");
        std::fs::write(&latin, b"# -*- coding: latin-1 -*-\ns = '\xe9t\xe9'\n").unwrap();
        let mut l = io();
        ty_on_disk(&mut l, &latin, "");
        assert!(l.is_empty(), "encodage déclaré : Python le lit");
        std::fs::write(&latin, b"s = '\xe9t\xe9'\n").unwrap();
        let mut l = io();
        ty_on_disk(&mut l, &latin, "");
        assert_eq!(l[0].severity, Severity::Warning);
        assert!(l[0].message.ends_with("[io]\n→ ty : Failed to read file: stream did not contain valid UTF-8"), "{}", l[0].message);
        assert_eq!(rule_of(&l[0].message), "io");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_configuration_is_respected() {
        let dir = std::env::temp_dir().join(format!("tenet-pyright-cfg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        let file = dir.join("pkg/a.py");
        assert!(!pyright_configured(&file, &dir));
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
        assert!(!pyright_configured(&file, &dir));
        std::fs::write(dir.join("pyproject.toml"), "[tool.basedpyright]\ntypeCheckingMode = \"all\"\n").unwrap();
        assert!(pyright_configured(&file, &dir));
        let mut l = vec![diag(0, "x [reportAny]")];
        apply(&mut l, "", true);
        assert_eq!(l.len(), 1, "configuré : rien n'est retiré");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Vérification sur un vrai fichier : la sortie JSON de basedpyright (`--outputjson`) passée
/// par le tri, les constats restés au premier plan imprimés.
///   TENET_PY_FILE=script.py TENET_PY_JSON=sortie.json cargo test --profile fast -p tenet-app py_policy_on_file -- --ignored --nocapture
#[cfg(test)]
#[test]
#[ignore]
fn py_policy_on_file() {
    let file = std::path::PathBuf::from(std::env::var("TENET_PY_FILE").unwrap());
    let raw = std::fs::read_to_string(std::env::var("TENET_PY_JSON").unwrap()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw[raw.find('{').unwrap()..]).unwrap();
    let mut list = crate::lint::parse_pyright_for_tests(&v);
    let before = list.iter().filter(|d| d.severity >= Severity::Warning).count();
    apply(&mut list, &std::fs::read_to_string(&file).unwrap(), false);
    let front: Vec<&Diagnostic> = list.iter().filter(|d| d.severity >= Severity::Warning).collect();
    println!("premier plan : {before} → {}", front.len());
    for d in front {
        println!("  {}:{} {:?} {}", file.display(), d.line + 1, d.severity, d.message.lines().next().unwrap_or(""));
    }
}
