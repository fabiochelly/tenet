//! Constats de Mago revus par tenet-mago (voir `review`) : le programme tourne sur un petit
//! projet écrit pour l'occasion.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

/// Les constats (ligne depuis 0, code, message) du premier passage sur ce fichier.
fn issues(name: &str, php: &str) -> Vec<(u64, String, String)> {
    let dir = std::env::temp_dir().join(format!("tenet-mago-review-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.php");
    std::fs::write(&file, php).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tenet-mago")).arg(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = Vec::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let v: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        if v.get("ready").is_some() {
            // Une relecture sans changement fait répondre « done » après les constats.
            writeln!(stdin, "{}", serde_json::json!({ "path": file })).unwrap();
            stdin.flush().unwrap();
        } else if let Some(list) = v.get("issues").and_then(|l| l.as_array()) {
            for i in list {
                let notes: Vec<&str> = i["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect();
                out.push((i["line"].as_u64().unwrap(), i["code"].as_str().unwrap_or("").to_string(), format!("{} {}", i["message"].as_str().unwrap_or(""), notes.join(" "))));
            }
        } else {
            break;
        }
    }
    let _ = child.kill();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn has(list: &[(u64, String, String)], line: u64, code: &str) -> bool {
    list.iter().any(|(l, c, _)| *l == line && c == code)
}

#[test]
fn classe_testee_par_class_exists_n_est_pas_une_faute() {
    let list = issues(
        "exists",
        "<?php\nfunction f(): bool {\n    $a = class_exists(\\Absente1::class);\n    $b = \\interface_exists(Absente2::class, false);\n    $c = \\Absente3::class;\n    $d = \\method_exists(\\Absente4::class, 'm') || property_exists(Absente5::class, 'p');\n    return $a && $b && $c !== '' && $d;\n}\n",
    );
    assert!(!has(&list, 2, "non-existent-class-like"), "{list:?}");
    assert!(!has(&list, 3, "non-existent-class-like"), "{list:?}");
    // method_exists() et property_exists() : false sans la classe, aucune erreur.
    assert!(!has(&list, 5, "non-existent-class-like"), "{list:?}");
    // Hors d'un test d'existence, la classe inconnue reste signalée.
    assert!(has(&list, 4, "non-existent-class-like"), "{list:?}");
}

#[test]
fn methode_choisie_par_une_chaine_variable() {
    let list = issues(
        "selector",
        "<?php\nclass P {\n    function _parsejpg(string $f): array { return [$f]; }\n    function img(string $f, string $t): array {\n        $m = '_parse' . strtolower($t);\n        return $this->$m($f);\n    }\n    function lit(): void { $m = 'nulle'; $this->$m(); }\n}\n",
    );
    assert!(!has(&list, 5, "non-existent-method"), "{list:?}");
    // Un nom littéral connu reste vérifié.
    assert!(has(&list, 7, "non-existent-method"), "{list:?}");
}

#[test]
fn membres_d_un_trait_cherches_dans_les_classes_qui_l_utilisent() {
    let list = issues(
        "trait",
        "<?php\ntrait T { public function n(): int { return $this->a() + $this->p; } }\nclass U { use T; public int $p = 1; public function a(): int { return 1; } }\ntrait V { public function n(): int { return $this->b(); } }\nclass W { use V; }\n",
    );
    assert!(!has(&list, 1, "non-existent-method") && !has(&list, 1, "non-existent-property"), "{list:?}");
    // Aucune classe utilisatrice n'a `b()` : le constat reste.
    assert!(has(&list, 3, "non-existent-method"), "{list:?}");
}

#[test]
fn exception_d_un_catch_inconnu_et_appel_statique_sur_classe_absente() {
    let list = issues(
        "catch",
        "<?php\nfunction f(): string {\n    try { return 'a'; }\n    catch (\\Fournisseur\\Absente $e) { return $e->getDetail(); }\n}\nfunction g(): int { return \\Fournisseur\\Outil::faire(); }\n",
    );
    // La cause (le type du catch) est signalée, pas sa conséquence sur `$e`.
    assert!(has(&list, 3, "non-existent-catch-type"), "{list:?}");
    assert!(!has(&list, 3, "non-existent-method"), "{list:?}");
    // C'est la classe qui manque, pas la méthode.
    assert!(list.iter().any(|(l, c, m)| *l == 5 && c == "non-existent-class" && m.contains("Fournisseur\\Outil")), "{list:?}");
    assert!(!has(&list, 5, "non-existent-method"), "{list:?}");
}

#[test]
fn docblock_contredit_par_la_signature_et_strict_types() {
    let list = issues(
        "docblock",
        "<?php\nclass T {\n    /**\n     * @return string\n     */\n    public static function a(string $h): float {\n        return sqrt(hexdec($h));\n    }\n    public static function b(string $h): string {\n        return sqrt(hexdec($h));\n    }\n}\n",
    );
    // La cause (docblock contre signature) reste ; son return n'est plus signalé, celui d'une
    // signature seule si.
    assert!(has(&list, 5, "docblock-type-mismatch"), "{list:?}");
    assert!(!has(&list, 6, "invalid-return-statement"), "{list:?}");
    assert!(has(&list, 9, "invalid-return-statement"), "{list:?}");
    let strict = issues("strict", "<?php\ndeclare(strict_types=1);\nfunction b(string $h): string {\n    return sqrt(hexdec($h));\n}\n");
    assert!(strict.iter().any(|(l, c, _)| *l == 3 && c == "invalid-return-statement"), "{strict:?}");
}

#[test]
fn assertions_de_phpunit_sans_phpunit_installe() {
    let list = issues(
        "phpunit",
        "<?php\nclass A { public int $a = 1; }\nclass B { public int $b = 2; }\nfunction mk(): A|B { return new A(); }\nclass T extends \\PHPUnit\\Framework\\TestCase {\n    public function test1(): void {\n        $o = mk();\n        self::assertInstanceOf(A::class, $o);\n        echo $o->a;\n        $o = mk();\n        echo $o->a;\n    }\n    private function app(): string {\n        if (getenv('X')) return 'x';\n        $this->markTestSkipped('pas de X');\n    }\n    private function other(): string {\n        if (getenv('X')) return 'x';\n        $this->log('pas de X');\n    }\n}\n",
    );
    // Restreinte à A par l'assertion : `->a` existe.
    assert!(!has(&list, 8, "non-existent-property"), "{list:?}");
    // Réaffectée : de nouveau A|B, B n'a pas `a`.
    assert!(has(&list, 10, "non-existent-property"), "{list:?}");
    // markTestSkipped() ne revient jamais ; un autre appel ne termine pas la fonction.
    assert!(!has(&list, 12, "missing-return-statement"), "{list:?}");
    assert!(has(&list, 16, "missing-return-statement"), "{list:?}");
}

#[test]
fn membre_declare_par_un_sous_type() {
    let list = issues(
        "subtype",
        "<?php\ninterface R { public function status(): int; }\nfinal class Raw implements R { public function status(): int { return 1; } public function body(): string { return ''; } }\nfunction mk(): R { return new Raw(); }\nfunction f(): string { return mk()->body(); }\nfunction g(): string { return mk()->nope(); }\n",
    );
    // Déclarée par `Raw` : le constat reste, avec la note du sous-type (Tenet le rend faible).
    assert!(list.iter().any(|(l, c, m)| *l == 4 && c == "non-existent-method" && m.contains("declared-by-subtype:Raw")), "{list:?}");
    // Déclarée par personne : sans la note.
    assert!(list.iter().any(|(l, c, m)| *l == 5 && c == "non-existent-method" && !m.contains("declared-by-subtype")), "{list:?}");
}
