use super::safedelete::*;
use super::*;

/// La cible sous le curseur « | », et le texte après suppression.
fn delete(lang: Language, marked: &str) -> Option<(DeleteTarget, String)> {
    let p = marked.find('|').unwrap();
    let src = marked.replacen('|', "", 1);
    let tree = super::parse(lang, &src).unwrap();
    let t = delete_target(lang, tree.root_node(), src.as_bytes(), p)?;
    let out = apply(&src, &t.edits);
    let check = super::parse(lang, &out).unwrap();
    assert!(!check.root_node().has_error(), "syntaxe cassée :\n{out}");
    Some((t, out))
}

const P: Language = Language::Php;

const PHP: &str = "<?php
class Cart
{
    const MAX = 10, MIN = 1;
    private $items = [], $total;

    /**
     * Ajoute.
     */
    public function add($item, $qty = 1)
    {
        $this->items[] = $item;
    }

    public function clear()
    {
        $this->items = [];
    }
}

function helper($a, $b)
{
    return $a;
}
";

fn at(src: &str, needle: &str) -> String {
    let i = src.find(needle).unwrap_or_else(|| panic!("{needle}"));
    format!("{}|{}", &src[..i], &src[i..])
}

#[test]
fn deletes_a_method_with_its_phpdoc() {
    let (t, out) = delete(P, &at(PHP, "add(")).unwrap();
    assert_eq!((t.kind, t.name.as_str(), t.class.as_deref()), (DeleteKind::Method, "add", Some("Cart")));
    assert_eq!(t.lines, 6..13);
    assert!(out.contains("    private $items = [], $total;\n\n    public function clear()"), "{out}");
    assert!(!out.contains("Ajoute"));
}

#[test]
fn deletes_the_last_method_without_leaving_a_blank_line() {
    let (_, out) = delete(P, &at(PHP, "clear()")).unwrap();
    assert!(out.contains("        $this->items[] = $item;\n    }\n}\n"), "{out}");
}

#[test]
fn deletes_one_element_of_a_property_or_constant_list() {
    let (t, out) = delete(P, &at(PHP, "$total")).unwrap();
    assert_eq!((t.kind, t.name.as_str()), (DeleteKind::Property, "total"));
    assert!(out.contains("    private $items = [];\n"), "{out}");
    let (t, out) = delete(P, &at(PHP, "MAX")).unwrap();
    assert_eq!((t.kind, t.name.as_str()), (DeleteKind::Constant, "MAX"));
    assert!(out.contains("    const MIN = 1;\n"), "{out}");
    let (_, out) = delete(P, &at(PHP, "MIN")).unwrap();
    assert!(out.contains("    const MAX = 10;\n"), "{out}");
}

#[test]
fn deletes_a_whole_property_declaration() {
    let src = "<?php\nclass A\n{\n    /** @var int */\n    private int $n = 0;\n\n    public function f() {}\n}\n";
    let (t, out) = delete(P, &at(src, "$n")).unwrap();
    assert_eq!(t.kind, DeleteKind::Property);
    assert_eq!(out, "<?php\nclass A\n{\n    public function f() {}\n}\n");
}

#[test]
fn deletes_a_function_and_a_class() {
    let (t, out) = delete(P, &at(PHP, "helper")).unwrap();
    assert_eq!((t.kind, t.name.as_str(), t.class.as_deref()), (DeleteKind::Function, "helper", None));
    assert!(out.ends_with("    }\n}\n"), "{out:?}");
    let (t, out) = delete(P, &at(PHP, "Cart")).unwrap();
    assert_eq!(t.kind, DeleteKind::Class);
    assert!(!t.whole_file, "une fonction reste dans le fichier");
    assert!(out.starts_with("<?php\nfunction helper"), "{out}");
}

#[test]
fn a_class_alone_in_its_file_deletes_the_file() {
    let src = "<?php\nnamespace App;\n\nclass Solo\n{\n}\n";
    let (t, _) = delete(P, &at(src, "Solo")).unwrap();
    assert!(t.whole_file);
}

#[test]
fn deletes_a_parameter_and_the_matching_arguments() {
    let (t, out) = delete(P, &at(PHP, "$b)")).unwrap();
    assert_eq!((t.kind, t.name.as_str(), t.param), (DeleteKind::Parameter, "$b", Some(1)));
    assert!(t.local_uses.is_empty());
    assert!(out.contains("function helper($a)\n"), "{out}");
    let calls = "<?php\nhelper(1, 2);\n$x = helper(f(), [3]);\n";
    let tree = super::parse(P, calls).unwrap();
    let (edits, n, skipped) = drop_argument_calls(P, tree.root_node(), calls.as_bytes(), &t);
    assert_eq!((n, skipped), (2, 0));
    assert_eq!(apply(calls, &edits), "<?php\nhelper(1);\n$x = helper(f());\n");
}

#[test]
fn a_used_parameter_reports_its_uses() {
    let (t, _) = delete(P, &at(PHP, "$a, $b")).unwrap();
    assert_eq!(t.local_uses.len(), 1);
    let (t, _) = delete(P, &at(PHP, "$item, ")).unwrap();
    assert_eq!(t.local_uses.len(), 1);
    let (t, out) = delete(P, &at(PHP, "$qty")).unwrap();
    assert!(t.local_uses.is_empty());
    assert!(out.contains("public function add($item)\n"), "{out}");
}

#[test]
fn nothing_to_delete_inside_a_body() {
    assert!(delete(P, &at(PHP, "items[] = ")).is_none());
    assert!(delete(P, &at(PHP, "return $a")).is_none());
}

#[test]
fn javascript_targets() {
    let src = "class A {\n  count = 0;\n\n  inc(step) {\n    this.count += 1;\n  }\n}\n\nexport function util(x, y) {\n  return x;\n}\n";
    let (t, out) = delete(Language::JavaScript, &at(src, "inc(")).unwrap();
    assert_eq!((t.kind, t.name.as_str(), t.class.as_deref()), (DeleteKind::Method, "inc", Some("A")));
    assert_eq!(out, "class A {\n  count = 0;\n}\n\nexport function util(x, y) {\n  return x;\n}\n");
    let (t, out) = delete(Language::JavaScript, &at(src, "util")).unwrap();
    assert_eq!(t.kind, DeleteKind::Function);
    assert!(!out.contains("export"), "{out}");
    let (t, out) = delete(Language::JavaScript, &at(src, "y)")).unwrap();
    assert_eq!((t.kind, t.name.as_str()), (DeleteKind::Parameter, "y"));
    assert!(out.contains("function util(x) {"), "{out}");
    let (t, _) = delete(Language::JavaScript, &at(src, "count = 0")).unwrap();
    assert_eq!((t.kind, t.name.as_str()), (DeleteKind::Property, "count"));
    let calls = "util(1, 2);\n";
    let tree = super::parse(Language::JavaScript, calls).unwrap();
    let (t, _) = delete(Language::JavaScript, &at(src, "y)")).unwrap();
    let (edits, n, _) = drop_argument_calls(Language::JavaScript, tree.root_node(), calls.as_bytes(), &t);
    assert_eq!(n, 1);
    assert_eq!(apply(calls, &edits), "util(1);\n");
}

#[test]
fn python_targets() {
    let src = "class A:\n    @staticmethod\n    def make(a, b=1):\n        return a\n\n    def run(self):\n        pass\n\n\ndef free(x):\n    return 1\n";
    let (t, out) = delete(Language::Python, &at(src, "make")).unwrap();
    assert_eq!((t.kind, t.class.as_deref()), (DeleteKind::Method, Some("A")));
    assert_eq!(out, "class A:\n    def run(self):\n        pass\n\n\ndef free(x):\n    return 1\n");
    let (t, out) = delete(Language::Python, &at(src, "x)")).unwrap();
    assert_eq!((t.kind, t.name.as_str()), (DeleteKind::Parameter, "x"));
    assert!(t.local_uses.is_empty());
    assert!(out.contains("def free():"), "{out}");
    assert!(delete(Language::Python, &at(src, "self)")).is_none(), "self ne se supprime pas");
    let (t, _) = delete(Language::Python, &at(src, "free")).unwrap();
    assert_eq!(t.kind, DeleteKind::Function);
}
