//! Essais extrêmes de tenet-core, sans interface : un corpus engendré (voir `extreme/corpus.rs`)
//! passé par toutes les opérations du document (ouverture, lignes, coloration, structure,
//! replis, recherche, signatures, édition, annulation…), un fuzz d'édition (multi-curseurs,
//! annuler/rétablir massifs, collages énormes, replis, colonnes aux limites), des motifs de
//! recherche pathologiques, des fichiers spéciaux (FIFO, /dev/zero, boucles de liens, droits) et
//! des arborescences tordues. Chaque cas tourne sous un délai ; une panique ou un délai dépassé
//! fait échouer le test, une opération lente est signalée. Un plantage natif (grammaire
//! Tree-sitter en C : SIGSEGV, SIGABRT) tue le processus : la dernière ligne « … » de la sortie
//! d'erreur dit quel cas.
//!
//! Seuls les plantages déjà trouvés (`extreme_regressions`, quelques secondes) tournent avec
//! les tests ordinaires. Le reste à la demande, à l'échelle rapide (une vingtaine de minutes en
//! profil `fast`, dont l'essentiel pour `extreme_files` et `extreme_texts_in_every_language`) :
//!   cargo test --profile fast -p tenet-core --test extreme -- --ignored --nocapture --test-threads=1
//! Une suite seule : `… -- --ignored extreme_fuzz_edits`.
//! Lourd (fichiers de centaines de Mo, ligne de 50 Mo, fuzz long, un million de fichiers) : les
//! suites `*_heavy`, avec TENET_EXTREME_HEAVY=1 pour les générateurs partagés.
//! Variables : TENET_EXTREME_ONLY=sous-chaîne (cas à jouer), TENET_EXTREME_TIMEOUT=s (par cas),
//! TENET_EXTREME_SLOW_MS=ms (seuil « lent »), TENET_EXTREME_SEED=n et TENET_EXTREME_ITERS=n
//! (fuzz), TENET_EXTREME_FILES=n (fichiers de l'arborescence), TENET_EXTREME_KEEP=1 (garde le
//! dossier engendré).
//!
//! Penser à borner la mémoire : `ulimit -v 16000000` (16 Go) avant les essais lourds.

#[path = "extreme/corpus.rs"]
mod corpus;
#[path = "extreme/harness.rs"]
mod harness;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use corpus::{FileCase, Rng, Scale};
use harness::{Outcome, Probe, guarded};
use tenet_core::document::Move;
use tenet_core::{Document, Language};

/// Un dossier de travail propre à ce test, supprimé à la fin (sauf TENET_EXTREME_KEEP).
struct Workdir(PathBuf);
impl Workdir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("tenet-extreme-{tag}-{}", std::process::id()));
        let w = Self(p);
        w.clean();
        std::fs::create_dir_all(&w.0).unwrap();
        w
    }
    fn clean(&self) {
        #[cfg(unix)]
        corpus::unlock(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Drop for Workdir {
    fn drop(&mut self) {
        if std::env::var("TENET_EXTREME_KEEP").is_err() {
            self.clean();
        }
    }
}

fn only(name: &str) -> bool {
    std::env::var("TENET_EXTREME_ONLY").map_or(true, |o| o.split(',').any(|o| name.contains(o)))
}

fn finish(title: &str, outcomes: &[Outcome]) {
    finish_with(title, outcomes, true);
}

/// `timeouts` : un délai dépassé fait échouer le test (sinon il n'est que signalé).
fn finish_with(title: &str, outcomes: &[Outcome], timeouts: bool) {
    let (text, mut failures) = harness::report(outcomes, harness::slow_ms());
    if !timeouts {
        failures.retain(|f| !f.contains(" : délai dépassé pendant "));
    }
    println!("\n===== {title} =====\n{text}");
    if let Ok(f) = std::env::var("TENET_EXTREME_OUT") {
        use std::io::Write;
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(f).and_then(|mut f| writeln!(f, "===== {title} =====\n{text}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Des positions intéressantes d'un texte de `len` caractères.
fn spots(len: usize) -> Vec<usize> {
    let mut v = vec![0, 1, len / 3, len / 2, len.saturating_sub(1), len, len + 10];
    v.retain(|&p| p <= len + 10);
    v
}

/// Toutes les opérations du document sur un fichier. Le fil principal de l'application a la pile
/// par défaut du système (8 Mo) ; les fils de fond 2 Mo : on prend 2 Mo, le pire des deux.
fn exercise(p: &Probe, path: &Path) {
    let Ok(mut doc) = p.op("Document::open", || Document::open(path)) else { return };
    let _ = p.op("Document::open_plain", || Document::open_plain(path));
    let len = doc.rope.len_chars();
    let lines = doc.len_lines();
    let last = lines.saturating_sub(1);
    let probe_lines = [0, 1, lines / 2, last, lines + 5];
    p.op("lignes : texte, colonnes, positions", || {
        for &l in &probe_lines {
            let _ = doc.line_text(l);
            let n = doc.line_len(l);
            let _ = doc.visual_col(l, n);
            let _ = doc.visual_col(l, usize::MAX / 2);
            let _ = doc.col_from_visual(l, usize::MAX / 2);
            let _ = doc.col_from_visual(l, n / 2);
            let _ = doc.pos(l, usize::MAX / 2);
            let _ = doc.line_slice(l, 0..200);
            let _ = doc.line_slice(l, n.saturating_sub(100)..n + 100);
            let _ = doc.line_slice(l, usize::MAX - 5..usize::MAX);
        }
        for s in spots(len) {
            let _ = doc.line_col(s);
            let _ = doc.screen_col(s);
            let _ = doc.word_at(s.min(len));
            let _ = doc.word_at_most(s.min(len), 1000);
        }
    });
    p.op("coloration du début", || doc.highlight_lines(0..80.min(lines)));
    p.op("coloration de la fin", || doc.highlight_lines(lines.saturating_sub(80)..lines));
    p.op("coloration hors bornes", || doc.highlight_lines(lines..lines + 50));
    p.op("coloration de colonnes", || {
        for &l in &probe_lines {
            let n = doc.line_len(l);
            let _ = doc.highlight_cols(l, 0..300);
            let _ = doc.highlight_cols(l, n / 2..n / 2 + 300);
            let _ = doc.highlight_cols(l, n..n + 300);
        }
    });
    p.op("structure (outline_sync)", || doc.outline_sync().len());
    p.op("erreurs de syntaxe", || doc.syntax_errors().len());
    p.op("replis : fold_range ×300", || (0..300.min(lines)).filter(|&l| doc.fold_range(l).is_some()).count());
    p.op("replis : tout replier puis déplier", || {
        doc.fold_all();
        let _ = doc.visible_lines();
        let _ = doc.row_to_line(usize::MAX / 2);
        let _ = doc.line_to_row(last);
        doc.unfold_all();
    });
    p.op("séparateurs", || doc.separator_lines().len());
    p.op("signatures", || doc.signatures().len());
    p.op("chaînes SQL", || doc.sql_strings().len());
    p.op("variables locales", || doc.local_marks().unused.len());
    p.op("appels des lignes visibles", || doc.calls_in_lines(0..80.min(lines)).len());
    p.op("membre et classe", || {
        for &l in &probe_lines {
            let _ = doc.member_at(l);
            let _ = doc.class_at(l);
        }
    });
    p.op("paires, cibles de doc", || {
        for s in spots(len) {
            let _ = doc.matching_pair(s);
            let _ = doc.doc_target(s);
        }
    });
    p.op("signature de l'appel", || {
        for s in spots(len) {
            let _ = doc.call_at(s.min(len));
        }
    });
    p.op("intentions (Alt-Entrée)", || {
        for s in spots(len) {
            doc.set_cursor(s.min(len), false);
            let _ = doc.intentions();
        }
    });
    p.op("étendre la sélection ×8", || {
        doc.set_cursor(len / 2, false);
        for _ in 0..8 {
            if !doc.expand_selection() {
                break;
            }
        }
    });
    for (pat, _) in [("needle", ""), ("\\w+", ""), ("^", ""), ("(a|aa)+$", ""), ("[\\s\\S]{1,1000}x", "")] {
        if let Ok(re) = regex::Regex::new(pat) {
            p.op(format!("find_all /{pat}/"), || doc.find_all(&re, 10_000).len());
        }
    }
    p.op("recherche simple", || {
        let _ = doc.find("needle", len / 2, true);
        let _ = doc.find("é", len, false);
        let _ = doc.find("", 0, true);
    });
    p.op("retour à la ligne (80)", || {
        doc.set_wrap(Some(80));
        let _ = doc.visible_vrows();
        let _ = doc.line_to_vrow(last);
        let _ = doc.vrow_to_line(usize::MAX / 2);
        let _ = doc.vrow_of(len);
        let _ = doc.wrap_breaks(0);
        let _ = doc.line_rows(last);
    });
    p.op("retour à la ligne (1)", || doc.set_wrap(Some(1)));
    doc.set_wrap(None);
    p.op("frappes au début, au milieu, à la fin", || {
        for s in [0, len / 2, len] {
            doc.set_cursor(s, false);
            doc.type_text("x");
            doc.type_text("(");
            doc.type_text("\n");
            doc.type_text("\"");
            doc.backspace(false);
            doc.delete(true);
        }
    });
    p.op("structure après frappe", || doc.outline_sync().len());
    p.op("coloration après frappe", || doc.highlight_lines(0..80.min(doc.len_lines())));
    p.op("annuler ×20, rétablir ×20", || {
        for _ in 0..20 {
            doc.undo();
        }
        for _ in 0..20 {
            doc.redo();
        }
    });
    p.op("tout sélectionner, commenter, indenter, annuler", || {
        doc.select_all();
        doc.toggle_comment();
        doc.indent(false);
        doc.indent(true);
        doc.undo();
        doc.undo();
        doc.undo();
    });
    p.op("toutes les occurrences du mot", || {
        doc.set_cursor(len / 2, false);
        doc.select_all_occurrences();
        doc.sels.len()
    });
    p.op("taper sur toutes les occurrences", || {
        doc.type_text("Z");
        doc.undo();
    });
    p.op("réindenter", || {
        doc.set_cursor(0, false);
        doc.reindent(false)
    });
    p.op("aller au membre suivant ×5", || {
        for _ in 0..5 {
            doc.goto_member(true);
        }
    });
    p.op("relecture identique", || doc.reload_from(&doc.rope.to_string()));
    p.op("copie, coupe, colle", || {
        doc.select_all();
        let (t, _) = doc.copy();
        doc.paste(&t);
        doc.undo();
    });
    let text = doc.rope.to_string();
    let lang = doc.language;
    p.op("index du fichier", || tenet_core::index::index_text(lang, &text).symbols.len());
    p.op("références", || tenet_core::index::references(&text).len());
    p.op("TODO", || tenet_core::todo::todos(&text).len());
    p.op("optimiser les imports", || {
        let _ = tenet_core::imports::optimize(lang, &text, true);
    });
    if lang == Language::Php {
        p.op("PHP : espace de noms, noms locaux, use", || {
            let _ = tenet_core::imports::php_file_namespace(&text);
            let _ = tenet_core::imports::php_local_names(&text);
            let _ = tenet_core::imports::php_needs_use(&text, "App\\X");
            let _ = tenet_core::imports::php_add_use(&text, "App\\X", "class");
            for s in spots(text.len()) {
                let _ = tenet_core::imports::php_class_name_at(&text, s.min(text.len()));
            }
        });
    }
    if lang == Language::Python {
        p.op("Python : ajouter un import", || tenet_core::imports::py_add_import(&text, "os", "path"));
    }
    if matches!(lang, Language::JavaScript | Language::TypeScript | Language::Tsx) {
        p.op("JS : ajouter un import", || tenet_core::imports::js_add_import(lang, &text, "./x", "y", false));
    }
    if lang == Language::Http {
        p.op(".http : analyse", || {
            let f = tenet_core::http::parse(&text);
            for r in f.requests.iter().take(1000) {
                let _ = f.vars_at(r.line);
            }
            let vars = f.vars.len();
            let _ = tenet_core::http::substitute(&text[..text.len().min(1 << 20)], &|n| (n.len() < 8).then(|| format!("{{{{{n}}}}}")));
            vars
        });
    }
    p.op("coloration simple (ligne par ligne)", || {
        for l in text.lines().take(200) {
            for lang in [lang, Language::Dockerfile, Language::Conf, Language::Markdown, Language::Http, Language::Ini] {
                let _ = tenet_core::simple::highlight_line(lang, l);
            }
        }
    });
    p.op("indentation détectée", || tenet_core::generate::indent_unit(&text));
}

fn file_suite(scale: Scale, filter: impl Fn(&FileCase) -> bool) {
    let dir = Workdir::new("files");
    let timeout = harness::default_timeout();
    let mut outcomes = Vec::new();
    for case in corpus::file_cases(scale).into_iter().filter(|c| only(&c.name) && filter(c)) {
        let path = case.write_to(&dir.0).unwrap();
        println!("… {}", case.name);
        outcomes.push(guarded(&case.name, timeout, 2 << 20, move |p| exercise(p, &path)));
        // Libère la place : un cas après l'autre.
        let _ = std::fs::remove_file(dir.0.join(&case.rel));
    }
    finish("fichiers extrêmes", &outcomes);
}

/// Les fichiers du corpus, à l'échelle rapide.
#[test]
#[ignore]
fn extreme_files() {
    file_suite(Scale { heavy: false }, |_| true);
}

/// Les fichiers du corpus à l'échelle lourde (centaines de Mo, ligne de 50 Mo).
#[test]
#[ignore]
fn extreme_files_heavy() {
    file_suite(Scale { heavy: true }, |_| true);
}

/// Les mêmes textes, forcés dans chaque grammaire (un .php qui contient du JSON profond, etc.) :
/// `Document::new` analyse toujours, sans le mode simplifié.
#[test]
#[ignore]
fn extreme_texts_in_every_language() {
    let scale = Scale { heavy: false };
    let timeout = harness::default_timeout();
    let mut outcomes = Vec::new();
    let langs = [Language::Php, Language::Python, Language::JavaScript, Language::Tsx, Language::Css, Language::Html, Language::Json, Language::Yaml, Language::Toml, Language::Sql, Language::Markdown, Language::Http, Language::Bash, Language::Rust, Language::Xml, Language::Lua];
    for case in corpus::file_cases(scale).into_iter().filter(|c| only(&c.name) && c.approx <= 512 << 10) {
        let text = corpus::lossy(&case);
        let name = case.name.clone();
        outcomes.push(guarded(&format!("{name} (toutes grammaires)"), timeout, 8 << 20, move |p| {
            for lang in langs {
                // Un plantage natif (grammaire en C) tue le processus : la trace dit où.
                eprintln!("… {name} en {lang:?}");
                let mut doc = p.op(format!("{lang:?} : analyse"), || Document::new(&text, lang));
                p.op(format!("{lang:?} : structure, erreurs, coloration"), || {
                    let _ = doc.outline_sync().len();
                    let _ = doc.syntax_errors();
                    let _ = doc.highlight_lines(0..60);
                    let n = doc.len_lines();
                    let _ = doc.highlight_lines(n.saturating_sub(60)..n);
                    let _ = doc.fold_range(0);
                    let _ = doc.signatures();
                    let _ = doc.sql_strings();
                    let _ = doc.local_marks();
                });
            }
        }));
    }
    // Seize grammaires par cas, et un fil dépassé continue de tourner (on ne peut pas l'arrêter)
    // en ralentissant les suivants : ici seules les paniques et les plantages comptent, les
    // délais sont signalés.
    finish_with("textes extrêmes dans chaque grammaire", &outcomes, false);
}

/// Motifs de recherche pathologiques sur des textes pathologiques.
#[test]
#[ignore]
fn extreme_regex() {
    let texts: Vec<(&str, String)> = vec![
        ("a×1M", "a".repeat(1_000_000)),
        ("a×50k puis b", format!("{}b", "a".repeat(50_000))),
        ("\\n×1M", "\n".repeat(1_000_000)),
        ("é×200k", "é".repeat(200_000)),
        ("mots", "needle haystack ".repeat(100_000)),
    ];
    let mut outcomes = Vec::new();
    for (tname, text) in texts {
        let doc = Document::new(&text, Language::Plain);
        let doc = std::sync::Arc::new(std::sync::Mutex::new(doc));
        for (pat, why) in corpus::regex_cases() {
            let name = format!("/{pat}/ sur {tname} ({why})");
            if !only(&name) {
                continue;
            }
            let doc = doc.clone();
            outcomes.push(guarded(&name, Duration::from_secs(60), 2 << 20, move |p| {
                // Comme la recherche de l'application (search.rs, app.rs) : multi-ligne.
                let Ok(re) = p.op("compilation", || regex::RegexBuilder::new(pat).multi_line(true).build()) else { return };
                let doc = doc.lock().unwrap();
                p.op("find_all (limite 10 000)", || doc.find_all(&re, 10_000).len());
                p.op("find_all (sans limite)", || doc.find_all(&re, usize::MAX).len());
            }));
        }
    }
    finish("motifs pathologiques", &outcomes);
}

/// Fichiers spéciaux : FIFO, /dev/zero, liens en boucle, droits, noms tordus. Rien ne doit
/// bloquer ni lire sans fin : les ouvertures passent par un délai court.
#[cfg(unix)]
#[test]
#[ignore]
fn extreme_special_files() {
    let dir = Workdir::new("special");
    let mut outcomes = Vec::new();
    for (name, path) in corpus::special_files(&dir.0) {
        if !only(&name) {
            continue;
        }
        outcomes.push(guarded(&name, Duration::from_secs(10), 2 << 20, move |p| {
            // Ce que fait l'application avant d'ouvrir : le type et la taille.
            let meta = p.op("metadata", || std::fs::metadata(&path));
            let readable = p.op("tenet_core::document::is_readable_file", || tenet_core::document::is_readable_file(&path));
            if !readable {
                // Le refus est la bonne réponse : l'ouverture elle-même aussi doit refuser vite.
                let r = p.op("Document::open (refus attendu)", || Document::open(&path).map(|d| d.rope.len_bytes()));
                assert!(r.is_err() || meta.as_ref().is_ok_and(|m| m.is_file()), "{} : ouvert alors que ce n'est pas un fichier ordinaire", path.display());
                return;
            }
            if let Ok(mut doc) = p.op("Document::open", || Document::open(&path)) {
                p.op("structure", || doc.outline_sync().len());
            }
        }));
    }
    // Un fichier réécrit, tronqué, supprimé sans cesse pendant qu'on le lit.
    let churned = dir.0.join("special/churn.php");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = corpus::churn(churned.clone(), stop.clone());
    outcomes.push(guarded("fichier qui change ou disparaît pendant la lecture", Duration::from_secs(60), 2 << 20, move |p| {
        let mut doc = Document::new("", Language::Php);
        for i in 0..200 {
            p.op(format!("ouverture et relecture n° {i}"), || {
                if let Ok(mut d) = Document::open(&churned) {
                    let _ = d.outline_sync().len();
                    let _ = d.highlight_lines(0..50);
                }
                if let Ok(bytes) = std::fs::read(&churned) {
                    doc.reload_from(&String::from_utf8_lossy(&bytes));
                    let _ = doc.highlight_lines(0..50);
                }
            });
        }
    }));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = writer.join();
    finish("fichiers spéciaux", &outcomes);
}

/// Arborescences tordues : beaucoup de fichiers, profondeur, .gitignore piégeux, liens qui
/// remontent, dossiers illisibles ; la comparaison de dossiers (dirscan) les parcourt.
#[cfg(unix)]
fn project_suite(scale: Scale) {
    let dir = Workdir::new("project");
    let t = std::time::Instant::now();
    let n = corpus::project_tree(&dir.0, scale);
    let _ = corpus::special_files(&dir.0.join("tree"));
    println!("arborescence : {n} fichiers en {:.1} s", t.elapsed().as_secs_f64());
    let mut outcomes = Vec::new();
    for (name, respect) in [("comparaison de dossiers (gitignore)", true), ("comparaison de dossiers (sans gitignore)", false)] {
        let left = dir.0.join("tree");
        let right = dir.0.join("tree/many");
        outcomes.push(guarded(name, harness::default_timeout(), 8 << 20, move |p| {
            let (tx, rx) = std::sync::mpsc::channel();
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let options = tenet_core::dirscan::ScanOptions { respect_gitignore: respect, ..Default::default() };
            p.op("scan", || tenet_core::dirscan::scan(left, right, options, cancel, tx, || {}));
            let mut entries = 0;
            for ev in rx.try_iter() {
                if let tenet_core::dirscan::ScanEvent::Tree { entries: e, .. } = ev {
                    entries = e.len();
                }
            }
            assert!(entries > 0, "arbre vide");
        }));
    }
    finish("arborescences", &outcomes);
}

#[cfg(unix)]
#[test]
#[ignore]
fn extreme_project() {
    project_suite(Scale { heavy: false });
}

#[cfg(unix)]
#[test]
#[ignore]
fn extreme_project_heavy() {
    project_suite(Scale { heavy: true });
}

// ---------------------------------------------------------------------------------- fuzz

/// Des morceaux de texte tordus à taper ou coller.
const SNIPPETS: &[&str] = &[
    "a", "\n", "\r\n", "\r", "\t", "(", ")", "{", "}", "[", "]", "\"", "'", "`", "é", "e\u{301}", "👩‍👩‍👧‍👦", "\u{202e}", "\u{200b}", "\0", "<?php ", "?>", "/*", "*/", "//", "#", "<<<EOT\n", "\nEOT;\n", "${", "\\", "日本", "    ", "\n\n\n", "x\r\ny\rz\n", "\u{feff}", "𝕏",
];

/// Les textes de départ du fuzz : (langage, texte).
fn fuzz_seeds() -> Vec<(Language, String)> {
    vec![
        (Language::Php, "<?php\nnamespace A;\n\nclass B extends C\n{\n    /** @var int */\n    private $x = [1, 2, 3];\n\n    public function f(int $a): string\n    {\n        $s = \"é {$a} 👩‍👩‍👧\";\n        return <<<EOT\n        x {$s}\n        EOT;\n    }\n}\n".into()),
        (Language::Python, "import os\n\nclass A:\n    def f(self, x):\n        if x:\n\t\treturn 'é'\r\n        return None\r\n".into()),
        (Language::JavaScript, "function f(a) {\r\n  return `x${a}` + 'é';\r}\rconst o = { a: [1, 2, { b: 3 }] };\n".into()),
        (Language::Json, "{\"a\": [1, 2, {\"b\": \"é\\u0000\"}], \"c\": null}\n".into()),
        (Language::Markdown, "# Titre\n\n- a\n  - b\n\n```php\n<?php echo 1;\n```\n\n| a | b |\n|---|---|\n".into()),
        (Language::Plain, String::new()),
        (Language::Html, "<div><p>é</p><script>let x = 1;</script><style>a{}</style></div>".into()),
        (Language::Yaml, "a:\n  b:\n    - c\n    - d: \"é\"\n".into()),
    ]
}

/// Les invariants du document : sélections dans le texte, principale valide, replis triés.
fn check_invariants(doc: &Document, step: usize, op: &str) {
    let len = doc.rope.len_chars();
    for s in &doc.sels {
        assert!(s.anchor <= len && s.head <= len, "pas {step} ({op}) : sélection {s:?} hors du texte ({len} caractères)");
    }
    assert!(!doc.sels.is_empty(), "pas {step} ({op}) : aucune sélection");
    let lines = doc.len_lines();
    for w in doc.folds.windows(2) {
        assert!(w[0].1 < w[1].0, "pas {step} ({op}) : replis non triés ou chevauchants {:?}", doc.folds);
    }
    for &(a, b) in &doc.folds {
        assert!(a <= b && b < lines, "pas {step} ({op}) : repli ({a}, {b}) hors des {lines} lignes");
    }
}

/// Une opération d'édition au hasard ; renvoie son nom.
fn random_op(doc: &mut Document, r: &mut Rng, clip: &mut String) -> String {
    let len = doc.rope.len_chars();
    let lines = doc.len_lines();
    let pos = |r: &mut Rng| if r.chance(10) { len } else { r.below(len + 1) };
    let snippet = |r: &mut Rng| -> String {
        let n = 1 + r.below(4);
        (0..n).map(|_| SNIPPETS[r.below(SNIPPETS.len())]).collect()
    };
    match r.below(44) {
        0..=3 => {
            let p = pos(r);
            let ext = r.chance(30);
            doc.set_cursor(p, ext);
            format!("set_cursor({p}, {ext})")
        }
        4 => {
            let p = pos(r);
            doc.toggle_cursor(p);
            format!("toggle_cursor({p})")
        }
        5 => {
            let d = r.chance(50);
            doc.add_cursor_vertical(d);
            format!("add_cursor_vertical({d})")
        }
        6 => {
            // Colonne aux limites : lignes et colonnes au-delà du texte, à l'envers.
            let pick = |r: &mut Rng| match r.below(4) {
                0 => 0,
                1 => lines + r.below(5),
                2 => usize::MAX / 4,
                _ => r.below(lines.max(1)),
            };
            let (a, b) = ((pick(r), pick(r)), (pick(r), pick(r)));
            doc.select_column(a, b);
            format!("select_column({a:?}, {b:?})")
        }
        7..=9 => {
            let moves = [Move::Left, Move::Right, Move::Up, Move::Down, Move::WordLeft, Move::WordRight, Move::Home, Move::End, Move::DocStart, Move::DocEnd, Move::PageUp(r.below(100)), Move::PageDown(r.below(100))];
            let m = moves[r.below(moves.len())];
            let ext = r.chance(40);
            doc.move_sels(m, ext);
            format!("move_sels({m:?}, {ext})")
        }
        10..=15 => {
            let s = snippet(r);
            doc.type_text(&s);
            format!("type_text({s:?})")
        }
        16 | 17 => {
            let w = r.chance(30);
            doc.backspace(w);
            format!("backspace({w})")
        }
        18 => {
            let w = r.chance(30);
            doc.delete(w);
            format!("delete({w})")
        }
        19 => {
            let s = if r.chance(20) { clip.clone() } else { snippet(r).repeat(1 + r.below(50)) };
            doc.paste(&s);
            format!("paste({} octets)", s.len())
        }
        20 => {
            *clip = doc.cut();
            "cut".into()
        }
        21 => {
            *clip = doc.copy().0;
            "copy".into()
        }
        22 => {
            doc.duplicate();
            "duplicate".into()
        }
        23 => {
            doc.delete_lines();
            "delete_lines".into()
        }
        24 => {
            doc.join_lines();
            "join_lines".into()
        }
        25 => {
            let d = r.chance(50);
            doc.move_lines(d);
            format!("move_lines({d})")
        }
        26 => {
            doc.toggle_comment();
            "toggle_comment".into()
        }
        27 => {
            let o = r.chance(50);
            doc.indent(o);
            format!("indent({o})")
        }
        28 => {
            let ops = tenet_core::strmanip::OPS;
            let op = ops[r.below(ops.len())].0;
            let seed = r.next();
            doc.string_op(op, seed);
            format!("string_op({op:?})")
        }
        29 => {
            doc.select_next_occurrence();
            "select_next_occurrence".into()
        }
        30 => {
            doc.select_all_occurrences();
            "select_all_occurrences".into()
        }
        31 => {
            doc.expand_selection();
            "expand_selection".into()
        }
        32 => {
            let l = r.below(lines + 2);
            match r.below(5) {
                0 => {
                    doc.fold_line(l);
                }
                1 => {
                    doc.unfold_line(l);
                }
                2 => doc.toggle_fold(l),
                3 => doc.fold_all(),
                _ => doc.fold_at_cursor(),
            }
            format!("repli ligne {l}")
        }
        33 => {
            let w = if r.chance(30) { None } else { Some(1 + r.below(120)) };
            doc.set_wrap(w);
            format!("set_wrap({w:?})")
        }
        34 | 35 => {
            let n = if r.chance(10) { 500 } else { 1 + r.below(5) };
            for _ in 0..n {
                doc.undo();
            }
            format!("undo ×{n}")
        }
        36 => {
            let n = if r.chance(10) { 500 } else { 1 + r.below(5) };
            for _ in 0..n {
                doc.redo();
            }
            format!("redo ×{n}")
        }
        37 => {
            let only_sel = r.chance(50);
            doc.reindent(only_sel);
            format!("reindent({only_sel})")
        }
        38 => {
            let its = doc.intentions();
            if its.is_empty() {
                return "intentions (aucune)".into();
            }
            let it = &its[r.below(its.len())];
            let title = it.title;
            doc.apply_intention(it);
            format!("apply_intention({title})")
        }
        39 => {
            let d = r.chance(50);
            doc.goto_member(d);
            format!("goto_member({d})")
        }
        40 => {
            doc.toggle_case();
            "toggle_case".into()
        }
        41 => {
            doc.select_all();
            "select_all".into()
        }
        42 => {
            doc.seal_history();
            "seal_history".into()
        }
        _ => {
            // Le fichier change sur le disque : un morceau ôté, un autre inséré.
            let mut t = doc.rope.to_string();
            let mut cut = r.below(t.len() + 1);
            while !t.is_char_boundary(cut) {
                cut -= 1;
            }
            t.insert_str(cut, &snippet(r));
            doc.reload_from(&t);
            "reload_from".into()
        }
    }
}

/// Le fuzz : `iters` opérations au hasard par texte de départ ; après chaque opération, les
/// invariants ; de temps en temps, les lectures (coloration, structure, replis) ; à la fin,
/// tout annuler doit redonner le texte de départ.
fn fuzz(seed: u64, iters: usize) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for (k, (lang, start)) in fuzz_seeds().into_iter().enumerate() {
        let name = format!("fuzz {lang:?} (graine {seed}, {iters} pas)");
        if !only(&name) {
            continue;
        }
        outcomes.push(guarded(&name, harness::default_timeout(), 8 << 20, move |p| {
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(k as u64 + 1) | 1);
            let mut doc = Document::new(&start, lang);
            let mut clip = String::new();
            let mut log: Vec<String> = Vec::new();
            let mut reloaded = false;
            for step in 0..iters {
                // Les pas précédents dans le nom : une panique dit ce qui l'a amenée.
                let before = log.iter().rev().take(8).cloned().collect::<Vec<_>>().join(" ← ");
                let op = p.op(format!("pas {step} (après : {before})"), || random_op(&mut doc, &mut r, &mut clip));
                reloaded |= op == "reload_from";
                log.push(op.clone());
                if log.len() > 30 {
                    log.remove(0);
                }
                p.op(format!("invariants après le pas {step} : {op} (avant : {before})"), || check_invariants(&doc, step, &op));
                if step % 25 == 0 {
                    let n = doc.len_lines();
                    let first = doc.line_of(doc.primary().head).saturating_sub(20);
                    let _ = doc.highlight_lines(first..(first + 40).min(n));
                    let _ = doc.outline_sync().len();
                    let _ = doc.syntax_errors();
                    let _ = doc.fold_range(first);
                    let _ = doc.visible_vrows();
                    let _ = doc.local_marks();
                    let _ = doc.separator_lines();
                }
                if step % 100 == 0 {
                    // L'arbre incrémental doit dire la même chose qu'une analyse neuve.
                    if let (Some(inc), Some(fresh)) = (doc.tree(), Document::new(&doc.rope.to_string(), lang).tree()) {
                        assert_eq!(inc.root_node().to_sexp(), fresh.root_node().to_sexp(), "pas {step} : l'arbre incrémental diffère d'une analyse neuve (derniers pas : {log:?})");
                    }
                }
            }
            let end = doc.rope.to_string();
            p.op("tout annuler", || while doc.undo() {});
            if !reloaded {
                // Sans relecture du disque (qui scelle et peut dépasser MAX_UNDO), on revient au
                // texte de départ si l'historique n'a pas débordé.
                let back = doc.rope.to_string();
                if iters < 1500 {
                    assert_eq!(back, start, "tout annuler ne redonne pas le texte de départ");
                }
            }
            p.op("tout rétablir", || while doc.redo() {});
            if !reloaded && iters < 1500 {
                assert_eq!(doc.rope.to_string(), end, "tout rétablir ne redonne pas le texte final");
            }
            check_invariants(&doc, iters, "fin");
        }));
    }
    outcomes
}

fn fuzz_seed() -> u64 {
    std::env::var("TENET_EXTREME_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
}

#[test]
#[ignore]
fn extreme_fuzz_edits() {
    let iters = std::env::var("TENET_EXTREME_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    let seed = fuzz_seed();
    let mut outcomes = Vec::new();
    for s in seed..seed + 4 {
        outcomes.extend(fuzz(s, iters));
    }
    // Le rapport ne garde pas les milliers de pas : seulement la panique ou le délai.
    for o in &mut outcomes {
        o.ops.retain(|op| op.1 > harness::slow_ms());
    }
    finish("fuzz d'édition", &outcomes);
}

#[test]
#[ignore]
fn extreme_fuzz_edits_heavy() {
    let seed = fuzz_seed();
    let mut outcomes = Vec::new();
    for s in seed..seed + 200 {
        outcomes.extend(fuzz(s, 1000));
        for o in &mut outcomes {
            o.ops.retain(|op| op.1 > harness::slow_ms());
        }
    }
    finish("fuzz d'édition (lourd)", &outcomes);
}

/// Collages énormes et annulations massives dans un document analysé.
fn paste_suite(mb: usize) {
    let mut outcomes = Vec::new();
    let payloads: Vec<(&str, Language, Box<dyn Fn() -> String + Send>)> = vec![
        ("code PHP", Language::Php, Box::new(move || "    public function f() { return [1, 2, 3]; }\n".repeat((mb << 20) / 48))),
        ("JSON profond", Language::Json, Box::new(move || format!("{}1{}", "[".repeat((mb << 20) / 2), "]".repeat((mb << 20) / 2)))),
        ("une ligne", Language::JavaScript, Box::new(move || "x".repeat(mb << 20))),
        ("parenthèses ouvrantes", Language::Php, Box::new(move || "(".repeat(mb << 20))),
    ];
    for (what, lang, make) in payloads {
        let name = format!("coller {mb} Mo de {what}");
        if !only(&name) {
            continue;
        }
        outcomes.push(guarded(&name, harness::default_timeout(), 8 << 20, move |p| {
            let payload = make();
            let mut doc = Document::new(if lang == Language::Php { "<?php\nclass A {\n}\n" } else { "" }, lang);
            doc.set_cursor(doc.rope.len_chars().min(17), false);
            p.op("coller", || doc.paste(&payload));
            p.op("coloration", || doc.highlight_lines(0..60));
            p.op("structure", || doc.outline_sync().len());
            p.op("une frappe après", || doc.type_text("x"));
            p.op("trois curseurs, frappe", || {
                doc.set_cursor(0, false);
                doc.toggle_cursor(doc.rope.len_chars() / 2);
                doc.toggle_cursor(doc.rope.len_chars());
                doc.type_text("y");
            });
            p.op("annuler tout", || while doc.undo() {});
            p.op("rétablir tout", || while doc.redo() {});
            p.op("tout sélectionner, effacer", || {
                doc.select_all();
                doc.backspace(false);
            });
        }));
    }
    finish("collages énormes", &outcomes);
}

#[test]
#[ignore]
fn extreme_paste() {
    paste_suite(4);
}

#[test]
#[ignore]
fn extreme_paste_heavy() {
    paste_suite(100);
}

/// Annuler/rétablir massifs : 5 000 transactions (au-delà de MAX_UNDO), puis tout défaire.
#[test]
#[ignore]
fn extreme_undo_flood() {
    let mut outcomes = Vec::new();
    outcomes.push(guarded("5 000 transactions, annuler et rétablir", harness::default_timeout(), 8 << 20, |p| {
        let mut doc = Document::new("<?php\n", Language::Php);
        p.op("5 000 transactions scellées", || {
            for i in 0..5000 {
                doc.type_text(if i % 7 == 0 { "\n" } else { "a;" });
                doc.seal_history();
            }
        });
        p.op("annuler ×10 000", || {
            for _ in 0..10_000 {
                doc.undo();
            }
        });
        p.op("rétablir ×10 000", || {
            for _ in 0..10_000 {
                doc.redo();
            }
        });
        p.op("10 000 curseurs, frappe, annuler", || {
            let text = "x\n".repeat(10_000);
            let mut d = Document::new(&text, Language::Plain);
            d.select_column((0, 0), (9_999, 0));
            d.type_text("abc");
            d.backspace(true);
            d.undo();
            d.undo();
        });
    }));
    finish("annulations massives", &outcomes);
}

/// Les fichiers pour `Range` (laisse le compilateur tranquille si une suite est filtrée).
#[allow(dead_code)]
fn _unused(_: Range<usize>) {}

/// Les plantages trouvés par ce corpus (et par la lecture du code), un par un : ils ne
/// reviennent pas. Rapide : lancé avec les tests ordinaires.
#[test]
fn extreme_regressions() {
    use tenet_core::strmanip::Op;
    // YAML : 260 niveaux d'indentation faisaient avorter le processus (scanner de
    // tree-sitter-yaml, SIGABRT) ; 300 `- ` sur une ligne aussi.
    for text in [(0..260).map(|i| format!("{}k{i}:\n", " ".repeat(i))).collect::<String>(), format!("{}x\n", "- ".repeat(300))] {
        let mut d = Document::new(&text, Language::Yaml);
        let _ = d.highlight_lines(0..50);
        d.set_cursor(d.rope.len_chars(), false);
        d.type_text("a\n");
        let _ = d.outline_sync();
    }
    // Un YAML raisonnable reste analysé.
    assert!(Document::new("a:\n  b: 1\n", Language::Yaml).tree().is_some());
    // Bash : `''{` suivi d'un caractère des plans 4 à 16 faisait lire le scanner de
    // tree-sitter-bash hors de sa mémoire (SIGSEGV, une fois sur deux) ; un binaire ouvert
    // comme script en contient.
    for c in ['\u{50000}', '\u{E0001}', '\u{E2DDA}', '\u{F0000}', '\u{10FFFD}', '\u{100000}'] {
        for _ in 0..10 {
            let mut d = Document::new(&format!("''{{{c}"), Language::Bash);
            let _ = d.highlight_lines(0..1);
            d.set_cursor(d.rope.len_chars(), false);
            d.type_text("x");
        }
    }
    // Hiérarchie : 2 000 classes `Same` dans 3 espaces de noms qui s'héritent en cercle ; le
    // dédoublonnage des parents était quadratique à chaque pas (4,6 s par image dans le banc).
    {
        use tenet_core::hierarchy::{Family, Hierarchy, Item};
        let text: String = (0..2000).map(|i| format!("<?php\nnamespace N{};\nclass Same extends \\N{}\\Same {{ function m() {{ return parent::m(); }} }}\n", i % 3, (i + 1) % 3)).collect();
        let t = std::time::Instant::now();
        let tree = tenet_core::refactor::parse(Language::Php, &text).unwrap();
        let decls = tenet_core::hierarchy::type_decls(Language::Php, tree.root_node(), text.as_bytes());
        let path = Path::new("same.php");
        let h = Hierarchy::build([(path, Family::Php, decls.as_slice())]);
        let mut items = Vec::new();
        for i in 0..2000 {
            items.push(Item { is_class: true, name: "Same", line: i * 3 + 2, container: None });
            items.push(Item { is_class: false, name: "m", line: i * 3 + 2, container: Some("Same") });
        }
        let marks = h.marks(Family::Php, Some(path), &items);
        assert!(!marks.is_empty());
        let id = h.find_one(Family::Php, "Same", Some(path)).unwrap();
        let _ = (h.ancestors(id).len(), h.descendants(id).len());
        assert!(t.elapsed() < Duration::from_secs(10), "classes de même nom en cercle : {:?}", t.elapsed());
    }
    // Coloration du début d'une chaîne `a.b().b()…` de 10 000 appels : 2,3 s par image.
    let text = format!("const b = a{};\n", ".b()".repeat(10_000));
    let d = Document::new(&text, Language::TypeScript);
    let t = std::time::Instant::now();
    let _ = d.highlight_cols(0, 0..300);
    assert!(t.elapsed() < Duration::from_secs(1), "coloration d'une chaîne d'appels : {:?}", t.elapsed());
    // Réindenter cette chaîne : `ts_node_parent` sur le point-virgule implicite (vide) récurse
    // à chaque niveau et dépassait la pile (SIGABRT). Fil de 8 Mo, comme le fil principal.
    let text2 = text.replace(';', "");
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let mut d = Document::new(&text2, Language::TypeScript);
            d.select_all();
            let _ = d.reindent(false);
        })
        .unwrap()
        .join()
        .unwrap();
    // Commenter les 20 000 lignes d'un docblock PHP non fermé : chaque modification parcourait
    // les enfants d'un nœud d'erreur aux milliers d'enfants (quadratique, minutes à 50 000).
    let mut d = Document::new(&format!("<?php\n/**\n{}", " * @param int $a\n".repeat(20_000)), Language::Php);
    d.select_all();
    let t = std::time::Instant::now();
    d.toggle_comment();
    d.undo();
    assert!(t.elapsed() < Duration::from_secs(5), "commenter un docblock non fermé : {:?}", t.elapsed());
    // Réindenter 100 000 lignes après autant de « [ » jamais refermés : chaque ligne voulait un
    // retrait de son numéro de ligne (mémoire quadratique, abandon par manque de mémoire).
    let mut d = Document::new(&format!("[\n{}", "[1,\n".repeat(100_000)), Language::Json);
    let t = std::time::Instant::now();
    let _ = d.reindent(false);
    assert!(t.elapsed() < Duration::from_secs(10), "réindenter des crochets ouverts : {:?}", t.elapsed());
    // Alignement (`find_sep`) sur une ligne qui commence par un caractère multi-octets.
    let mut d = Document::new("\u{200b}a = 1\néé = 2\n", Language::Plain);
    d.select_all();
    d.string_op(Op::AlignColumns, 0);
    // Décodage HTML : la coupe à 12 octets tombait dans un « é ».
    let mut d = Document::new("a&éééééé &€€€€", Language::Plain);
    d.select_all();
    d.string_op(Op::UnescapeHtml, 0);
    assert_eq!(d.rope.to_string(), "a&éééééé &€€€€");
    // Signature de l'appel après une espace insécable.
    let src = "let y = obj\u{a0}.method(";
    let mut d = Document::new(src, Language::JavaScript);
    let _ = d.call_at(src.chars().count());
    let src = "<?php\n$y = «$obj»->f(";
    let mut d = Document::new(src, Language::Php);
    let _ = d.call_at(src.chars().count());
    // Alt-Entrée : `[`"éé"`]` (coupe à 5 octets) et chaînes non fermées en cours de frappe.
    for (lang, src) in [
        (Language::Php, "<?php\n$a = [\"éé\"];\n"),
        (Language::Php, "<?php\n$a = 'é"),
        (Language::Php, "<?php\n$a = 'a' . '"),
        (Language::Php, "<?php\n$a = \"x $a[é"),
        (Language::JavaScript, "const t = `${a}"),
        (Language::JavaScript, "const t = `${a}é"),
        (Language::JavaScript, "const s = 'a' + '"),
        (Language::JavaScript, "const s = 'é"),
        (Language::JavaScript, "const f = () => ({a: 1}"),
    ] {
        let mut d = Document::new(src, lang);
        for p in 0..=d.rope.len_chars() {
            d.set_cursor(p, false);
            for it in d.intentions() {
                let mut c = Document::new(src, lang);
                c.set_cursor(p, false);
                c.apply_intention(&it);
            }
        }
    }
    // Joindre les lignes : quadratique (un `contains` par ligne) sur un gros fichier.
    let t = std::time::Instant::now();
    let mut d = Document::new(&"a\n".repeat(200_000), Language::Plain);
    d.select_all();
    d.join_lines();
    assert!(t.elapsed() < Duration::from_secs(20), "joindre 200 000 lignes : {:?}", t.elapsed());
    // Supprimer une ligne (Ctrl-Y) d'un fichier en \r seuls effaçait le début de la suivante ;
    // la dernière ligne d'un fichier en \r\n laissait un \r orphelin.
    for (text, line, want) in [("a\rb\rc", 0, "b\rc"), ("a\rb\rc", 2, "a\rb"), ("a\r\nb", 1, "a"), ("a\r\nb\r\n", 0, "b\r\n"), ("a\nb", 1, "a")] {
        let mut d = Document::new(text, Language::Plain);
        let p = d.line_start(line);
        d.set_cursor(p, false);
        d.delete_lines();
        assert_eq!(d.rope.to_string(), want, "supprimer la ligne {line} de {text:?}");
    }
    // Taper sur 100 000 occurrences : le report des sélections était quadratique.
    let t = std::time::Instant::now();
    let mut d = Document::new(&"x|".repeat(100_000), Language::Markdown);
    d.set_cursor(0, false);
    d.select_all_occurrences();
    assert_eq!(d.sels.len(), 100_000);
    d.type_text("yz");
    assert!(d.rope.to_string().starts_with("yz|yz|"));
    d.undo();
    assert!(t.elapsed() < Duration::from_secs(30), "100 000 curseurs : {:?}", t.elapsed());
    // HTML aux balises jamais fermées : mode simplifié (le scanner devient quadratique) ;
    // un HTML ordinaire plein de <br> et de <img> non.
    use tenet_core::document::markup_too_deep;
    assert!(markup_too_deep(&"<div><span>".repeat(1500), Language::Html));
    assert!(!markup_too_deep(&"<p>a<br>b<img src=x><input/></p>\n".repeat(5000), Language::Html));
    assert!(!markup_too_deep(&"<a<a<a".repeat(1000), Language::Php));
    assert!(markup_too_deep(&"<a x=\"1\">".repeat(3000), Language::Xml));
    // .http : variables qui se citent en éventail (50 fois sur 8 niveaux) : exponentiel.
    let t = std::time::Instant::now();
    let mut file = std::collections::HashMap::new();
    file.insert("v9".to_string(), "x".to_string());
    for i in 0..9 {
        file.insert(format!("v{i}"), format!("{{{{v{}}}}}", i + 1).repeat(50));
    }
    let vars = tenet_core::http::Vars { file, env: Default::default() };
    let _ = vars.apply("GET http://x/{{v0}}");
    let _ = vars.lookup("v0");
    assert!(t.elapsed() < Duration::from_secs(10), "variables .http en éventail : {:?}", t.elapsed());
    let _ = tenet_core::http::dynamic("$random.integer(-9223372036854775808, 9223372036854775807)");
    // Un fichier spécial n'est pas lu : /dev/zero remplirait la mémoire.
    #[cfg(unix)]
    {
        assert!(Document::open(Path::new("/dev/zero")).is_err());
        assert!(!tenet_core::document::is_readable_file(Path::new("/dev/null")));
    }
}
