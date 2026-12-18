//! Un vrai projet, comme l'utilisateur le voit : l'explorateur ouvert avec quelques dossiers
//! dépliés, six onglets, et ce qu'on fait hors de l'éditeur (survol et molette dans
//! l'explorateur, changement d'onglet, fenêtres ouvertes et fermées, relectures git
//! régulières), plus la frappe et le repos pour comparer. Les étapes lentes du chien de garde
//! (« explorateur », « onglets », « raccourcis+fenêtres », « fond », « git+disque »…) s'y
//! retrouvent : TENET_BENCH_STEPS=1 donne le temps de chacune, action par action.
//!
//! TENET_BENCH_PROJECT=dossier : le projet, copié dans le dossier du banc (le banc écrit dans
//! sa copie, jamais dans l'original). TENET_BENCH_FILES_REEL=chemin,chemin… : les fichiers à
//! ouvrir (relatifs au projet), sinon les six plus gros fichiers PHP de `classes/`.
//! TENET_BENCH_EXPAND=dossier,dossier : les dossiers dépliés (défaut : assets, classes, layout).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers, pos2};

use super::corpus::Corpus;
use super::{Harness, Report, Scenario, play};
use crate::commands::Cmd;

/// Des images à 60 Hz pendant `d` (le rythme d'un écran, au repos).
fn pump(h: &mut Harness, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// La copie du projet dans le dossier du banc.
pub(super) fn copy_project(c: &Corpus) -> Option<PathBuf> {
    let src = PathBuf::from(std::env::var_os("TENET_BENCH_PROJECT")?);
    if !src.is_dir() {
        return None;
    }
    let dst = c.root.parent()?.join("reel");
    if !dst.is_dir() {
        let ok = std::process::Command::new("cp").arg("-a").arg(&src).arg(&dst).status().is_ok_and(|s| s.success());
        if !ok {
            return None;
        }
    }
    Some(dst)
}

fn files_to_open(root: &Path) -> Vec<PathBuf> {
    if let Ok(v) = std::env::var("TENET_BENCH_FILES_REEL") {
        return v.split(',').map(|f| root.join(f)).filter(|p| p.is_file()).collect();
    }
    let mut php: Vec<(u64, PathBuf)> = std::fs::read_dir(root.join("classes"))
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "php")).filter_map(|p| Some((p.metadata().ok()?.len(), p))).collect())
        .unwrap_or_default();
    php.sort_by(|a, b| b.0.cmp(&a.0));
    php.into_iter().take(6).map(|p| p.1).collect()
}

/// TENET_BENCH_DIAGS=n : n diagnostics par fichier ouvert (sans Mago ni PHPStan dans le banc,
/// un vrai fichier en a des centaines) : la barre d'état, les onglets et l'explorateur les
/// comptent à chaque image. TENET_BENCH_PROBLEMS=1 : le panneau des problèmes ouvert.
fn fake_diags(h: &mut Harness) {
    h.app.show_problems = std::env::var_os("TENET_BENCH_PROBLEMS").is_some();
    let n: usize = std::env::var("TENET_BENCH_DIAGS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if n > 0 {
        let paths: Vec<PathBuf> = h.app.tabs.iter().filter_map(|t| match t {
            crate::app::Tab::Editor(e) => e.doc.path.clone(),
            _ => None,
        }).collect();
        for p in paths {
            let list = (0..n)
                .map(|k| crate::editor::Diagnostic {
                    line: k * 3,
                    col: 4,
                    end_line: k * 3,
                    end_col: 12,
                    severity: if k % 5 == 0 { crate::editor::Severity::Error } else { crate::editor::Severity::Warning },
                    message: format!("Problème numéro {k} : une variable peut-être indéfinie, avec un message assez long"),
                    source: "mago",
                    related: Vec::new(),
                })
                .collect();
            h.app.put_diags(p, "mago", list);
        }
        h.settle(Duration::from_secs(5));
    }
    let n = h.app.active_diagnostics().len();
    h.report.notes.push(format!("diagnostics de l'onglet actif : {n}"));
}

fn real_project(h: &mut Harness, root: &Path) {
    let expand = std::env::var("TENET_BENCH_EXPAND").unwrap_or_else(|_| "assets,classes,layout".into());
    for d in expand.split(',') {
        h.app.tree.expanded.insert(root.join(d));
    }
    h.app.show_tree = true;
    h.act("ouvrir les onglets");
    for f in files_to_open(root) {
        h.open(&f);
        h.settle(Duration::from_secs(15));
    }
    h.settle(Duration::from_secs(20));
    fake_diags(h);

    h.act("repos");
    pump(h, Duration::from_secs(2));

    // L'explorateur, à gauche : le pointeur le parcourt, puis la molette.
    h.act("survol explorateur");
    for k in 0..60 {
        h.move_to(pos2(90.0 + (k % 3) as f32 * 20.0, 110.0 + k as f32 * 13.0));
    }
    h.act("molette explorateur");
    h.wheel(-15);
    h.wheel(10);

    // La frappe dans l'éditeur : l'explorateur et la barre d'onglets suivent à chaque image.
    let p = h.editor_point();
    h.move_to(p);
    h.act("frappe");
    h.click(p);
    h.text("$total = $this->compute($client, 42);");
    h.keys(Key::Backspace, Modifiers::NONE, 10);
    h.settle(Duration::from_secs(5));

    h.act("survol onglets");
    for k in 0..40 {
        h.move_to(pos2(320.0 + k as f32 * 25.0, 66.0));
    }
    h.act("changer d'onglet");
    for _ in 0..12 {
        h.cmd(Cmd::NextTab);
    }
    h.settle(Duration::from_secs(5));

    h.act("clic onglet");
    for k in 0..12 {
        h.click(pos2(330.0 + (k % 6) as f32 * 150.0, 66.0));
    }
    h.settle(Duration::from_secs(5));

    h.act("enregistrer");
    for _ in 0..4 {
        h.move_to(p);
        h.text("x");
        h.key(Key::S, Modifiers::COMMAND);
        h.settle(Duration::from_secs(3));
    }

    // Fermer l'onglet actif (Ctrl-W), le rouvrir : six fois, deux tours.
    for _ in 0..2 {
        for _ in 0..6 {
            let Some(f) = h.app.tabs.get(h.app.active).and_then(|t| match t {
                crate::app::Tab::Editor(e) => e.doc.path.clone(),
                _ => None,
            }) else { break };
            h.act("fermer");
            h.key(Key::W, Modifiers::COMMAND);
            h.settle(Duration::from_secs(3));
            h.act("rouvrir");
            h.open(&f);
            h.settle(Duration::from_secs(5));
            h.cmd(Cmd::NextTab);
        }
    }

    // Ouvrir un projet : la liste des projets récents (TENET_BENCH_RECENT=dossier,dossier… :
    // de vrais projets, lus seulement), deux fois (la seconde, leurs icônes sont connues).
    if let Ok(v) = std::env::var("TENET_BENCH_RECENT") {
        h.app.state.recent_projects = v.split(',').map(PathBuf::from).filter(|p| p.is_dir()).collect();
    }
    for k in 0..2 {
        h.act(if k == 0 { "projets (premier)" } else { "projets" });
        h.cmd(Cmd::OpenProject);
        pump(h, Duration::from_millis(400));
        h.text("e");
        h.keys(Key::ArrowDown, Modifiers::NONE, 3);
        h.key(Key::Escape, Modifiers::NONE);
        h.settle(Duration::from_secs(3));
    }

    h.act("fichiers récents");
    for _ in 0..4 {
        h.cmd(Cmd::RecentFiles);
        h.keys(Key::ArrowDown, Modifiers::NONE, 2);
        h.key(Key::Escape, Modifiers::NONE);
    }
    h.act("aller à la ligne");
    for _ in 0..4 {
        h.cmd(Cmd::GotoLine);
        h.key(Key::Escape, Modifiers::NONE);
    }
    h.settle(Duration::from_secs(5));

    // Des images espacées de 1,5 s (une pause dans la frappe, la lecture) : l'allocateur a
    // pu rendre au système la mémoire des images précédentes entre-temps.
    h.act("images espacées");
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(1500));
        h.move_to(pos2(p.x + 3.0, p.y));
        h.move_to(p);
    }

    // Au repos, à 60 Hz : les relectures git (toutes les 5 s), la surveillance du disque.
    h.act("repos 12 s");
    pump(h, Duration::from_secs(12));
}

/// Le même projet, seulement le repos à 60 Hz et la frappe : court, pour comparer.
fn quiet(h: &mut Harness, root: &Path) {
    for d in ["assets", "classes", "layout"] {
        h.app.tree.expanded.insert(root.join(d));
    }
    h.app.show_tree = true;
    h.act("ouvrir les onglets");
    for f in files_to_open(root) {
        h.open(&f);
        h.settle(Duration::from_secs(15));
    }
    h.settle(Duration::from_secs(20));
    fake_diags(h);
    let p = h.editor_point();
    h.move_to(p);
    // Au repos sans images forcées : seulement celles que l'application demande (zéro si rien
    // ne change).
    h.act("calme");
    h.idle(Duration::from_secs(std::env::var("TENET_BENCH_IDLE").ok().and_then(|v| v.parse().ok()).unwrap_or(8)));
    // 100 images au repos, d'affilée (les instructions par image, sans attente).
    h.act("repos mesuré");
    for _ in 0..100 {
        h.frame(Vec::new());
    }
    for _ in 0..3 {
        h.act("repos");
        pump(h, Duration::from_secs(3));
        h.act("frappe");
        h.click(p);
        for c in "$total = $this->compute($client, 42);".chars() {
            h.text(&c.to_string());
            std::thread::sleep(Duration::from_millis(30));
        }
        h.keys(Key::Backspace, Modifiers::NONE, 37);
    }
}

/// Changer de projet et revenir, deux fois : l'image du changement libère l'ancien projet
/// (onglets, diagnostics, index, arbre) et restaure la session du nouveau (ses onglets).
fn switch(h: &mut Harness, root: &Path, other: &Path) {
    for d in ["assets", "classes", "layout"] {
        h.app.tree.expanded.insert(root.join(d));
    }
    h.app.show_tree = true;
    h.act("ouvrir les onglets");
    for f in files_to_open(root) {
        h.open(&f);
        h.settle(Duration::from_secs(15));
    }
    h.settle(Duration::from_secs(20));
    fake_diags(h);
    for _ in 0..2 {
        for (label, to) in [("vers l'autre projet", other), ("retour au projet", root)] {
            h.act(label);
            h.app.pending_project = Some(to.to_path_buf());
            h.frame(Vec::new());
            h.act(&format!("{label} (suite)"));
            h.settle(Duration::from_secs(20));
        }
    }
}

/// Le lancement comme chez l'utilisateur : la session du projet (six onglets, dossiers
/// dépliés) restaurée, le Mago résident lancé s'il est trouvé (tenet-mago dans le PATH), puis
/// les premières ouvertures des fenêtres (projets, arbre des dossiers, messages du pied de page,
/// menu principal) et le repos. TENET_BENCH_STEPS=cpu|faults|instr : par étape ; les fautes de
/// page du fil de l'interface après le lancement d'un enfant se voient en « faults ».
fn startup(root: &Path) -> Report {
    let files = files_to_open(root);
    let session = crate::settings::ProjectSession {
        files: files.iter().map(|p| crate::settings::FileSession { path: p.clone(), cursor: 0, scroll: 0.0, folds: Vec::new(), soft_wrap: None }).collect(),
        active: files.first().cloned(),
        expanded: ["assets", "classes", "layout"].iter().map(|d| root.join(d)).collect(),
        main: Some("php".into()),
        ..Default::default()
    };
    let mut state = crate::settings::State::default();
    state.recent_projects = vec![root.to_path_buf()];
    if let Ok(v) = std::env::var("TENET_BENCH_RECENT") {
        state.recent_projects.extend(v.split(',').map(PathBuf::from).filter(|p| p.is_dir()));
    }
    state.sessions.insert(root.to_path_buf(), session);
    let mut report = Report { name: "reel_demarrage".into(), ..Default::default() };
    // TENET_BENCH_GLYPHS=1 : l'inventaire des glyphes rastérisés (famille, taille en pixels),
    // action par action, relevé par un rastériseur prioritaire qui ne fait que noter.
    type Seen = std::sync::Arc<std::sync::Mutex<(String, std::collections::BTreeMap<(String, String), std::collections::BTreeSet<String>>)>>;
    let seen: Seen = Default::default();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let ctx_seen = seen.clone();
        let mut h = super::Harness::with_state_and(root, None, state, move |ctx| {
            if std::env::var_os("TENET_BENCH_GLYPHS").is_some() {
                let s = ctx_seen.clone();
                ctx.add_glyph_rasterizer(
                    egui::epaint::text::GlyphRasterizer::new("banc::inventaire", move |r| {
                        let mut g = s.lock().unwrap();
                        let key = (super::ACTION.lock().unwrap_or_else(|e| e.into_inner()).clone(), format!("{:?} {:.1}px", r.family, r.font_size_px));
                        g.1.entry(key).or_default().insert(r.cluster.to_string());
                        None
                    })
                    .with_priority(egui::epaint::text::FontPriority::Highest),
                );
            }
        });
        let tabs = h.app.tabs.len();
        h.report.notes.push(format!("onglets restaurés : {tabs}"));
        h.act("premier repos");
        h.idle(Duration::from_secs(4));
        for k in 0..2 {
            h.act(if k == 0 { "projets (premier)" } else { "projets" });
            h.cmd(Cmd::OpenProject);
            pump(&mut h, Duration::from_millis(300));
            h.key(Key::Escape, Modifiers::NONE);
            h.settle(Duration::from_secs(3));
        }
        for k in 0..2 {
            h.act(if k == 0 { "dossiers (premier)" } else { "dossiers" });
            h.cmd(Cmd::OpenProject);
            h.key(Key::O, Modifiers::COMMAND);
            pump(&mut h, Duration::from_millis(500));
            h.app.overlay = crate::app::Overlay::None;
            h.settle(Duration::from_secs(3));
        }
        for k in 0..2 {
            h.act(if k == 0 { "messages (premier)" } else { "messages" });
            h.app.message_open = true;
            pump(&mut h, Duration::from_millis(300));
            h.key(Key::Escape, Modifiers::NONE);
            h.settle(Duration::from_secs(3));
        }
        for k in 0..2 {
            h.act(if k == 0 { "menu (premier)" } else { "menu" });
            h.click(pos2(24.0, 23.0));
            pump(&mut h, Duration::from_millis(300));
            h.key(Key::Escape, Modifiers::NONE);
            h.settle(Duration::from_secs(3));
        }
        for k in 0..2 {
            h.act(if k == 0 { "palette (première)" } else { "palette" });
            h.cmd(Cmd::Palette);
            pump(&mut h, Duration::from_millis(300));
            h.key(Key::Escape, Modifiers::NONE);
            h.settle(Duration::from_secs(3));
        }
        for k in 0..2 {
            // Le menu du clic droit dans l'explorateur, sur la première ligne.
            h.act(if k == 0 { "menu de l'explorateur (premier)" } else { "menu de l'explorateur" });
            let p = pos2(80.0, 110.0);
            h.move_to(p);
            h.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
            h.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
            pump(&mut h, Duration::from_millis(300));
            h.key(Key::Escape, Modifiers::NONE);
            h.settle(Duration::from_secs(3));
        }
        // Un programme lancé par Tenet (Mago résident, llama-server, Claude pour un message de
        // commit, docker logs…), lié à Tenet : le lancement, puis 60 images au repos ; le fil de
        // l'interface paie en fautes de page ce que le lancement a protégé en écriture.
        h.act("lancer un enfant");
        for _ in 0..5 {
            let (cpu, faults) = (crate::prof::thread_cpu_ms(), crate::prof::thread_faults());
            let mut child = crate::platform::tied_command("true").spawn().expect("true");
            let spawn_ms = crate::prof::thread_cpu_ms() - cpu;
            for _ in 0..60 {
                h.frame(Vec::new());
            }
            let _ = child.wait();
            h.report.notes.push(format!("enfant lancé : {spawn_ms:.2} ms de processeur pour le lancement, {:.1} ms et {} fautes de page avec les 60 images suivantes", crate::prof::thread_cpu_ms() - cpu, crate::prof::thread_faults() - faults));
        }
        h.act("repos final");
        h.idle(Duration::from_secs(std::env::var("TENET_BENCH_IDLE").ok().and_then(|v| v.parse().ok()).unwrap_or(8)));
        let mut r = std::mem::take(&mut h.report);
        for ((action, font), clusters) in &seen.lock().unwrap().1 {
            r.notes.push(format!("glyphes [{action}] {font} : {} ({})", clusters.len(), clusters.iter().map(String::as_str).collect::<String>()));
        }
        r
    }));
    match result {
        Ok(r) => {
            report.frames = r.frames;
            report.cpu = r.cpu;
            report.instr = r.instr;
            report.unsettled = r.unsettled;
            report.notes = r.notes;
            report.steps = r.steps;
            report.run_delay = r.run_delay;
        }
        Err(e) => report.panic = Some(e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panique".into())),
    }
    report
}

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![
    Scenario {
        name: "reel_repos",
        run: |c| {
            let Some(root) = copy_project(c) else {
                return Report { name: "reel_repos (TENET_BENCH_PROJECT absent)".into(), ..Default::default() };
            };
            play("reel_repos", &root.clone(), None, move |h| quiet(h, &root))
        },
    },
    Scenario {
        name: "reel_projet",
        run: |c| {
            let Some(root) = copy_project(c) else {
                return Report { name: "reel_projet (TENET_BENCH_PROJECT absent)".into(), ..Default::default() };
            };
            play("reel_projet", &root.clone(), None, move |h| real_project(h, &root))
        },
    },
    Scenario {
        name: "reel_demarrage",
        run: |c| {
            let Some(root) = copy_project(c) else {
                return Report { name: "reel_demarrage (TENET_BENCH_PROJECT absent)".into(), ..Default::default() };
            };
            startup(&root)
        },
    },
    Scenario {
        name: "reel_bascule",
        run: |c| {
            let Some(root) = copy_project(c) else {
                return Report { name: "reel_bascule (TENET_BENCH_PROJECT absent)".into(), ..Default::default() };
            };
            let other = c.root.clone();
            play("reel_bascule", &root.clone(), None, move |h| switch(h, &root, &other))
        },
    },
    ]
}
