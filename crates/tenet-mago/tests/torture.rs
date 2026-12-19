//! Essai de torture du Mago résident : des suites de modifications (fichier réécrit, lignes
//! ajoutées en tête, méthode renommée, fichier créé, déplacé, supprimé, texte d'éditeur
//! illisible puis réparé), envoyées comme le fait Tenet (texte d'éditeur, relecture du disque,
//! suppression). Après chaque étape où tout se lit, les constats que le programme a envoyés au
//! fil des réanalyses (le dernier message de chaque fichier) doivent être ceux d'un programme
//! neuf lancé sur les fichiers du moment. En cas d'écart, la suite est réduite et affichée.
//!
//! Version longue : `TENET_MAGO_TORTURE_SEEDS=40 cargo test --profile fast -p tenet-mago --test
//! torture -- --ignored --nocapture` ; `TENET_MAGO_TORTURE_DUP=1` : classes et fonctions
//! déclarées en double d'un fichier à l'autre, plus une constante déclarée par `const` et par
//! `define()` de secours ; `TENET_MAGO_TORTURE_ORACLE=<tenet-mago>` : l'oracle est cet autre
//! programme, qui suit les mêmes messages (comparer deux versions de la réanalyse).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

/// Un programme lancé sur un projet : ses messages lus sur un fil à part.
struct Daemon {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    /// Les constats envoyés (dernier message de chaque fichier), par chemin absolu.
    issues: BTreeMap<PathBuf, Vec<String>>,
    /// Les erreurs d'analyse signalées (`{"error"}`).
    errors: Vec<String>,
}

fn summary(list: &[Value]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().map(|i| format!("{}:{} {} {}", i["line"].as_u64().unwrap_or(0) + 1, i["col"].as_u64().unwrap_or(0), i["code"].as_str().unwrap_or(""), i["message"].as_str().unwrap_or(""))).collect();
    v.sort();
    v
}

impl Daemon {
    fn start(root: &Path) -> Daemon {
        Self::start_bin(Path::new(env!("CARGO_BIN_EXE_tenet-mago")), root)
    }

    fn start_bin(bin: &Path, root: &Path) -> Daemon {
        let mut child = Command::new(bin).arg(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let mut d = Daemon { child, stdin, rx, issues: BTreeMap::new(), errors: Vec::new() };
        let first = d.next();
        assert!(first.get("ready").is_some(), "premier message : {first}");
        // Une relecture d'un fichier absent fait répondre « done » après les constats du départ.
        d.send(json!({ "path": root.join("__aucun__.php") }));
        d
    }

    fn next(&self) -> Value {
        self.rx.recv_timeout(Duration::from_secs(60)).expect("tenet-mago ne répond plus")
    }

    /// Lit les messages arrivés d'eux-mêmes (relecture du disque) jusqu'à ce que `done` soit
    /// vrai, au plus `max`.
    fn until(&mut self, max: Duration, done: impl Fn(&BTreeMap<PathBuf, Vec<String>>) -> bool) -> bool {
        let end = std::time::Instant::now() + max;
        while !done(&self.issues) {
            let Some(left) = end.checked_duration_since(std::time::Instant::now()) else { return false };
            let Ok(m) = self.rx.recv_timeout(left) else { return false };
            self.note(&m);
        }
        true
    }

    fn note(&mut self, m: &Value) {
        if let (Some(p), Some(list)) = (m.get("path").and_then(Value::as_str), m.get("issues").and_then(Value::as_array)) {
            if list.is_empty() {
                self.issues.remove(Path::new(p));
            } else {
                self.issues.insert(PathBuf::from(p), summary(list));
            }
        }
        if let Some(e) = m.get("error").and_then(Value::as_str) {
            self.errors.push(e.to_string());
        }
    }

    /// Envoie un message et lit tout jusqu'à son « done ».
    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
        loop {
            let m = self.next();
            if m.get("done").is_some() {
                return;
            }
            self.note(&m);
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------- projet tiré au hasard

struct Rng {
    state: u64,
    /// Textes tirés jusque-là (leur numéro est porté par leurs noms).
    texts: usize,
    /// Tous les textes déclarent les mêmes noms : classes et fonctions en double d'un fichier à
    /// l'autre.
    dup: bool,
}

impl Rng {
    fn next(&mut self) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

const CLASSES: &[&str] = &["Alpha", "Beta", "Gamma"];
const METHODS: &[&str] = &["run", "go", "load", "size"];
const FUNCS: &[&str] = &["helper", "make", "boot"];
const PATHS: &[&str] = &["a.php", "b.php", "c.php", "sub/d.php", "sub/e.php"];

/// Un fichier PHP : classes, méthodes typées, fonctions, appels d'un fichier à l'autre. Chaque
/// texte tiré a son numéro, porté par ses noms de classes et de fonctions : jamais deux fois la
/// même classe dans le projet (sauf `dup`), les appels visent les textes tirés jusque-là (ceux
/// qui ont disparu depuis donnent des appels cassés). Avec `Rng::dup`, tous portent le même
/// numéro.
fn rand_text(r: &mut Rng) -> String {
    let dup = r.dup;
    r.texts += 1;
    let id = if dup { 0 } else { r.texts };
    let other = |r: &mut Rng| if dup { 0 } else { 1 + r.below(r.texts) };
    let mut out = String::from("<?php\n\n");
    for _ in 0..r.below(3) {
        out.push_str("// remplissage\n");
    }
    let args = |r: &mut Rng| "1, ".repeat(r.below(3)).trim_end_matches(", ").to_string();
    let call = |r: &mut Rng, in_class: bool| match r.below(4) {
        0 => {
            let c = format!("{}{}", r.pick(CLASSES), other(r));
            format!("        (new {c}())->{}({});\n", r.pick(METHODS), args(r))
        }
        1 => {
            let f = format!("{}{}", r.pick(FUNCS), other(r));
            format!("        {f}({});\n", args(r))
        }
        2 if in_class => format!("        $this->{}();\n", r.pick(METHODS)),
        _ => format!("        $x = {}{}::class;\n", r.pick(CLASSES), other(r)),
    };
    // En double (`dup`) : une constante déclarée par `const` dans un fichier et, en secours, par
    // `define()` dans le corps d'une méthode d'un autre (le motif `if (!defined('X'))`).
    if dup && r.below(2) == 0 {
        out.push_str(&format!("const LIMIT0 = {};\n", ["1", "'a'"][r.below(2)]));
    }
    let fallback = |r: &mut Rng| if dup && r.below(3) == 0 { format!("        if (!defined('LIMIT0')) define('LIMIT0', {});\n        $y = LIMIT0;\n", ["2", "'b'", "[]"][r.below(3)]) } else { String::new() };
    let mut classes: Vec<&str> = CLASSES.to_vec();
    for _ in 0..r.below(3) {
        let name = classes.remove(r.below(classes.len()));
        let parent = if r.below(3) == 0 { format!(" extends {}{}", r.pick(CLASSES), other(r)) } else { String::new() };
        out.push_str(&format!("class {name}{id}{parent}\n{{\n"));
        let mut methods: Vec<&str> = METHODS.to_vec();
        for _ in 0..1 + r.below(3) {
            let n = r.below(3);
            let params: Vec<String> = (0..n).map(|i| format!("int $p{i}")).collect();
            let m = methods.remove(r.below(methods.len()));
            out.push_str(&format!("    public function {m}({}): int\n    {{\n", params.join(", ")));
            out.push_str(&fallback(r));
            for _ in 0..r.below(3) {
                out.push_str(&call(r, true));
            }
            out.push_str("        return 1;\n    }\n");
        }
        out.push_str("}\n");
    }
    let mut funcs: Vec<&str> = FUNCS.to_vec();
    for _ in 0..r.below(2) {
        let f = funcs.remove(r.below(funcs.len()));
        out.push_str(&format!("function {f}{id}(int $a): int\n{{\n"));
        out.push_str(&call(r, false));
        out.push_str("    return $a;\n}\n");
    }
    out
}

/// Une étape : le nouveau contenu d'un fichier (None : supprimé), et comment il arrive au
/// programme.
#[derive(Clone, Debug)]
enum Step {
    /// Texte d'éditeur (écrit aussi sur le disque, comme à l'enregistrement).
    Editor(String, String),
    /// Écrit sur le disque, puis relu (`{"path"}`).
    Disk(String, String),
    /// Texte d'éditeur illisible, pas écrit (frappe en cours) ; réparé par l'étape suivante du
    /// même fichier.
    Unreadable(String, String),
    Delete(String),
    /// Déplacé : supprimé ici, recréé là.
    Move(String, String),
}

fn rand_step(r: &mut Rng, files: &BTreeMap<String, String>) -> Step {
    let path = r.pick(PATHS).to_string();
    let Some(old) = files.get(&path) else { return if r.below(2) == 0 { Step::Disk(path, rand_text(r)) } else { Step::Editor(path, rand_text(r)) } };
    match r.below(10) {
        0 => Step::Delete(path),
        1 => {
            let to = r.pick(PATHS).to_string();
            if files.contains_key(&to) { Step::Editor(path, old.replacen("<?php\n", "<?php\n\n\n", 1)) } else { Step::Move(path, to) }
        }
        2 => {
            let cut = old.len() * (2 + r.below(6)) / 10;
            let cut = (0..=cut).rev().find(|&i| old.is_char_boundary(i)).unwrap_or(0);
            Step::Unreadable(path, format!("{}{{ (", &old[..cut]))
        }
        // En double : une modification du seul corps d'une méthode (appel ajouté, valeur de secours
        // d'une constante changée), sans toucher aux déclarations.
        3 if r.dup && r.below(2) == 0 => {
            let new = if r.below(2) == 0 {
                old.replacen("        return 1;\n", &format!("        {}0(1);\n        return 1;\n", r.pick(FUNCS)), 1)
            } else {
                let to = ["2", "'b'", "[]", "3.5"][r.below(4)];
                ["2", "'b'", "[]"].iter().fold(old.clone(), |t, from| t.replacen(&format!("define('LIMIT0', {from})"), &format!("define('LIMIT0', {to})"), 1))
            };
            Step::Editor(path, new)
        }
        3 => Step::Editor(path, old.replacen("<?php\n", "<?php\n\n// ajouté\n", 1)),
        4 => {
            let (a, b) = (r.pick(METHODS), r.pick(METHODS));
            Step::Editor(path, old.replacen(&format!("function {a}("), &format!("function {b}("), 1))
        }
        5 | 6 => Step::Disk(path, rand_text(r)),
        _ => Step::Editor(path, rand_text(r)),
    }
}

// ---------------------------------------------------------------- exécution

static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn fresh(root: &Path) -> BTreeMap<PathBuf, Vec<String>> {
    Daemon::start(root).issues.clone()
}

fn first_diff(got: &BTreeMap<PathBuf, Vec<String>>, want: &BTreeMap<PathBuf, Vec<String>>, root: &Path) -> Option<String> {
    let keys: std::collections::BTreeSet<&PathBuf> = got.keys().chain(want.keys()).collect();
    keys.into_iter().find(|k| got.get(*k) != want.get(*k)).map(|k| format!("{} :\n  suivi  : {:?}\n  oracle : {:?}", k.strip_prefix(root).unwrap_or(k).display(), got.get(k), want.get(k)))
}

/// Joue la suite sur un projet neuf ; `every` : comparer à un programme neuf après chaque
/// étape où tout se lit (sinon à la fin seulement). Rend l'étape fautive et l'écart.
fn run(start: &BTreeMap<String, String>, steps: &[Step], every: bool) -> Option<(usize, String)> {
    let n = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("tenet-mago-torture-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    for (p, t) in start {
        write(p, t);
    }
    let mut files = start.clone();
    let mut d = Daemon::start(&root);
    // L'oracle : un autre tenet-mago qui suit les mêmes messages (TENET_MAGO_TORTURE_ORACLE),
    // sinon un programme neuf lancé à chaque comparaison.
    let mut oracle = std::env::var_os("TENET_MAGO_TORTURE_ORACLE").map(|bin| Daemon::start_bin(Path::new(&bin), &root));
    let send = |d: &mut Daemon, oracle: &mut Option<Daemon>, v: Value| {
        if let Some(o) = oracle {
            o.send(v.clone());
        }
        d.send(v);
    };
    let mut unreadable: HashMap<String, String> = HashMap::new();
    let mut out = None;
    for (i, step) in steps.iter().enumerate() {
        match step {
            Step::Editor(p, t) => {
                write(p, t);
                files.insert(p.clone(), t.clone());
                unreadable.remove(p);
                send(&mut d, &mut oracle, json!({ "path": root.join(p), "text": t }));
            }
            Step::Disk(p, t) => {
                write(p, t);
                files.insert(p.clone(), t.clone());
                // Le disque fait foi de nouveau : le texte d'éditeur illisible est oublié.
                unreadable.remove(p);
                send(&mut d, &mut oracle, json!({ "path": root.join(p) }));
            }
            Step::Unreadable(p, t) => {
                if !files.contains_key(p) {
                    continue;
                }
                unreadable.insert(p.clone(), t.clone());
                send(&mut d, &mut oracle, json!({ "path": root.join(p), "text": t }));
            }
            Step::Delete(p) => {
                if files.remove(p).is_none() {
                    continue;
                }
                unreadable.remove(p);
                let _ = std::fs::remove_file(root.join(p));
                send(&mut d, &mut oracle, json!({ "delete": root.join(p) }));
            }
            Step::Move(from, to) => {
                if files.contains_key(to) {
                    continue;
                }
                let Some(t) = files.remove(from) else { continue };
                unreadable.remove(from);
                let _ = std::fs::remove_file(root.join(from));
                send(&mut d, &mut oracle, json!({ "delete": root.join(from) }));
                write(to, &t);
                files.insert(to.clone(), t);
                send(&mut d, &mut oracle, json!({ "path": root.join(to) }));
            }
        }
        // Face à un oracle qui suit les mêmes messages, la même erreur des deux côtés n'est pas
        // un écart ; une erreur de l'oracle seul arrête la comparaison (son état ne vaut plus).
        if let Some(o) = &mut oracle
            && !o.errors.is_empty()
        {
            if o.errors != d.errors {
                break;
            }
            o.errors.clear();
            d.errors.clear();
        }
        if let Some(e) = d.errors.first() {
            out = Some((i + 1, format!("erreur d'analyse : {e}")));
            break;
        }
        if (oracle.is_some() || unreadable.is_empty()) && (every || i + 1 == steps.len()) {
            let want = match &oracle {
                Some(o) => o.issues.clone(),
                None => fresh(&root),
            };
            if let Some(diff) = first_diff(&d.issues, &want, &root) {
                out = Some((i + 1, diff));
                break;
            }
        }
    }
    drop(d);
    drop(oracle);
    let _ = std::fs::remove_dir_all(&root);
    out
}

fn seed_run(seed: u64, n_steps: usize, every: bool, dup: bool) -> Result<(), String> {
    let mut r = Rng { state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, texts: 0, dup };
    let mut start = BTreeMap::new();
    for p in PATHS.iter().take(2 + r.below(3)) {
        start.insert(p.to_string(), rand_text(&mut r));
    }
    let mut files = start.clone();
    let mut steps = Vec::new();
    for _ in 0..n_steps {
        let s = rand_step(&mut r, &files);
        match &s {
            Step::Editor(p, t) | Step::Disk(p, t) => {
                files.insert(p.clone(), t.clone());
            }
            Step::Delete(p) => {
                files.remove(p);
            }
            Step::Move(a, b) => {
                if let Some(t) = files.remove(a) {
                    files.insert(b.clone(), t);
                }
            }
            Step::Unreadable(..) => {}
        }
        steps.push(s);
    }
    // Tout se relit à la fin.
    for p in files.keys() {
        steps.push(Step::Disk(p.clone(), files[p].clone()));
    }
    let Some((at, mut why)) = run(&start, &steps, every) else { return Ok(()) };
    steps.truncate(at);
    let mut i = 0;
    while i < steps.len() {
        let mut fewer = steps.clone();
        fewer.remove(i);
        match run(&start, &fewer, true) {
            Some((at, d)) => {
                fewer.truncate(at);
                steps = fewer;
                why = d;
            }
            None => i += 1,
        }
    }
    let mut msg = format!("graine {seed} : écart après {} étape(s)\n{why}\n\nProjet de départ :\n", steps.len());
    for (p, t) in &start {
        msg.push_str(&format!("--- {p}\n{t}"));
    }
    msg.push_str("\nÉtapes :\n");
    for (i, s) in steps.iter().enumerate() {
        msg.push_str(&format!("{:>3}. {s:?}\n", i + 1));
    }
    Err(msg)
}

/// Une classe déplacée hors de Tenet (git mv, terminal) : Mago voit le nouveau fichier, dans un
/// dossier connu ou dans un dossier créé, et ses usages ne sont plus des classes inexistantes.
#[test]
fn fichier_deplace_hors_de_tenet() {
    let root = std::env::temp_dir().join(format!("tenet-mago-moved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("a.php"), "<?php\nfunction f(): int { return (new B())->n() + (new C())->n(); }\n").unwrap();
    std::fs::write(root.join("b.php"), "<?php\nclass B { public function n(): int { return 1; } }\n").unwrap();
    std::fs::write(root.join("sub/c.php"), "<?php\nclass C { public function n(): int { return 1; } }\n").unwrap();
    let mut d = Daemon::start(&root);
    let a = root.join("a.php");
    let missing = |i: &BTreeMap<PathBuf, Vec<String>>| i.get(&a).is_some_and(|l| l.iter().any(|x| x.contains("non-existent-class")));
    assert!(!missing(&d.issues), "{:?}", d.issues);
    // Renommé dans un dossier surveillé, et déplacé dans un dossier créé.
    std::fs::rename(root.join("b.php"), root.join("b2.php")).unwrap();
    std::fs::create_dir_all(root.join("new/deep")).unwrap();
    std::fs::rename(root.join("sub/c.php"), root.join("new/deep/c.php")).unwrap();
    // Le relevé du disque passe après deux secondes de calme : sa réanalyse est lue.
    d.until(Duration::from_secs(5), |_| false);
    assert!(!missing(&d.issues), "{:?}", d.issues);
    let got = d.issues.clone();
    drop(d);
    assert_eq!(got, fresh(&root));
    let _ = std::fs::remove_dir_all(&root);
}

/// Un fichier dont un onglet avait envoyé le texte, supprimé puis relu (`{"path"}`), et un
/// dossier supprimé d'un seul message (`{"delete"}`) : leurs fichiers sortent de l'analyse
/// (le texte d'éditeur ne les garde pas en vie), comme pour un programme neuf.
#[test]
fn fichier_et_dossier_supprimes() {
    let root = std::env::temp_dir().join(format!("tenet-mago-deleted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("a.php"), "<?php\nfunction f(): int { return (new B())->n() + (new C())->n(); }\n").unwrap();
    std::fs::write(root.join("b.php"), "<?php\nclass B { public function n(): int { return 1; } }\n").unwrap();
    std::fs::write(root.join("sub/deep/c.php"), "<?php\nclass C { public function n(): int { return 1; } }\n").unwrap();
    let mut d = Daemon::start(&root);
    d.send(json!({ "path": root.join("b.php"), "text": "<?php\nclass B { public function n(): int { return 2; } }\n" }));
    std::fs::remove_file(root.join("b.php")).unwrap();
    d.send(json!({ "path": root.join("b.php") }));
    std::fs::remove_dir_all(root.join("sub")).unwrap();
    d.send(json!({ "delete": root.join("sub") }));
    let a = root.join("a.php");
    let missing = d.issues.get(&a).map_or(0, |l| l.iter().filter(|x| x.contains("non-existent-class")).count());
    assert_eq!(missing, 2, "{:?}", d.issues);
    let got = d.issues.clone();
    drop(d);
    assert_eq!(got, fresh(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn torture_courte() {
    for seed in 1..=2 {
        if let Err(msg) = seed_run(seed, 12, false, false) {
            panic!("{msg}");
        }
    }
}

#[test]
#[ignore]
fn torture_longue() {
    let num = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    // Classes et fonctions déclarées en double d'un fichier à l'autre : TENET_MAGO_TORTURE_DUP=1.
    let dup = std::env::var_os("TENET_MAGO_TORTURE_DUP").is_some();
    if let Ok(seed) = std::env::var("TENET_MAGO_TORTURE_SEED") {
        if let Err(msg) = seed_run(seed.parse().expect("graine"), num("TENET_MAGO_TORTURE_STEPS", 30) as usize, true, dup) {
            panic!("{msg}");
        }
        return;
    }
    let seeds = num("TENET_MAGO_TORTURE_SEEDS", 20);
    let failures: Vec<String> = (1..=seeds).filter_map(|s| seed_run(100 + s, num("TENET_MAGO_TORTURE_STEPS", 30) as usize, true, dup).err()).collect();
    if !failures.is_empty() {
        panic!("{} graine(s) sur {seeds} en écart ; la première :\n{}", failures.len(), failures[0]);
    }
}
