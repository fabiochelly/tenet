use super::inline::*;
use super::*;

const P: Language = Language::Php;
const J: Language = Language::JavaScript;
const PY: Language = Language::Python;

/// La méthode dont l'en-tête porte « | » : l'analyse, ou le refus.
fn source(lang: Language, marked: &str) -> (String, Res<InlineSource>) {
    let p = marked.find('|').unwrap();
    let src = marked.replacen('|', "", 1);
    let tree = super::parse(lang, &src).unwrap();
    let s = inline_source(lang, tree.root_node(), src.as_bytes(), p);
    (src, s)
}

/// Intègre tous les appels ; rend le texte (syntaxe vérifiée) et les refus.
fn inline_every(lang: Language, marked: &str, remove: bool) -> Result<(String, Vec<&'static str>), &'static str> {
    let (src, s) = source(lang, marked);
    let s = s?;
    let tree = super::parse(lang, &src).unwrap();
    let pos = call_positions(lang, tree.root_node(), src.as_bytes(), &s);
    let (mut out, _, refused) = inline_all(lang, &src, &s, &pos);
    if remove && refused.is_empty() {
        out = remove_declaration(lang, &out, &s).unwrap();
    }
    let check = super::parse(lang, &out).unwrap();
    assert!(!check.root_node().has_error(), "syntaxe cassée :\n{out}");
    Ok((out, refused.into_iter().map(|r| r.1).collect()))
}

fn ok(lang: Language, marked: &str) -> String {
    let (out, refused) = inline_every(lang, marked, true).unwrap_or_else(|e| panic!("refus : {e}"));
    assert!(refused.is_empty(), "appels refusés : {refused:?}\n{out}");
    out
}

fn refused(lang: Language, marked: &str) -> &'static str {
    match inline_every(lang, marked, false) {
        Err(e) => e,
        Ok((out, r)) => *r.first().unwrap_or_else(|| panic!("pas de refus :\n{out}")),
    }
}

// ------------------------------------------------------------------ PHP

#[test]
fn php_expression_body_replaces_the_call() {
    let out = ok(P, "<?php\nclass M\n{\n    private function |double($x)\n    {\n        return $x * 2;\n    }\n\n    public function run($a)\n    {\n        $y = $this->double($a + 1);\n        return $y;\n    }\n}\n");
    assert_eq!(out, "<?php\nclass M\n{\n    public function run($a)\n    {\n        $y = ($a + 1) * 2;\n        return $y;\n    }\n}\n");
}

#[test]
fn php_result_in_a_larger_expression_gets_parentheses() {
    let out = ok(P, "<?php\nfunction |plus($a, $b) { return $a + $b; }\necho plus(1, 2) * 3;\n");
    assert_eq!(out, "<?php\necho (1 + 2) * 3;\n");
}

#[test]
fn php_parameter_read_twice_with_a_complex_argument_gets_a_variable() {
    let out = ok(P, "<?php\nfunction |sq($n)\n{\n    return $n * $n;\n}\n\necho sq(rand());\n");
    assert_eq!(out, "<?php\n$n = rand();\necho $n * $n;\n");
}

#[test]
fn php_statements_then_the_returned_value() {
    let src = "<?php
function |total($items)
{
    $sum = 0;
    foreach ($items as $i) {
        $sum += $i;
    }
    return $sum;
}

function run($list)
{
    $t = total($list) + 1;
    return $t;
}
";
    let out = ok(P, src);
    assert_eq!(out, "<?php\nfunction run($list)\n{\n    $sum = 0;\n    foreach ($list as $i) {\n        $sum += $i;\n    }\n    $t = $sum + 1;\n    return $t;\n}\n");
}

#[test]
fn php_locals_are_renamed_when_the_caller_has_them() {
    let src = "<?php
function |total($items)
{
    $sum = 0;
    foreach ($items as $i) {
        $sum += $i;
    }
    return $sum;
}

function run($list)
{
    $sum = 'déjà';
    $t = total($list);
    return $sum . $t;
}
";
    let out = ok(P, src);
    assert!(out.contains("    $sum2 = 0;\n    foreach ($list as $i) {\n        $sum2 += $i;\n    }\n    $t = $sum2;\n"), "{out}");
}

#[test]
fn php_void_method_called_as_a_statement() {
    let src = "<?php
class Log
{
    public $lines = [];

    public function |add($m)
    {
        $this->lines[] = $m;
        echo $m;
    }
}

$log = new Log();
$log->add('a');
";
    let out = ok(P, src);
    assert!(out.ends_with("$log = new Log();\n$log->lines[] = 'a';\necho 'a';\n"), "{out}");
    assert!(!out.contains("function add"), "{out}");
}

#[test]
fn php_this_stays_this_inside_the_class() {
    let src = "<?php
class Cart
{
    private $items = [];

    private function |put($p)
    {
        $this->items[] = $p;
    }

    public function addTwo($a, $b)
    {
        $this->put($a);
        self::put($b);
    }
}
";
    let out = ok(P, src);
    assert!(out.contains("    public function addTwo($a, $b)\n    {\n        $this->items[] = $a;\n        $this->items[] = $b;\n    }\n"), "{out}");
}

#[test]
fn php_private_members_outside_the_class_are_refused() {
    let src = "<?php
class Cart
{
    private $items = [];

    public function |put($p)
    {
        $this->items[] = $p;
    }
}
$c = new Cart();
$c->put(1);
";
    assert_eq!(refused(P, src), "La méthode utilise des membres privés, et l'appel est hors de sa classe");
}

#[test]
fn php_defaults_and_named_arguments() {
    let out = ok(P, "<?php\nfunction |f($a, $b = 10) { return $a - $b; }\n$x = f(1);\n$y = f(b: 2, a: 3);\n");
    assert_eq!(out, "<?php\n$x = 1 - 10;\n$y = 3 - 2;\n");
}

#[test]
fn php_two_calls_in_one_statement() {
    let src = "<?php
function |half($v)
{
    $h = $v / 2;
    return $h;
}

function run()
{
    $x = half(4) + half(8);
}
";
    let out = ok(P, src);
    assert!(out.contains("    $h = 4 / 2;\n    $h2 = 8 / 2;\n    $x = $h + $h2;\n"), "{out}");
}

#[test]
fn php_only_the_call_under_the_caret() {
    let src = "<?php\nfunction twice($v) { return $v * 2; }\n$a = twice(1);\n$b = twice(2);\n";
    let tree = super::parse(P, src).unwrap();
    let s = inline_source(P, tree.root_node(), src.as_bytes(), src.find("twice").unwrap()).unwrap();
    let call = src.rfind("twice").unwrap();
    let (out, n, refused) = inline_all(P, src, &s, &[call]);
    assert_eq!((n, refused.len()), (1, 0));
    assert_eq!(out, "<?php\nfunction twice($v) { return $v * 2; }\n$a = twice(1);\n$b = 2 * 2;\n");
}

#[test]
fn php_written_parameter_gets_its_own_variable() {
    let out = ok(P, "<?php\nfunction |inc($n)\n{\n    $n++;\n    return $n;\n}\n\n$k = 5;\n$r = inc($k);\n");
    assert_eq!(out, "<?php\n$k = 5;\n$n = $k;\n$n++;\n$r = $n;\n");
}

#[test]
fn php_parameter_inside_a_string() {
    let out = ok(P, "<?php\nfunction |hello($name)\n{\n    return \"Bonjour $name\";\n}\n\necho hello('Ana');\n");
    assert_eq!(out, "<?php\n$name = 'Ana';\necho \"Bonjour $name\";\n");
}

#[test]
fn php_refusals() {
    assert_eq!(refused(P, "<?php\nfunction |f($a) { if ($a) { return 1; } return 2; }\nf(1);\n"), "La méthode a plusieurs return");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { if ($a) { return 1; } echo 2; }\nf(1);\n"), "Le return n'est pas à la fin de la méthode");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { return $a ? f($a - 1) : 0; }\nf(1);\n"), "La méthode est récursive");
    assert_eq!(refused(P, "<?php\nfunction |f() { yield 1; }\nf();\n"), "La méthode est un générateur");
    assert_eq!(refused(P, "<?php\nfunction |f(...$a) { return $a; }\nf(1);\n"), "La méthode a un paramètre variadique");
    assert_eq!(refused(P, "<?php\nfunction |f(&$a) { $a = 1; }\nf($x);\n"), "La méthode a un paramètre par référence ou promu");
    assert_eq!(refused(P, "<?php\nabstract class A { abstract function |f(); }\n"), "La méthode n'a pas de corps");
    assert_eq!(refused(P, "<?php\nfunction |f() { static $n = 0; return ++$n; }\nf();\n"), "La méthode utilise func_get_args(), compact(), static ou global");
    assert_eq!(refused(P, "<?php\nclass A { function |__construct() {} }\n"), "Un constructeur ne s'intègre pas");
    assert_eq!(refused(P, "<?php\nfunction |f() { echo 1; }\n$x = f();\n"), "La méthode ne rend pas de valeur");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { $b = $a; return $b; }\nwhile (f($i)) {}\n"), "L'appel est dans une condition ou une boucle : intégration impossible");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { $b = $a; return $b; }\n$x = $y && f(1);\n"), "L'appel est dans une condition ou une boucle : intégration impossible");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { return $a; }\nf(...$args);\n"), "Argument déplié : intégration impossible");
    assert_eq!(refused(P, "<?php\nfunction |f($a) { return $a; }\nf();\n"), "Argument manquant");
    assert_eq!(refused(P, "<?php\nclass A { function |f() { return parent::g(); } }\nclass B { function g(A $a) { return $a->f(); } }\n"), "La méthode utilise self::, static::, parent:: ou super, et l'appel est hors de sa classe");
}

#[test]
fn php_expression_body_in_a_condition_is_fine() {
    let out = ok(P, "<?php\nfunction |big($n) { return $n > 10; }\nwhile (big($i)) { $i--; }\n");
    assert_eq!(out, "<?php\nwhile ($i > 10) { $i--; }\n");
}

#[test]
fn php_complex_receiver_used_twice_gets_a_variable() {
    let src = "<?php
class P
{
    public $x = 1;
    public $y = 2;

    public function |sum()
    {
        return $this->x + $this->y;
    }
}

echo make()->sum();
";
    let out = ok(P, src);
    assert!(out.ends_with("$object = make();\necho $object->x + $object->y;\n"), "{out}");
}

#[test]
fn php_alt_enter_offers_inline_method_on_header_and_calls() {
    let src = "<?php\nfunction twice($v) { return $v * 2; }\n$a = twice(1);\n";
    let tree = super::parse(P, src).unwrap();
    let on_decl = available(P, tree.root_node(), src.as_bytes(), src.find("twice").unwrap()..src.find("twice").unwrap());
    assert!(on_decl.contains(&"Intégrer la méthode…"), "{on_decl:?}");
    let c = src.rfind("twice").unwrap() + 2;
    assert!(available(P, tree.root_node(), src.as_bytes(), c..c).contains(&"Intégrer la méthode…"));
    let body = src.find("$v * 2").unwrap();
    assert!(!available(P, tree.root_node(), src.as_bytes(), body..body).contains(&"Intégrer la méthode…"));
}

// ------------------------------------------------------------------ JavaScript

#[test]
fn js_function_expression_body() {
    let out = ok(J, "function |add(a, b) {\n  return a + b;\n}\n\nconst s = add(1, x) * 2;\n");
    assert_eq!(out, "const s = (1 + x) * 2;\n");
}

#[test]
fn js_method_with_statements_and_this() {
    let src = "class Vec {\n  |norm(v) {\n    const len = Math.hypot(v.x, v.y);\n    return v.x / len;\n  }\n\n  run(p) {\n    const r = this.norm(p);\n    return r;\n  }\n}\n";
    let out = ok(J, src);
    assert_eq!(out, "class Vec {\n  run(p) {\n    const len = Math.hypot(p.x, p.y);\n    const r = p.x / len;\n    return r;\n  }\n}\n");
}

#[test]
fn js_receiver_replaces_this() {
    let src = "class Counter {\n  |bump(n) {\n    this.count += n;\n  }\n}\nconst c = new Counter();\nc.bump(2);\n";
    let out = ok(J, src);
    assert!(out.ends_with("const c = new Counter();\nc.count += 2;\n"), "{out}");
}

#[test]
fn js_refusals() {
    assert_eq!(refused(J, "function |f() {\n  return arguments.length;\n}\nf(1);\n"), "La fonction utilise arguments");
    assert_eq!(refused(J, "function |f(a) {\n  if (a) return 1;\n  return 2;\n}\nf(1);\n"), "La méthode a plusieurs return");
    assert_eq!(refused(J, "function |f(...a) {\n  return a;\n}\nf(1);\n"), "La méthode a un paramètre variadique");
    assert_eq!(refused(J, "function |f({a}) {\n  return a;\n}\nf(o);\n"), "La méthode a un paramètre déstructuré");
    assert_eq!(refused(J, "function |f(a) {\n  return f(a);\n}\nf(1);\n"), "La méthode est récursive");
}

// ------------------------------------------------------------------ Python

#[test]
fn python_function_with_statements() {
    let out = ok(PY, "def |area(w, h):\n    s = w * h\n    return s\n\n\nx = area(2, 3) + 1\n");
    assert_eq!(out, "s = 2 * 3\nx = s + 1\n");
}

#[test]
fn python_method_with_self() {
    let src = "class Shop:\n    def |price(self, n):\n        return self.unit * n\n\n    def total(self, k):\n        t = self.price(k) + 1\n        return t\n";
    let out = ok(PY, src);
    assert_eq!(out, "class Shop:\n    def total(self, k):\n        t = (self.unit * k) + 1\n        return t\n");
}

#[test]
fn python_void_function_as_a_statement() {
    let out = ok(PY, "def |greet(name):\n    \"\"\"Salue.\"\"\"\n    print(\"bonjour\", name)\n\n\ngreet(\"Ana\")\n");
    assert_eq!(out, "print(\"bonjour\", \"Ana\")\n");
}

#[test]
fn python_refusals() {
    assert_eq!(refused(PY, "def |f(a):\n    if a:\n        return 1\n    return 2\n\nf(1)\n"), "La méthode a plusieurs return");
    assert_eq!(refused(PY, "def |f(*a):\n    return a\n\nf(1)\n"), "La méthode a un paramètre variadique");
    assert_eq!(refused(PY, "def |f():\n    global g\n    return g\n\nf()\n"), "La méthode utilise global ou nonlocal");
    assert_eq!(refused(PY, "def |f():\n    yield 1\n\nf()\n"), "La méthode est un générateur");
    assert_eq!(refused(PY, "@cache\ndef |f():\n    return 1\n\nf()\n"), "La méthode a des décorateurs");
    assert_eq!(refused(PY, "def |f(a):\n    b = a\n    return b\n\nif x: y = f(1)\n"), "L'instruction n'est pas seule sur sa ligne");
}
