use super::members::*;
use super::*;

const P: Language = Language::Php;

fn tree(src: &str) -> Tree {
    super::parse(P, src).unwrap()
}

fn info(src: &str, class: &str) -> ClassInfo {
    let t = tree(src);
    class_named(P, t.root_node(), src.as_bytes(), class).unwrap()
}

fn pick(c: &ClassInfo, names: &[&str]) -> Vec<usize> {
    names.iter().map(|n| c.members.iter().position(|m| m.names.iter().any(|x| x == n)).unwrap_or_else(|| panic!("pas de membre {n}"))).collect()
}

fn ok_php(src: &str) {
    let t = tree(src);
    assert!(!t.root_node().has_error(), "syntaxe cassée :\n{src}");
}

const FAMILY: &str = "<?php
namespace App\\Model;

use App\\Util\\Clock;

class Animal
{
    protected $name;
}

class Dog extends Animal
{
    private const SOUND = 'wouf';
    private int $legs = 4;

    /** Aboie. */
    public function bark(): string
    {
        return self::SOUND . $this->legs;
    }

    public function walk(Clock $c): void
    {
        $this->bark();
    }
}
";

#[test]
fn reads_members_with_their_dependencies() {
    let c = info(FAMILY, "Dog");
    assert_eq!(c.parent.as_deref(), Some("Animal"));
    assert_eq!(c.namespace, "App\\Model");
    let names: Vec<String> = c.members.iter().map(|m| m.display()).collect();
    assert_eq!(names, ["SOUND", "$legs", "bark()", "walk()"]);
    let bark = &c.members[2];
    assert_eq!(bark.visibility, "public");
    assert!(bark.text.starts_with("    /** Aboie. */"), "{:?}", bark.text);
    assert!(bark.deps.contains(&(MemberKind::Constant, "SOUND".into())));
    assert!(bark.deps.contains(&(MemberKind::Property, "legs".into())));
    assert_eq!(c.members[3].classes, ["Clock"]);
    assert_eq!(bark.signature.as_deref(), Some("public function bark(): string"));
    assert_eq!(c.members[1].label, "private int $legs");
}

#[test]
fn pulls_members_up_in_the_same_file() {
    let c = info(FAMILY, "Dog");
    let a = info(FAMILY, "Animal");
    let picks = pick(&c, &["SOUND", "legs", "bark"]);
    assert!(dependency_warnings(&c, &picks, true, Some(&a)).is_empty());
    let (mut e1, e2) = pull_up(FAMILY.as_bytes(), &c, &picks, FAMILY.as_bytes(), &a).unwrap();
    e1.extend(e2);
    let out = apply(FAMILY, &e1);
    ok_php(&out);
    assert_eq!(
        out,
        "<?php
namespace App\\Model;

use App\\Util\\Clock;

class Animal
{
    protected $name;

    protected const SOUND = 'wouf';

    protected int $legs = 4;

    /** Aboie. */
    public function bark(): string
    {
        return self::SOUND . $this->legs;
    }
}

class Dog extends Animal
{
    public function walk(Clock $c): void
    {
        $this->bark();
    }
}
"
    );
}

#[test]
fn pull_up_warns_about_members_left_behind() {
    let c = info(FAMILY, "Dog");
    let a = info(FAMILY, "Animal");
    let picks = pick(&c, &["walk"]);
    let w: Vec<String> = dependency_warnings(&c, &picks, true, Some(&a)).iter().map(Warning::french).collect();
    assert_eq!(w, ["Le membre « walk() » utilise « bark() », qui reste dans « Dog »"]);
    let picks = pick(&c, &["bark"]);
    let w: Vec<String> = dependency_warnings(&c, &picks, true, Some(&a)).iter().map(Warning::french).collect();
    assert_eq!(w.len(), 2, "{w:?}");
}

#[test]
fn pull_up_skips_members_the_parent_already_has() {
    let src = "<?php\nclass A\n{\n    public function f() { return 1; }\n}\nclass B extends A\n{\n    public function f() { return 2; }\n    public function g() { return parent::f(); }\n}\n";
    let (b, a) = (info(src, "B"), info(src, "A"));
    let w: Vec<String> = dependency_warnings(&b, &pick(&b, &["f", "g"]), true, Some(&a)).iter().map(Warning::french).collect();
    assert!(w.contains(&"Le membre « f() » existe déjà dans « A » : il n'est pas déplacé".to_string()), "{w:?}");
    assert!(w.iter().any(|x| x.contains("parent::")), "{w:?}");
    let (mut e1, e2) = pull_up(src.as_bytes(), &b, &pick(&b, &["f", "g"]), src.as_bytes(), &a).unwrap();
    e1.extend(e2);
    let out = apply(src, &e1);
    ok_php(&out);
    assert!(out.contains("class B extends A\n{\n    public function f() { return 2; }\n}"), "{out}");
    assert!(out.contains("    public function f() { return 1; }\n\n    public function g()"), "{out}");
    assert_eq!(pull_up(src.as_bytes(), &b, &pick(&b, &["f"]), src.as_bytes(), &a).unwrap_err(), "Aucun membre à déplacer");
}

#[test]
fn pull_up_into_an_empty_parent_of_another_file_adds_imports() {
    let child = "<?php\nnamespace App\\Http;\n\nuse App\\Util\\Clock;\nuse App\\Model\\Base;\n\nclass Ctrl extends Base\n{\n    public function now(Clock $c): Request\n    {\n        return new Request($c);\n    }\n}\n";
    let parent = "<?php\nnamespace App\\Model;\n\nabstract class Base {}\n";
    let (c, b) = (info(child, "Ctrl"), info(parent, "Base"));
    let picks = pick(&c, &["now"]);
    let (e1, e2) = pull_up(child.as_bytes(), &c, &picks, parent.as_bytes(), &b).unwrap();
    let classes: Vec<String> = picks.iter().flat_map(|&i| c.members[i].classes.clone()).collect();
    let new_parent = add_php_uses(&apply(parent, &e2), &needed_imports(child, &classes));
    ok_php(&new_parent);
    assert_eq!(
        new_parent,
        "<?php\nnamespace App\\Model;\n\nuse App\\Http\\Request;\nuse App\\Util\\Clock;\n\nabstract class Base {\n    public function now(Clock $c): Request\n    {\n        return new Request($c);\n    }\n}\n"
    );
    let new_child = apply(child, &e1);
    ok_php(&new_child);
    assert!(new_child.contains("class Ctrl extends Base\n{\n}"), "{new_child}");
}

#[test]
fn pulling_an_abstract_method_makes_the_parent_abstract() {
    let src = "<?php\nclass A\n{\n}\nabstract class B extends A\n{\n    abstract protected function f(): int;\n}\n";
    let (b, a) = (info(src, "B"), info(src, "A"));
    let (mut e1, e2) = pull_up(src.as_bytes(), &b, &[0], src.as_bytes(), &a).unwrap();
    e1.extend(e2);
    let out = apply(src, &e1);
    ok_php(&out);
    assert!(out.starts_with("<?php\nabstract class A\n{\n    abstract protected function f(): int;\n}"), "{out}");
}

#[test]
fn pull_up_refuses_an_interface_target() {
    let src = "<?php\ninterface I {}\nclass B extends I\n{\n    public function f() {}\n}\n";
    let (b, i) = (info(src, "B"), info(src, "I"));
    assert_eq!(pull_up(src.as_bytes(), &b, &[0], src.as_bytes(), &i).unwrap_err(), "La classe parente n'est pas une classe");
}

#[test]
fn pushes_members_down_to_each_child() {
    let src = "<?php\nclass Shape\n{\n    protected $sides = 0;\n\n    public function area() { return 0; }\n\n    public function describe() { return $this->sides; }\n}\nclass Square extends Shape\n{\n    public function area() { return 4; }\n}\nclass Line extends Shape\n{\n}\n";
    let s = info(src, "Shape");
    let picks = pick(&s, &["sides", "area"]);
    let w: Vec<String> = dependency_warnings(&s, &picks, false, None).iter().map(Warning::french).collect();
    assert_eq!(w, ["Le membre « $sides » est utilisé par « describe() », qui reste dans « Shape »"]);
    let (sq, li) = (info(src, "Square"), info(src, "Line"));
    let conflicts: Vec<String> = push_conflicts(&s, &picks, &sq).iter().map(Warning::french).collect();
    assert_eq!(conflicts, ["La classe « Square » déclare déjà « area() » : elle garde la sienne"]);
    let mut edits = push_down(src.as_bytes(), &s, &picks).unwrap();
    edits.extend(push_into(src.as_bytes(), &s, &picks, &sq));
    edits.extend(push_into(src.as_bytes(), &s, &picks, &li));
    let out = apply(src, &edits);
    ok_php(&out);
    assert_eq!(
        out,
        "<?php\nclass Shape\n{\n    public function describe() { return $this->sides; }\n}\nclass Square extends Shape\n{\n    public function area() { return 4; }\n\n    protected $sides = 0;\n}\nclass Line extends Shape\n{\n    protected $sides = 0;\n\n    public function area() { return 0; }\n}\n"
    );
    assert_eq!(push_down(src.as_bytes(), &s, &[]).unwrap_err(), "Aucun membre à déplacer");
}

#[test]
fn extracts_an_interface() {
    let c = info(FAMILY, "Dog");
    assert_eq!(interface_candidates(&c), [2, 3]);
    let (file, edits) = extract_interface(FAMILY.as_bytes(), &c, &[2, 3], "Barker", false).unwrap();
    ok_php(&file);
    assert_eq!(file, "<?php\n\nnamespace App\\Model;\n\nuse App\\Util\\Clock;\n\ninterface Barker\n{\n    /** Aboie. */\n    public function bark(): string;\n\n    public function walk(Clock $c): void;\n}\n");
    let out = apply(FAMILY, &edits);
    ok_php(&out);
    assert!(out.contains("class Dog extends Animal implements Barker\n"), "{out}");
}

#[test]
fn extract_interface_appends_to_implements_and_keeps_strict_types() {
    let src = "<?php\ndeclare(strict_types=1);\n\nclass Repo implements \\Countable\n{\n    public function count(): int { return 0; }\n    public static function make(): static { return new static(); }\n    public function __construct() {}\n    private function hidden() {}\n}\n";
    let c = info(src, "Repo");
    assert_eq!(interface_candidates(&c), [0, 1]);
    let (file, edits) = extract_interface(src.as_bytes(), &c, &[0, 1], "RepoInterface", false).unwrap();
    assert_eq!(file, "<?php\n\ndeclare(strict_types=1);\n\ninterface RepoInterface\n{\n    public function count(): int;\n\n    public static function make(): static;\n}\n");
    let out = apply(src, &edits);
    ok_php(&out);
    assert!(out.contains("class Repo implements \\Countable, RepoInterface\n"), "{out}");
}

#[test]
fn extracts_an_abstract_class_between_the_class_and_its_parent() {
    let c = info(FAMILY, "Dog");
    let (file, edits) = extract_interface(FAMILY.as_bytes(), &c, &[2], "AbstractDog", true).unwrap();
    ok_php(&file);
    assert!(file.contains("abstract class AbstractDog extends Animal\n{\n    /** Aboie. */\n    abstract public function bark(): string;\n}\n"), "{file}");
    let out = apply(FAMILY, &edits);
    ok_php(&out);
    assert!(out.contains("class Dog extends AbstractDog\n"), "{out}");
    // Sans parente : `extends` ajouté après le nom.
    let src = "<?php\nclass Plain implements I\n{\n    public function f() {}\n}\n";
    let c = info(src, "Plain");
    let (_, edits) = extract_interface(src.as_bytes(), &c, &[0], "Base", true).unwrap();
    assert_eq!(apply(src, &edits), "<?php\nclass Plain extends Base implements I\n{\n    public function f() {}\n}\n");
}

#[test]
fn extract_interface_refusals() {
    let c = info(FAMILY, "Dog");
    let b = FAMILY.as_bytes();
    assert_eq!(extract_interface(b, &c, &[2], "2bad", false).unwrap_err(), "Nom invalide");
    assert_eq!(extract_interface(b, &c, &[2], "dog", false).unwrap_err(), "Ce nom est déjà pris");
    assert_eq!(extract_interface(b, &c, &[], "Barker", false).unwrap_err(), "Choisissez au moins une méthode");
    let src = "<?php\ninterface I\n{\n    public function f();\n}\n";
    let i = info(src, "I");
    assert_eq!(extract_interface(src.as_bytes(), &i, &[0], "J", false).unwrap_err(), "Placez le curseur dans une classe");
}

#[test]
fn psr4_paths_follow_the_longest_prefix() {
    let json = r#"{"autoload": {"psr-4": {"App\\": "src/", "App\\Domain\\": ["domain/"]}}, "autoload-dev": {"psr-4": {"Tests\\": "tests"}}}"#;
    assert_eq!(psr4_path(json, "App\\Model\\Barker").as_deref(), Some("src/Model/Barker.php"));
    assert_eq!(psr4_path(json, "\\App\\Domain\\User\\Repo").as_deref(), Some("domain/User/Repo.php"));
    assert_eq!(psr4_path(json, "Tests\\Unit\\X").as_deref(), Some("tests/Unit/X.php"));
    assert_eq!(psr4_path(json, "Other\\X"), None);
    assert_eq!(psr4_path("pas du json", "App\\X"), None);
}

#[test]
fn minimal_edit_keeps_common_ends() {
    assert_eq!(minimal_edit("abcXYdef", "abcZdef"), Some((3..5, "Z".to_string())));
    assert_eq!(minimal_edit("same", "same"), None);
    assert_eq!(minimal_edit("aé", "aè"), Some((1..3, "è".to_string())));
}

#[test]
fn alt_enter_offers_member_refactorings_on_names() {
    let t = tree(FAMILY);
    let at = |s: &str| FAMILY.find(s).unwrap() + 1;
    let on_class = available(P, t.root_node(), FAMILY.as_bytes(), at("Dog extends")..at("Dog extends"));
    for title in ["Monter des membres…", "Descendre des membres…", "Extraire une interface…", "Suppression sûre…"] {
        assert!(on_class.contains(&title), "{title} absent : {on_class:?}");
    }
    let on_animal = available(P, t.root_node(), FAMILY.as_bytes(), at("Animal\n{")..at("Animal\n{"));
    assert!(!on_animal.contains(&"Monter des membres…"), "{on_animal:?}");
    let in_body = available(P, t.root_node(), FAMILY.as_bytes(), at("SOUND . ")..at("SOUND . "));
    assert!(!in_body.contains(&"Descendre des membres…"), "{in_body:?}");
}
