use super::*;
use crate::syntax::Syntax;

fn parse(lang: Language, src: &str) -> tree_sitter::Tree {
    let rope = ropey::Rope::from_str(src);
    Syntax::new(lang, &rope).unwrap().tree().unwrap().clone()
}

/// Le texte sans syntaxe cassée.
fn assert_parses(lang: Language, src: &str) {
    let tree = parse(lang, src);
    assert!(!tree.root_node().has_error(), "syntaxe cassée :\n{src}\n{}", tree.root_node().to_sexp());
}

/// Sélection marquée par « « » et « » » (ou un curseur « | ») ; renvoie (texte, plage).
fn marked(src: &str) -> (String, Range<usize>) {
    if let Some(a) = src.find('«') {
        let s = src.replacen('«', "", 1);
        let b = s.find('»').unwrap();
        (s.replacen('»', "", 1), a..b)
    } else {
        let p = src.find('|').unwrap();
        (src.replacen('|', "", 1), p..p)
    }
}

fn run(lang: Language, src: &str, f: impl Fn(Node, &[u8], Range<usize>) -> Res<Intention>) -> Res<String> {
    let (src, sel) = marked(src);
    let tree = parse(lang, &src);
    let it = f(tree.root_node(), src.as_bytes(), sel)?;
    let out = apply(&src, &it.edits);
    assert_parses(lang, &out);
    Ok(out)
}

const P: Language = Language::Php;
const J: Language = Language::JavaScript;
const PY: Language = Language::Python;

// ------------------------------------------------------------------ extraire une variable

fn ev(lang: Language, src: &str, name: &str, all: bool) -> Res<String> {
    run(lang, src, |root, s, sel| {
        let c = expression_candidates(lang, root, s, sel);
        let first = c.first().ok_or("aucune")?;
        extract_variable(lang, root, s, first.range.clone(), name, all)
    })
}

#[test]
fn extract_variable_php() {
    let src = "<?php\nclass A {\n    function f($id) {\n        if (count(«$this->getUser($id)->roles») > 0) {\n            return 1;\n        }\n    }\n}\n";
    assert_eq!(
        ev(P, src, "$roles", false).unwrap(),
        "<?php\nclass A {\n    function f($id) {\n        $roles = $this->getUser($id)->roles;\n        if (count($roles) > 0) {\n            return 1;\n        }\n    }\n}\n"
    );
    // Au curseur : la plus petite expression d'abord, puis les englobantes.
    let (s, sel) = marked("<?php\n$total = db::row(\"SELECT 1\")['n'] + 1|0;\n");
    let tree = parse(P, &s);
    let c = expression_candidates(P, tree.root_node(), s.as_bytes(), sel);
    let labels: Vec<&str> = c.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["10", "db::row(\"SELECT 1\")['n'] + 10"]);
    // Toutes les occurrences, déclarée avant la première.
    let src = "<?php\nfunction f($a) {\n    echo strtolower($a->name);\n    if ($x) {\n        log(«strtolower($a->name)»);\n    }\n}\n";
    assert_eq!(
        ev(P, src, "$name", true).unwrap(),
        "<?php\nfunction f($a) {\n    $name = strtolower($a->name);\n    echo $name;\n    if ($x) {\n        log($name);\n    }\n}\n"
    );
    // Dans une interpolation.
    let src = "<?php\n$s = \"Bonjour «$u->name» !\";\n";
    assert_eq!(ev(P, src, "$n", false).unwrap(), "<?php\n$n = $u->name;\n$s = \"Bonjour {$n} !\";\n");
    // Refus : condition de boucle, corps sans accolades.
    assert!(ev(P, "<?php\nwhile («next($a)») {}\n", "$n", false).is_err());
    assert!(ev(P, "<?php\nif ($a) echo «f($b)»;\n", "$n", false).is_err());
    assert!(ev(P, "<?php\n$f = fn($x) => «$x * 2»;\n", "$n", false).is_err());
}

#[test]
fn suggested_names() {
    let names = |lang: Language, src: &str| {
        let (s, sel) = marked(src);
        let tree = parse(lang, &s);
        let c = expression_candidates(lang, tree.root_node(), s.as_bytes(), sel);
        suggest_variable(lang, tree.root_node(), s.as_bytes(), c[0].range.clone())
    };
    assert_eq!(names(P, "<?php\nfoo(«$this->getUser()»);"), "$user");
    assert_eq!(names(P, "<?php\nfoo(«count($x)»);"), "$count");
    assert_eq!(names(P, "<?php\nfoo(«db::row('x')»);"), "$row");
    assert_eq!(names(P, "<?php\nfoo(«$row['client_id']»);"), "$clientId");
    assert_eq!(names(P, "<?php\nfoo(«new Facture()»);"), "$facture");
    assert_eq!(names(P, "<?php\nfunction f() { $user = 1; foo(«$this->getUser()»); }"), "$user2");
    assert_eq!(names(J, "foo(«a.getUserName()»);"), "userName");
    assert_eq!(names(PY, "foo(«a.get_user_name()»)"), "user_name");
    assert_eq!(names(PY, "foo(«len(x)»)"), "len_value");
}

#[test]
fn extract_variable_js_python() {
    assert_eq!(ev(J, "function f(a) {\n  return «a.b.c(1)» + 2;\n}\n", "c", false).unwrap(), "function f(a) {\n  const c = a.b.c(1);\n  return c + 2;\n}\n");
    assert_eq!(ev(PY, "def f(a):\n    return «a.items()» + 1\n", "items", false).unwrap(), "def f(a):\n    items = a.items()\n    return items + 1\n");
    assert_eq!(ev(PY, "def f(a):\n    print(«a * 2»)\n    print(a * 2)\n", "d", true).unwrap(), "def f(a):\n    d = a * 2\n    print(d)\n    print(d)\n");
}

/// Toutes les occurrences : pas au-delà d'une affectation d'une variable de l'expression.
#[test]
fn extract_variable_all_stops_at_reassignment() {
    let src = "<?php\nfunction f($a, $i) {\n    echo «$a[$i]»;\n    g($a[$i]);\n    $i++;\n    return $a[$i];\n}\n";
    assert_eq!(ev(P, src, "v", true).unwrap(), "<?php\nfunction f($a, $i) {\n    $v = $a[$i];\n    echo $v;\n    g($v);\n    $i++;\n    return $a[$i];\n}\n");
}

// ------------------------------------------------------------------ extraire une constante

fn ec(lang: Language, src: &str, name: &str, all: bool) -> Res<String> {
    run(lang, src, |root, s, sel| {
        let lit = literal_at(lang, root, s, sel).ok_or("aucun")?;
        extract_constant(lang, root, s, lit, name, all)
    })
}

#[test]
fn extract_constant_php() {
    let src = "<?php\nclass Facture {\n    const TVA = 20;\n\n    function statut() {\n        return $this->etat == 'pay|ee' ? 1 : 0;\n    }\n}\n";
    assert_eq!(
        ec(P, src, "PAYEE", false).unwrap(),
        "<?php\nclass Facture {\n    const TVA = 20;\n    const PAYEE = 'payee';\n\n    function statut() {\n        return $this->etat == self::PAYEE ? 1 : 0;\n    }\n}\n"
    );
    let src = "<?php\nclass A {\n    public $x;\n\n    function f() { return 4|2 + 42; }\n}\n";
    assert_eq!(ec(P, src, "ANSWER", true).unwrap(), "<?php\nclass A {\n    const ANSWER = 42;\n\n    public $x;\n\n    function f() { return self::ANSWER + self::ANSWER; }\n}\n");
    // Hors classe : en tête de fichier, après les define() existants.
    let src = "<?php\ndefine('A', 1);\n\nfunction f() { return 'ht|ml'; }\n";
    assert_eq!(ec(P, src, "FORMAT", false).unwrap(), "<?php\ndefine('A', 1);\ndefine('FORMAT', 'html');\n\nfunction f() { return FORMAT; }\n");
    let src = "<?php\n\nfunction f() { return 3.1|4; }\n";
    assert_eq!(ec(P, src, "PI", false).unwrap(), "<?php\nconst PI = 3.14;\n\nfunction f() { return PI; }\n");
    let (s, sel) = marked("<?php\nclass A { function f() { return 'en attente|'; } }");
    let tree = parse(P, &s);
    let lit = literal_at(P, tree.root_node(), s.as_bytes(), sel).unwrap();
    assert_eq!(suggest_constant(P, tree.root_node(), s.as_bytes(), lit), "EN_ATTENTE");
}

#[test]
fn extract_constant_js_python() {
    assert_eq!(ec(J, "import a from 'a';\n\nfunction f() { return 'gr|een'; }\n", "GREEN", false).unwrap(), "import a from 'a';\n\nconst GREEN = 'green';\n\nfunction f() { return GREEN; }\n");
    assert_eq!(ec(PY, "import os\n\ndef f():\n    return 6|0\n", "TIMEOUT", false).unwrap(), "import os\n\nTIMEOUT = 60\n\ndef f():\n    return TIMEOUT\n");
}

// ------------------------------------------------------------------ intégrer une variable

fn iv(lang: Language, src: &str) -> Res<String> {
    run(lang, src, |root, s, sel| inline_variable(lang, root, s, sel.start))
}

#[test]
fn inline_variable_php() {
    let src = "<?php\nfunction f($a) {\n    $t|otal = $a + 1;\n    echo $total * 2;\n    g($total);\n}\n";
    assert_eq!(iv(P, src).unwrap(), "<?php\nfunction f($a) {\n    echo ($a + 1) * 2;\n    g($a + 1);\n}\n");
    let src = "<?php\nfunction f($u) {\n    $name = $u->name;\n    return \"Bonjour $na|me\";\n}\n";
    assert_eq!(iv(P, src).unwrap(), "<?php\nfunction f($u) {\n    return \"Bonjour {$u->name}\";\n}\n");
    assert_eq!(iv(P, "<?php\nfunction f() {\n    $x| = 1;\n    $x = 2;\n    return $x;\n}\n"), Err("La variable n'est pas lue après cette affectation"));
    assert_eq!(iv(P, "<?php\nfunction f() {\n    $x| = 1;\n    $x++;\n}\n"), Err("La variable n'est pas lue après cette affectation"));
    assert!(iv(P, "<?php\nfunction f($x|) { return $x; }\n").is_err());
    assert!(iv(P, "<?php\nfunction f($d) {\n    $s| = $d['s'] ?? [];\n    if (isset($s[0])) echo \"{$s[0]['n']}\";\n}\n").is_err());
    assert!(iv(P, "<?php\nfunction f($d) {\n    $r| = db::row('x');\n    echo \"Doc $r[name]\";\n}\n").is_err());
    assert_eq!(iv(P, "<?php\nfunction f($k) {\n    $c| = $list[$k];\n    $k = 2;\n    return $c;\n}\n"), Err("Une variable de l'expression change avant un usage"));
}

/// Plusieurs affectations, comme IntelliJ : celle choisie remplace les lectures qu'elle atteint.
#[test]
fn inline_variable_several_assignments() {
    let f = |body: &str| format!("<?php\nfunction f($c, $l) {{\n{body}}}\n");
    // Curseur sur la première : jusqu'à la réaffectation, qui écrase toujours.
    assert_eq!(iv(P, &f("    $x| = a();\n    echo $x;\n    $x = 2;\n    return $x;\n")).unwrap(), f("    echo a();\n    $x = 2;\n    return $x;\n"));
    // Sur la seconde, ou sur une lecture qu'elle atteint.
    assert_eq!(iv(P, &f("    $x = 1;\n    echo $x;\n    $x| = 2;\n    return $x;\n")).unwrap(), f("    $x = 1;\n    echo $x;\n    return 2;\n"));
    assert_eq!(iv(P, &f("    $x = 1;\n    echo $x;\n    $x = 2;\n    return $|x;\n")).unwrap(), f("    $x = 1;\n    echo $x;\n    return 2;\n"));
    // Réaffectation conditionnelle ou `.=` : la suite peut encore lire la valeur, l'affectation reste.
    assert_eq!(iv(P, &f("    $x| = 1;\n    echo $x;\n    if ($c) {\n        $x = 2;\n    }\n    return $x;\n")).unwrap(), f("    $x = 1;\n    echo 1;\n    if ($c) {\n        $x = 2;\n    }\n    return $x;\n"));
    assert_eq!(iv(P, &f("    $s| = 'a';\n    echo $s;\n    $s .= 'b';\n    return $s;\n")).unwrap(), f("    $s = 'a';\n    echo 'a';\n    $s .= 'b';\n    return $s;\n"));
    // Une lecture après le bloc de l'affectation n'est pas toujours précédée d'elle.
    assert_eq!(iv(P, &f("    if ($c) {\n        $x| = 1;\n        echo $x;\n    }\n    return $x;\n")).unwrap(), f("    if ($c) {\n        $x = 1;\n        echo 1;\n    }\n    return $x;\n"));
    // Boucles : dans le corps, la lecture qui précède voit le tour d'avant.
    assert_eq!(iv(P, &f("    foreach ($l as $v) {\n        $x| = $v * 2;\n        echo $x;\n    }\n")).unwrap(), f("    foreach ($l as $v) {\n        echo $v * 2;\n    }\n"));
    assert_eq!(iv(P, &f("    foreach ($l as $v) {\n        echo $x;\n        $x| = $v;\n        g($x);\n    }\n")).unwrap(), f("    foreach ($l as $v) {\n        echo $x;\n        $x = $v;\n        g($v);\n    }\n"));
    assert_eq!(iv(P, &f("    $x| = 1;\n    while ($c) {\n        echo $x;\n        $x = 2;\n    }\n")), Err("La variable est réaffectée dans une boucle"));
    assert_eq!(iv(P, &f("    $x| = $x + 1;\n    return $x;\n")), Err("La valeur dépend de la variable elle-même"));
    assert_eq!(iv(P, &f("    echo $|x;\n    $x = 1;\n")), Err("La variable est lue avant son affectation"));
    // Sur un usage : curseur avant le `$`, au milieu, à la fin, ou l'usage sélectionné.
    let src = "    $t = $c + 1;\n    g(«$t»);\n    return $t;\n";
    let want = f("    g($c + 1);\n    return $c + 1;\n");
    for body in [src.to_string(), src.replace('«', "").replace('»', "").replacen("g($t)", "g(|$t)", 1), src.replace('«', "").replace('»', "").replacen("g($t)", "g($|t)", 1), src.replace('«', "").replace('»', "").replacen("return $t", "return $t|", 1), src.replace("«$t»", "$t").replacen("return $t", "return «$t»", 1)] {
        assert_eq!(iv(P, &f(&body)).unwrap(), want, "{body}");
    }
    // JavaScript et Python : même règle.
    assert_eq!(iv(PY, "def f(c):\n    x| = c + 1\n    print(x)\n    x = 2\n    return x\n").unwrap(), "def f(c):\n    print(c + 1)\n    x = 2\n    return x\n");
    assert_eq!(iv(J, "function f(c) {\n  let x| = c + 1;\n  g(x);\n  x = 2;\n  return x;\n}\n").unwrap(), "function f(c) {\n  g(c + 1);\n  x = 2;\n  return x;\n}\n");
}

#[test]
fn inline_variable_js_python() {
    assert_eq!(iv(J, "function f(a) {\n  const s|um = a + 1;\n  return {sum, d: sum * 2};\n}\n").unwrap(), "function f(a) {\n  return {sum: a + 1, d: (a + 1) * 2};\n}\n");
    assert_eq!(iv(PY, "def f(a):\n    n = len(a)\n    return n| + 1\n").unwrap(), "def f(a):\n    return len(a) + 1\n");
}

// ------------------------------------------------------------------ extraire une méthode

fn em(lang: Language, src: &str, name: &str) -> Res<String> {
    run(lang, src, |root, s, sel| extract_method(lang, root, s, sel, name))
}

#[test]
fn extract_method_php() {
    let src = "<?php
class Commande {
    public function total($lignes, $remise)
    {
        $sum = 0;
«        foreach ($lignes as $l) {
            $sum += $l['prix'] * $l['qte'];
        }
»        return $sum * (1 - $remise);
    }
}
";
    assert_eq!(
        em(P, src, "addLines").unwrap(),
        "<?php
class Commande {
    public function total($lignes, $remise)
    {
        $sum = 0;
        $sum = $this->addLines($lignes, $sum);
        return $sum * (1 - $remise);
    }

    private function addLines($lignes, $sum)
    {
        foreach ($lignes as $l) {
            $sum += $l['prix'] * $l['qte'];
        }
        return $sum;
    }
}
"
    );
    // Méthode statique, plusieurs valeurs rendues.
    let src = "<?php
class Db {
    static function f($id) {
        «$row = db::row(\"SELECT * FROM t WHERE id=$id\");
        $name = $row['name'];»
        return [$row, $name];
    }
}
";
    assert_eq!(
        em(P, src, "load").unwrap(),
        "<?php
class Db {
    static function f($id) {
        [$row, $name] = self::load($id);
        return [$row, $name];
    }

    private static function load($id) {
        $row = db::row(\"SELECT * FROM t WHERE id=$id\");
        $name = $row['name'];
        return [$row, $name];
    }
}
"
    );
    // Hors classe : une fonction ; une expression : rendue.
    let src = "<?php\nfunction f($a, $b) {\n    return «$a * $b + 1»;\n}\n";
    assert_eq!(em(P, src, "calc").unwrap(), "<?php\nfunction f($a, $b) {\n    return calc($a, $b);\n}\n\nfunction calc($a, $b) {\n    return $a * $b + 1;\n}\n");
    // Dans un case : sans l'étiquette.
    let src = "<?php\nfunction f($t, $v) {\n    switch ($t) {\n        case 'date':\n«            $v = trim($v);\n»            break;\n    }\n    return $v;\n}\n";
    assert!(em(P, src, "clean").unwrap().contains("case 'date':\n            $v = clean($v);\n            break;"));
    assert!(em(P, "<?php\n«use A\\B;\nfoo();»\n", "g").is_err());
    assert!(em(P, "<?php\nfunction f($a) {\n    «if ($a) return 1;»\n    return 2;\n}\n", "g").is_err());
    assert!(em(P, "<?php\nfunction f($a) {\n    $x = «1;\n    $y» = 2;\n}\n", "g").is_err());
}

#[test]
fn extract_method_js_python() {
    let src = "class K {\n  m(a) {\n    «const b = a * 2;\n    console.log(b);»\n    return b;\n  }\n}\n";
    assert_eq!(em(J, src, "dbl").unwrap(), "class K {\n  m(a) {\n    const b = this.dbl(a);\n    return b;\n  }\n\n  dbl(a) {\n    const b = a * 2;\n    console.log(b);\n    return b;\n  }\n}\n");
    let src = "def f(a):\n    «x = a + 1\n    y = x * 2»\n    return x, y\n";
    assert_eq!(em(PY, src, "g").unwrap(), "def f(a):\n    x, y = g(a)\n    return x, y\n\n\ndef g(a):\n    x = a + 1\n    y = x * 2\n    return x, y\n");
    // Au niveau du module : la fonction avant l'appel (pas de remontée en Python), sans paramètres.
    let src = "import os\n«root = os.getcwd()\npath = root + '/x'»\nprint(path)\n";
    assert_eq!(em(PY, src, "paths").unwrap(), "import os\ndef paths():\n    root = os.getcwd()\n    path = root + '/x'\n    return path\n\n\npath = paths()\nprint(path)\n");
    // Une expression sur plusieurs lignes garde ses parenthèses.
    assert_eq!(ev(PY, "def f(a, b):\n    if (a is None\n            or «b > 1\n            and b < 0»):\n        pass\n", "bad", false).unwrap(), "def f(a, b):\n    bad = (b > 1\n            and b < 0)\n    if (a is None\n            or bad):\n        pass\n");
    let src = "class K:\n    def m(self, a):\n        «print(self.z, a)»\n";
    assert_eq!(em(PY, src, "show").unwrap(), "class K:\n    def m(self, a):\n        self.show(a)\n\n    def show(self, a):\n        print(self.z, a)\n");
}

#[test]
fn extract_method_ending_with_return() {
    // Le return final : `return $this->…;`, avec le type de retour d'origine.
    let src = "<?php\nclass Clients {\n    public function search($q): array\n    {\n        $x = 1;\n«        $fallback = $q ?: 'tous';\n        return search::where($fallback, $x);\n»    }\n}\n";
    assert_eq!(
        em(P, src, "where").unwrap(),
        "<?php\nclass Clients {\n    public function search($q): array\n    {\n        $x = 1;\n        return $this->where($q, $x);\n    }\n\n    private function where($q, $x): array\n    {\n        $fallback = $q ?: 'tous';\n        return search::where($fallback, $x);\n    }\n}\n"
    );
    // Méthode statique : self:: ; un if/else dont chaque branche rend.
    let src = "<?php\nclass K {\n    static function f($a): int {\n        «if ($a > 1) {\n            return $a;\n        } else {\n            return 0;\n        }»\n    }\n}\n";
    assert_eq!(
        em(P, src, "g").unwrap(),
        "<?php\nclass K {\n    static function f($a): int {\n        return self::g($a);\n    }\n\n    private static function g($a): int {\n        if ($a > 1) {\n            return $a;\n        } else {\n            return 0;\n        }\n    }\n}\n"
    );
    // return vide : l'appel, puis return.
    assert_eq!(em(P, "<?php\nfunction f($a): void {\n    «echo $a;\n    return;»\n}\n", "g").unwrap(), "<?php\nfunction f($a): void {\n    g($a);\n    return;\n}\n\nfunction g($a): void {\n    echo $a;\n    return;\n}\n");
    // Refus : return au milieu (if sans else), break, continue.
    assert!(em(P, "<?php\nfunction f($a) {\n    «if ($a) return 1;\n    $x = 2;»\n    return $x;\n}\n", "g").is_err());
    assert!(em(P, "<?php\nfunction f($l) {\n    foreach ($l as $a) {\n        «echo $a;\n        break;»\n    }\n}\n", "g").is_err());
    assert!(em(J, "function f(l) {\n  for (const a of l) {\n    «console.log(a);\n    continue;»\n  }\n}\n", "g").is_err());
    // JavaScript : this.… ; TypeScript : le type de retour.
    let src = "class K {\n  m(a) {\n    const b = a * 2;\n    «const c = b + 1;\n    return c;»\n  }\n}\n";
    assert_eq!(em(J, src, "g").unwrap(), "class K {\n  m(a) {\n    const b = a * 2;\n    return this.g(b);\n  }\n\n  g(b) {\n    const c = b + 1;\n    return c;\n  }\n}\n");
    let src = "function f(a: number): number {\n  «const b = a + 1;\n  return b;»\n}\n";
    assert_eq!(em(Language::TypeScript, src, "g").unwrap(), "function f(a: number): number {\n  return g(a);\n}\n\nfunction g(a): number {\n  const b = a + 1;\n  return b;\n}\n");
    // Python : return g(…), avec -> type.
    let src = "def f(a) -> int:\n    b = a + 1\n    «c = b * 2\n    return c»\n";
    assert_eq!(em(PY, src, "g").unwrap(), "def f(a) -> int:\n    b = a + 1\n    return g(b)\n\n\ndef g(b) -> int:\n    c = b * 2\n    return c\n");
    let src = "class K:\n    def m(self, a):\n        «if a:\n            return 1\n        else:\n            return a»\n";
    assert_eq!(em(PY, src, "g").unwrap(), "class K:\n    def m(self, a):\n        return self.g(a)\n\n    def g(self, a):\n        if a:\n            return 1\n        else:\n            return a\n");
}

/// La sélection ajustée avant d'extraire une méthode, en texte (`None` : refus).
fn adj(lang: Language, src: &str) -> Option<String> {
    let (src, sel) = marked(src);
    let tree = parse(lang, &src);
    adjust_method_selection(lang, tree.root_node(), src.as_bytes(), sel).map(|r| src[r].to_string())
}

#[test]
fn extract_method_widens_the_selection() {
    // Du milieu d'une instruction au milieu de la suivante : les deux, entières.
    assert_eq!(adj(P, "<?php\nfunction f($a) {\n    $x = «$a + 1;\n    $y = $x» * 2;\n    return $y;\n}\n").as_deref(), Some("$x = $a + 1;\n    $y = $x * 2;"));
    assert_eq!(adj(J, "function f(a) {\n  const x = «a + 1;\n  const y = x» * 2;\n  return y;\n}\n").as_deref(), Some("const x = a + 1;\n  const y = x * 2;"));
    assert_eq!(adj(PY, "def f(a):\n    x = «a + 1\n    y = x» * 2\n    return y\n").as_deref(), Some("x = a + 1\n    y = x * 2"));
    // Du premier caractère d'une ligne au milieu de la suivante, commentaire au bord ignoré.
    assert_eq!(adj(P, "<?php\nfunction f($a) {\n    «// début\n    $x = $a + 1;\n    $y = $x» * 2;\n    return $y;\n}\n").as_deref(), Some("$x = $a + 1;\n    $y = $x * 2;"));
    // Dans une expression : la plus petite expression qui contient la sélection.
    assert_eq!(adj(P, "<?php\nfunction f($a, $b) {\n    return strlen($a) + tr«im($b»);\n}\n").as_deref(), Some("trim($b)"));
    assert_eq!(adj(J, "function f(a, b) {\n  return a * (b«.length + 1») ;\n}\n").as_deref(), Some("b.length + 1"));
    assert_eq!(adj(PY, "def f(a, b):\n    return len(a) + b.st«ri»p()\n").as_deref(), Some("b.strip()"));
    // Une sélection qui traverse la fin d'un bloc : refus.
    assert_eq!(adj(P, "<?php\nfunction f($a) {\n    if ($a) {\n        $x = «1;\n    }\n    $y» = 2;\n}\n"), None);
    assert_eq!(adj(J, "function f(a) {\n  if (a) {\n    x = «1;\n  }\n  y» = 2;\n}\n"), None);
    assert_eq!(adj(PY, "def f(a):\n    if a:\n        x = «1\n    y» = 2\n"), None);
    // Déjà bonne : inchangée ; et l'extraction marche sur la sélection élargie.
    assert_eq!(adj(P, "<?php\nfunction f($a) {\n    «$x = 1;\n    echo $x;»\n}\n").as_deref(), Some("$x = 1;\n    echo $x;"));
    let (s, sel) = marked("<?php\nfunction f($a) {\n    $x = «1;\n    $y» = 2;\n}\n");
    let tree = parse(P, &s);
    let r = adjust_method_selection(P, tree.root_node(), s.as_bytes(), sel.clone()).unwrap();
    assert!(extract_method(P, tree.root_node(), s.as_bytes(), r, "g").is_ok());
    assert!(available(P, tree.root_node(), s.as_bytes(), sel).contains(&"Extraire une méthode…"));
}

// ------------------------------------------------------------------ changer la signature

#[test]
fn change_signature_php() {
    let src = "<?php
class Mailer {
    public function send($to, $subject, $body = '') {
        return mail($to, $subject, $body);
    }
}
$m->send('a@b.c', 'Bonjour');
$m->send('a@b.c', 'Bonjour', 'Texte');
Mailer::send($x, $y, $z);
send($x, $y);
";
    let tree = parse(P, src);
    let pos = src.find("send(").unwrap() + 1;
    let sig = signature_at(P, tree.root_node(), src.as_bytes(), pos).unwrap();
    assert_eq!(sig.name, "send");
    assert!(sig.is_method);
    assert_eq!(sig.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["$to", "$subject", "$body"]);
    assert_eq!(sig.params[2].default.as_deref(), Some("''"));
    // Échange des deux premiers, $body renommé $text, ajout de $html (false aux appels).
    let params = vec![
        NewParam { origin: Some(1), text: "$subject".into(), value: String::new() },
        NewParam { origin: Some(0), text: "$to".into(), value: String::new() },
        NewParam { origin: Some(2), text: "$text = ''".into(), value: String::new() },
        NewParam { origin: None, text: "$html = false".into(), value: "true".into() },
    ];
    let mut edits = change_signature_declaration(P, tree.root_node(), src.as_bytes(), &sig, "deliver", &params);
    let (calls, n, skipped) = change_signature_calls(P, tree.root_node(), src.as_bytes(), &sig, "deliver", &params);
    assert_eq!((n, skipped), (3, 0));
    edits.extend(calls);
    let out = apply(src, &edits);
    assert_parses(P, &out);
    assert_eq!(
        out,
        "<?php
class Mailer {
    public function deliver($subject, $to, $text = '', $html = false) {
        return mail($to, $subject, $text);
    }
}
$m->deliver('Bonjour', 'a@b.c', '', true);
$m->deliver('Bonjour', 'a@b.c', 'Texte', true);
Mailer::deliver($y, $x, $z, true);
send($x, $y);
"
    );
    // Retrait d'un paramètre ; arguments nommés.
    let src = "<?php\nfunction fmt($v, $dec = 2, $sep = ',') { return $v; }\nfmt(1, 3);\nfmt(1, sep: ';');\nfmt(...$args);\n";
    let tree = parse(P, src);
    let sig = signature_at(P, tree.root_node(), src.as_bytes(), 20).unwrap();
    let params = vec![NewParam { origin: Some(0), text: "$v".into(), value: String::new() }, NewParam { origin: Some(2), text: "$sep = ','".into(), value: String::new() }];
    let (calls, _, skipped) = change_signature_calls(P, tree.root_node(), src.as_bytes(), &sig, "fmt", &params);
    assert_eq!(skipped, 1);
    let out = apply(src, &calls);
    assert!(out.contains("fmt(1);\nfmt(1, sep: ';');"), "{out}");
}

#[test]
fn change_signature_constructor_and_python() {
    let src = "<?php\nclass P { function __construct($a, $b) {} }\n$p = new P(1, 2);\nclass Q extends P { function __construct() { parent::__construct(3, 4); } }\n";
    let tree = parse(P, src);
    let sig = signature_at(P, tree.root_node(), src.as_bytes(), src.find("__construct").unwrap()).unwrap();
    assert!(sig.constructor);
    let params = vec![NewParam { origin: Some(1), text: "$b".into(), value: String::new() }];
    let (calls, _, _) = change_signature_calls(P, tree.root_node(), src.as_bytes(), &sig, "__construct", &params);
    let out = apply(src, &calls);
    assert!(out.contains("new P(2)") && out.contains("parent::__construct(4)"), "{out}");

    let src = "class K:\n    def m(self, a, b=1):\n        return a + b\n\nk.m(1, b=2)\nk.m(3)\n";
    let tree = parse(PY, src);
    let sig = signature_at(PY, tree.root_node(), src.as_bytes(), src.find("def m").unwrap() + 4).unwrap();
    assert_eq!(sig.receiver.as_deref(), Some("self"));
    let params = vec![NewParam { origin: Some(0), text: "a".into(), value: String::new() }, NewParam { origin: Some(1), text: "c=1".into(), value: String::new() }];
    let mut edits = change_signature_declaration(PY, tree.root_node(), src.as_bytes(), &sig, "m", &params);
    edits.extend(change_signature_calls(PY, tree.root_node(), src.as_bytes(), &sig, "m", &params).0);
    let out = apply(src, &edits);
    assert_parses(PY, &out);
    assert_eq!(out, "class K:\n    def m(self, a, c=1):\n        return a + c\n\nk.m(1, c=2)\nk.m(3)\n");
}

// ------------------------------------------------------------------ déplacer une classe

#[test]
fn move_class() {
    let src = "<?php\nnamespace App;\n\nuse Foo\\Bar;\n\nclass A {}\n\n/**\n * Doc.\n */\nclass B extends A {\n    function f() {}\n}\n\nfunction g() {}\n";
    let tree = parse(P, src);
    let m = class_to_move(P, tree.root_node(), src.as_bytes(), src.find("class B").unwrap() + 7).unwrap();
    assert_eq!(m.name, "B");
    assert!(!m.alone);
    let rest = apply(src, &[(m.range.clone(), String::new())]);
    assert_parses(P, &rest);
    assert_eq!(rest, "<?php\nnamespace App;\n\nuse Foo\\Bar;\n\nclass A {}\n\nfunction g() {}\n");
    let file = new_class_file(&m);
    assert_parses(P, &file);
    assert_eq!(file, "<?php\n\nnamespace App;\n\nuse Foo\\Bar;\n\n/**\n * Doc.\n */\nclass B extends A {\n    function f() {}\n}\n");
    assert_eq!(append_class("<?php\nclass C {}\n", &m), "<?php\nclass C {}\n\n/**\n * Doc.\n */\nclass B extends A {\n    function f() {}\n}\n");
}

#[test]
fn alt_enter_lists_refactorings() {
    let (s, sel) = marked("<?php\nfunction f($a) {\n    $x = 1;\n    echo $|x + strlen('abc');\n}\n");
    let tree = parse(P, &s);
    let list = available(P, tree.root_node(), s.as_bytes(), sel);
    assert!(list.contains(&"Extraire une variable…") && list.contains(&"Intégrer la variable"), "{list:?}");
    let (s, sel) = marked("<?php\nfunction f($a) {\n    «$x = 1;\n    echo $x;»\n}\n");
    let tree = parse(P, &s);
    assert!(available(P, tree.root_node(), s.as_bytes(), sel).contains(&"Extraire une méthode…"));
}

/// Robustesse sur de vrais fichiers : `TENET_REFACTOR_FUZZ=a.php:b.php cargo test -- --ignored fuzz`.
/// Chaque refactorisation, à chaque ligne : jamais de panique, et un résultat qui se lit.
#[test]
#[ignore]
fn fuzz_real_files() {
    let Ok(list) = std::env::var("TENET_REFACTOR_FUZZ") else { return };
    let (mut ok, mut bad) = (0, Vec::new());
    for path in list.split(':') {
        let Ok(src) = std::fs::read_to_string(path) else { continue };
        let lang = Language::from_path(std::path::Path::new(path));
        let tree = parse(lang, &src);
        if tree.root_node().has_error() {
            continue;
        }
        let root = tree.root_node();
        let b = src.as_bytes();
        let mut check = |what: &str, at: usize, r: Res<Intention>| {
            if let Ok(it) = r {
                let out = apply(&src, &it.edits);
                if parse(lang, &out).root_node().has_error() {
                    let e: String = format!("{:?}", it.edits).chars().take(300).collect();
                    bad.push(format!("{path}:{what}@{at} {e}"));
                } else {
                    ok += 1;
                }
            }
        };
        let mut starts: Vec<usize> = src.match_indices('\n').map(|(i, _)| i + 1).collect();
        starts.retain(|&i| i < src.len());
        for (k, &ls) in starts.iter().enumerate() {
            let line = &src[ls..starts.get(k + 1).copied().unwrap_or(src.len())];
            let indent = line.len() - line.trim_start().len();
            for p in [ls + indent, ls + indent + line.trim().len() / 2] {
                if !src.is_char_boundary(p) {
                    continue;
                }
                for c in expression_candidates(lang, root, b, p..p) {
                    check("var", p, extract_variable(lang, root, b, c.range.clone(), if lang == P { "$zz" } else { "zz" }, true));
                    check("var1", p, extract_variable(lang, root, b, c.range.clone(), if lang == P { "$zz" } else { "zz" }, false));
                }
                if let Some(l) = literal_at(lang, root, b, p..p) {
                    check("const", p, extract_constant(lang, root, b, l, "ZZ", true));
                }
                check("inline", p, inline_variable(lang, root, b, p));
                let _ = available(lang, root, b, p..p);
            }
            // Deux lignes entières : une méthode.
            if let Some(&end) = starts.get(k + 2) {
                check("method", ls, extract_method(lang, root, b, ls..end, "zz"));
            }
        }
    }
    eprintln!("{ok} refactorisations valides");
    assert!(bad.is_empty(), "{} résultats cassés : {:#?}", bad.len(), &bad[..bad.len().min(30)]);
}

#[test]
fn reserved_word_array_key_in_string_parses() {
    for src in ["<?php $class = isset($data['class']) ? \" class=\\\"$data[class]\\\"\" : '';", "<?php $x = \"a $d[function] b $d[NEW]\";"] {
        let tree = parse(Language::Php, src);
        assert!(!tree.root_node().has_error(), "{src}\n{}", tree.root_node().to_sexp());
    }
}

#[test]
fn deep_expressions_do_not_overflow_the_stack() {
    const N: usize = 20_000;
    // `$a[0][0]…` et `((((…))))` : le nom vient de l'expression au fond (suffixé : elle
    // existe déjà).
    for (src, want) in [(format!("<?php\nfoo(«$items{}»);", "[0]".repeat(N)), "$items2"), (format!("<?php\nfoo(«{}$user{}»);", "(".repeat(N), ")".repeat(N)), "$user2")] {
        let name = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                let (s, sel) = marked(&src);
                let tree = parse(P, &s);
                suggest_variable(P, tree.root_node(), s.as_bytes(), sel)
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(name, want);
    }
}
