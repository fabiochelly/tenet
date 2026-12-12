//! Le corpus « extrême » de tenet-core (`tenet-core/tests/extreme/corpus.rs`, partagé) joué dans
//! l'application entière : encodages, fins de ligne, Unicode, imbrications, chaînes non fermées,
//! formats de données pathologiques, fichiers spéciaux (FIFO, /dev/zero, boucles de liens,
//! droits, noms non UTF-8), arborescence tordue, dépôts git corrompus, sous-modules, worktrees.
//! Tout est engendré à côté du corpus commun (dossier `extreme`), à l'échelle rapide (ou lourde
//! avec TENET_EXTREME_HEAVY=1).
//!
//!   TENET_BENCH_ONLY=extreme_fichiers,extreme_speciaux,extreme_projet,extreme_git \
//!     cargo test --release -p tenet-app bench_app -- --ignored --nocapture --test-threads=1

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{Key, Modifiers};

use super::corpus::Corpus;
use super::{Harness, Report, Scenario, play};
use crate::commands::Cmd;

#[path = "../../../../tenet-core/tests/extreme/corpus.rs"]
pub(super) mod xcorpus;

/// Le dossier de ces scénarios, à côté du projet du corpus.
pub(super) fn base(c: &Corpus) -> PathBuf {
    c.root.parent().unwrap_or(&c.root).join("extreme")
}

/// Ouvre un fichier, le parcourt, tape, sélectionne, annule, ferme.
fn walk(h: &mut Harness, path: &Path, name: &str) {
    h.act(&format!("ouvrir {name}"));
    h.open(path);
    h.settle(Duration::from_secs(15));
    let p = h.editor_point();
    h.move_to(p);
    h.act(&format!("molette {name}"));
    h.wheel(-20);
    h.act(&format!("page bas {name}"));
    h.keys(Key::PageDown, Modifiers::NONE, 5);
    h.act(&format!("fin {name}"));
    h.key(Key::End, Modifiers::COMMAND);
    h.key(Key::End, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.act(&format!("frappe {name}"));
    h.text("(é\"");
    h.key(Key::Enter, Modifiers::NONE);
    h.key(Key::Backspace, Modifiers::NONE);
    h.act(&format!("multi-curseurs {name}"));
    h.key(Key::ArrowUp, Modifiers::COMMAND | Modifiers::ALT);
    h.key(Key::ArrowUp, Modifiers::COMMAND | Modifiers::ALT);
    h.text("z");
    h.key(Key::Escape, Modifiers::NONE);
    h.act(&format!("tout sélectionner {name}"));
    h.key(Key::A, Modifiers::COMMAND);
    h.act(&format!("annuler {name}"));
    h.keys(Key::Z, Modifiers::COMMAND, 6);
    h.act(&format!("début {name}"));
    h.key(Key::Home, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
    h.act("fermer");
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::W, Modifiers::COMMAND);
    // Une modification non enregistrée pourrait laisser l'onglet ouvert (dialogue) : on
    // l'oublie, le suivant ne doit pas payer pour lui.
    h.app.tabs.retain(|t| !matches!(t, crate::app::Tab::Editor(_)));
    h.app.active = 0;
    h.settle(Duration::from_secs(2));
}

/// Joue plusieurs `play` et les réunit en un rapport.
fn merge(name: &str, parts: Vec<Report>) -> Report {
    let mut r = Report { name: name.to_string(), ..Default::default() };
    for p in parts {
        r.frames.extend(p.frames.into_iter().map(|(l, t)| (format!("{} : {l}", p.name), t)));
        r.unsettled.extend(p.unsettled.into_iter().map(|u| format!("{} : {u}", p.name)));
        if let Some(e) = p.panic {
            let prev = r.panic.take().map(|x| format!("{x}\n   PANIQUE : ")).unwrap_or_default();
            r.panic = Some(format!("{prev}{} : {e}", p.name));
        }
    }
    r
}

fn scale() -> xcorpus::Scale {
    xcorpus::Scale::from_env()
}

fn files(c: &Corpus) -> Report {
    let root = base(c).join("fichiers");
    let _ = std::fs::create_dir_all(&root);
    let wanted: Vec<String> = std::env::var("TENET_BENCH_FILES").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let cases: Vec<_> = xcorpus::file_cases(scale()).into_iter().filter(|f| wanted.is_empty() || wanted.iter().any(|w| f.name.contains(w.as_str()) || f.rel.contains(w.as_str()))).collect();
    let paths: Vec<(PathBuf, String)> = cases.iter().filter_map(|f| f.write_to(&root).ok().map(|p| (p, f.name.clone()))).collect();
    play("extreme_fichiers", &root, None, |h| {
        for (p, name) in &paths {
            walk(h, p, name);
        }
    })
}

fn specials(c: &Corpus) -> Report {
    let root = base(c).join("speciaux");
    let _ = std::fs::create_dir_all(&root);
    #[cfg(unix)]
    let list = xcorpus::special_files(&root);
    #[cfg(not(unix))]
    let list: Vec<(String, PathBuf)> = Vec::new();
    play("extreme_speciaux", &root, None, |h| {
        // L'explorateur les montre tous (déplié) ; puis chacun est ouvert.
        h.act("explorateur");
        h.app.tree.expanded.insert(root.join("special"));
        h.settle(Duration::from_secs(10));
        for (name, p) in &list {
            h.act(&format!("ouvrir {name}"));
            h.open(p);
            h.settle(Duration::from_secs(10));
            h.act("fermer");
            h.key(Key::W, Modifiers::COMMAND);
            h.settle(Duration::from_secs(2));
        }
        h.act("aller au fichier");
        h.cmd(Cmd::GotoFile);
        h.text("php");
        h.settle(Duration::from_secs(10));
        h.key(Key::Escape, Modifiers::NONE);
        h.act("recherche");
        h.cmd(Cmd::FindInProject);
        h.text("echo");
        h.settle(Duration::from_secs(20));
        h.key(Key::Escape, Modifiers::NONE);
    })
}

fn project(c: &Corpus) -> Report {
    let root = base(c).join("projet");
    let _ = std::fs::create_dir_all(&root);
    xcorpus::project_tree(&root, scale());
    let tree = root.join("tree");
    play("extreme_projet", &tree, None, |h| {
        h.act("aller au fichier");
        h.cmd(Cmd::GotoFile);
        h.text("f1");
        h.settle(Duration::from_secs(20));
        h.keys(Key::ArrowDown, Modifiers::NONE, 20);
        h.key(Key::Escape, Modifiers::NONE);
        h.act("recherche dans le projet");
        h.cmd(Cmd::FindInProject);
        h.text("needle");
        h.settle(Duration::from_secs(30));
        h.keys(Key::PageDown, Modifiers::NONE, 10);
        h.key(Key::Escape, Modifiers::NONE);
        h.act("explorateur : tout au fond");
        let mut d = tree.join("deep");
        while let Some(next) = std::fs::read_dir(&d).ok().and_then(|rd| rd.flatten().find(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path())) {
            h.app.tree.expanded.insert(d.clone());
            d = next;
        }
        h.settle(Duration::from_secs(10));
        h.act("ouvrir le fichier du fond");
        h.open(&d.join("bottom.php"));
        h.settle(Duration::from_secs(10));
        h.act("explorateur : dossier plat");
        h.app.tree.expanded.insert(tree.join("flat"));
        h.settle(Duration::from_secs(10));
        h.wheel(-50);
        h.settle(Duration::from_secs(5));
        h.act("TODO");
        h.cmd(Cmd::ShowTodo);
        h.settle(Duration::from_secs(20));
    })
}

fn git(c: &Corpus) -> Report {
    let root = base(c).join("depots");
    let _ = std::fs::create_dir_all(&root);
    let repos = xcorpus::git_repos(&root, scale());
    let mut parts = Vec::new();
    for (name, dir) in repos {
        parts.push(play(&name, &dir, None, |h| {
            h.act("changements");
            h.cmd(Cmd::ShowChanges);
            h.settle(Duration::from_secs(20));
            h.act("journal git");
            h.cmd(Cmd::GitLog);
            h.settle(Duration::from_secs(20));
            let p = h.editor_point();
            h.move_to(p);
            h.wheel(-30);
            h.keys(Key::PageDown, Modifiers::NONE, 10);
            h.settle(Duration::from_secs(5));
            h.act("ouvrir a.php");
            h.open(&dir.join("a.php"));
            h.settle(Duration::from_secs(10));
            h.act("diff avec HEAD");
            h.cmd(Cmd::DiffHead);
            h.settle(Duration::from_secs(10));
            h.act("annotations");
            h.cmd(Cmd::ToggleBlame);
            h.settle(Duration::from_secs(10));
            h.act("historique du fichier");
            h.cmd(Cmd::FileHistory);
            h.settle(Duration::from_secs(10));
        }));
    }
    merge("extreme_git", parts)
}

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario { name: "extreme_fichiers", run: files },
        Scenario { name: "extreme_speciaux", run: specials },
        Scenario { name: "extreme_projet", run: project },
        Scenario { name: "extreme_git", run: git },
    ]
}
