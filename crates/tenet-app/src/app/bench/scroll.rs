//! Banc du défilement de l'éditeur, sur le gros fichier PHP du corpus, à cadence d'écran
//! imposée (120 images par seconde, comme sous la synchronisation verticale) : crans de molette
//! isolés et en rafale, pavé tactile en petits deltas continus (puis l'élan), Page suivante,
//! glisser du pouce de la barre. Pour chaque geste : le temps des images (médiane, p95, pire) et
//! le retard de l'image sur le geste, mesuré sur la position avec laquelle les lignes ont
//! réellement été dessinées.
//!
//!   TENET_BENCH_ONLY=defilement TENET_BENCH_BUDGET=0 cargo test --profile fast -p tenet-app bench_app -- --ignored --nocapture --test-threads=1
//!
//! TENET_BENCH_HZ : la cadence (120 par défaut). TENET_BENCH_STICKY=0 : sans le défilement
//! collant (pour comparer). Le scénario « defilement-minimap » joue les mêmes gestes avec la
//! minimap, plus une frappe au milieu du fichier (ses morceaux redessinés). Le scénario
//! « defilement-gros » parcourt un fichier PHP de 10 Mo (TENET_BENCH_MB pour une autre taille)
//! de bout en bout, l'arbre syntaxique réduit à une fenêtre autour de la vue (voir
//! `tenet_core::window`) : temps des images, mémoire résidente. Le scénario « editeur-reel »
//! joue les gestes courants (molette, pavé tactile, Page suivante, curseur, sélection, frappe)
//! sur un vrai fichier, dans son projet, à l'échelle d'un écran dense :
//!
//!   TENET_BENCH_ALT_ROOT=projet TENET_BENCH_ALT_FILE=projet/classes/clients.php TENET_BENCH_ONLY=editeur-reel …

use egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, pos2, vec2};

use super::*;

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario { name: "defilement", run },
        Scenario { name: "defilement-minimap", run: run_minimap },
        Scenario { name: "defilement-gros", run: run_big },
        Scenario { name: "editeur-reel", run: run_real },
    ]
}

/// L'éditeur sur un vrai fichier (TENET_BENCH_ALT_FILE, copié dans le projet du banc), à
/// cadence d'écran et à l'échelle d'un écran dense (TENET_BENCH_PPP, 2,14 par défaut) : image
/// sans événement, molette, pavé tactile, Page suivante, curseur, sélection au clavier, frappe
/// au milieu du fichier. Pour chaque geste : le temps des images (médiane, p95, pire).
/// TENET_BENCH_ALT_ROOT : le projet où l'ouvrir (sinon, une copie dans celui du banc).
fn run_real(c: &corpus::Corpus) -> Report {
    let Some(src) = std::env::var("TENET_BENCH_ALT_FILE").ok().map(std::path::PathBuf::from).filter(|p| p.is_file()) else {
        return Report { name: "editeur-reel (TENET_BENCH_ALT_FILE absent)".into(), ..Default::default() };
    };
    // TENET_BENCH_ALT_ROOT=dossier : le fichier est ouvert dans ce projet (une copie d'un vrai
    // projet : index des classes, compteurs d'usages, inspections comme chez l'utilisateur).
    let (root, file) = match std::env::var("TENET_BENCH_ALT_ROOT").ok().map(std::path::PathBuf::from).filter(|r| r.is_dir() && src.starts_with(r)) {
        Some(root) => (root, src.clone()),
        None => {
            let file = c.root.join(format!("reel-{}", src.file_name().unwrap_or_default().to_string_lossy()));
            let _ = std::fs::copy(&src, &file);
            (c.root.clone(), file)
        }
    };
    let ppp: f32 = std::env::var("TENET_BENCH_PPP").ok().and_then(|v| v.parse().ok()).unwrap_or(2.142857);
    play("editeur-reel", &root, None, |h| {
        h.ctx.set_pixels_per_point(ppp);
        h.act("ouvrir");
        h.open(&file);
        h.settle(Duration::from_secs(15));
        // L'index du projet fini (compteurs d'usages, méthodes inutilisées, inspections), comme
        // dans une session qui dure.
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until && (h.app.indexer.is_busy() || h.app.indexer.current().is_none()) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(20));
        }
        h.settle(Duration::from_secs(15));
        let p = h.editor_point();
        h.move_to(p);
        // Une longue session a déjà dessiné les glyphes du fichier (l'atlas des polices est
        // chaud) : on le parcourt une fois avant de mesurer.
        h.act("parcours");
        let pages = h.app.editor().map_or(0, |t| t.doc.len_lines()) / 20 + 1;
        h.keys(Key::PageDown, Modifiers::NONE, pages);
        to_top(h);
        h.move_to(p);
        h.pace(Some(120.0));
        let mut notes = vec![format!("{} · échelle {ppp}", src.display())];
        let mut note = |h: &Harness, label: &str| notes.push(format!("{label} : {}", times(h, label)));
        // TENET_BENCH_GESTES=molette,frappe… : ces gestes seulement ; TENET_BENCH_REPEAT=n : chacun
        // n fois (pour un profileur).
        let gestes: Vec<String> = std::env::var("TENET_BENCH_GESTES").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
        let on = |g: &str| gestes.is_empty() || gestes.iter().any(|x| x == g);
        let reps: usize = std::env::var("TENET_BENCH_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(1);

        if on("sans événement") {
            h.act("sans événement");
            for _ in 0..120 * reps {
                h.frame(Vec::new());
            }
            note(h, "sans événement");
        }

        if on("molette") {
            h.act("molette");
            for k in 0..4 * reps {
                // Vers le bas, puis (répétitions) de nouveau vers le haut.
                let dy = if k / 4 % 2 == 0 { -1.0 } else { 1.0 };
                for _ in 0..30 {
                    h.frame(vec![wheel(dy)]);
                }
                let _ = gesture(h, Vec::new());
            }
            note(h, "molette");
        }

        if on("pavé tactile") {
            h.act("pavé tactile");
            for k in 0..reps {
                let dy = if k % 2 == 0 { -6.0 } else { 6.0 };
                let mut steps = vec![vec![pad(dy, TouchPhase::Start)]];
                steps.extend((0..160).map(|_| vec![pad(dy, TouchPhase::Move)]));
                steps.push(vec![pad(0.0, TouchPhase::End)]);
                let _ = gesture(h, steps);
            }
            note(h, "pavé tactile");
        }

        if on("page suivante") {
            to_top(h);
            h.pace(Some(120.0));
            h.act("page suivante");
            for k in 0..30 * reps {
                let key = if k / 30 % 2 == 0 { Key::PageDown } else { Key::PageUp };
                let ev = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
                let _ = gesture(h, vec![vec![ev(true)], vec![ev(false)]]);
            }
            note(h, "page suivante");
        }

        h.act("clic");
        h.click(h.editor_point());
        h.settle(Duration::from_secs(3));
        h.pace(Some(120.0));
        if on("curseur") {
            h.act("curseur");
            for _ in 0..reps {
                h.keys(Key::ArrowDown, Modifiers::NONE, 40);
                h.keys(Key::ArrowRight, Modifiers::NONE, 20);
                h.keys(Key::ArrowUp, Modifiers::NONE, 40);
            }
            note(h, "curseur");
        }

        if on("sélection") {
            h.act("sélection");
            for _ in 0..reps {
                h.keys(Key::ArrowDown, Modifiers::SHIFT, 30);
                h.keys(Key::ArrowRight, Modifiers::SHIFT | Modifiers::COMMAND, 10);
                h.key(Key::ArrowLeft, Modifiers::NONE);
            }
            note(h, "sélection");
        }

        if on("frappe") {
            h.act("frappe");
            for _ in 0..reps {
                h.key(Key::Enter, Modifiers::NONE);
                h.text("$total = $this->compute($client, 42) + strlen('abc');");
                h.key(Key::Enter, Modifiers::NONE);
                h.text("// commentaire de test pour le banc");
                h.keys(Key::Backspace, Modifiers::NONE, 20);
            }
            note(h, "frappe");
        }
        h.pace(None);
        h.act("calme");
        h.settle(Duration::from_secs(5));
        h.pace(Some(120.0));

        h.act("molette après frappe");
        for _ in 0..30 {
            h.frame(vec![wheel(1.0)]);
        }
        let _ = gesture(h, Vec::new());
        note(h, "molette après frappe");

        // Premier affichage d'un onglet : d'autres fichiers du même dossier (de même extension,
        // jamais montrés), ouverts l'un après l'autre jusqu'au calme. Les images comptées sont
        // celles du nouvel onglet, analyse en arrière-plan comprise. Seulement demandé
        // (TENET_BENCH_GESTES=onglet) : les autres gestes gardent leurs mesures.
        // TENET_BENCH_ONGLETS : les fichiers à ouvrir, à la place.
        if gestes.iter().any(|g| g == "onglet") {
            let ext = file.extension().map(|e| e.to_os_string());
            let mut others: Vec<std::path::PathBuf> = std::fs::read_dir(file.parent().unwrap_or(&root))
                .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_file() && *p != file && p.extension().map(|e| e.to_os_string()) == ext).collect())
                .unwrap_or_default();
            others.sort();
            // TENET_BENCH_ONGLETS=chemin,chemin… (relatifs au projet) : ces fichiers-là.
            if let Ok(list) = std::env::var("TENET_BENCH_ONGLETS") {
                others = list.split(',').map(|p| root.join(p)).filter(|p| p.is_file()).collect();
            }
            for other in others.iter().take(4 * reps) {
                h.act("onglet");
                h.open(other);
                h.settle(Duration::from_secs(5));
            }
            note(h, "onglet");
        }
        h.report.notes = notes;
    })
}

fn run(c: &corpus::Corpus) -> Report {
    scroll_bench(c, "defilement", false)
}

fn run_minimap(c: &corpus::Corpus) -> Report {
    scroll_bench(c, "defilement-minimap", true)
}

fn view(h: &Harness) -> Option<&crate::editor::EditorView> {
    match h.app.tabs.get(h.app.active) {
        Some(Tab::Editor(e)) => Some(&e.view),
        _ => None,
    }
}

/// (position dessinée, cible) en y.
fn ys(h: &Harness) -> (f32, f32) {
    view(h).map_or((0.0, 0.0), |v| (v.painted.y, v.scroll_target().y))
}

/// Un geste : une liste d'événements par image, puis des images vides jusqu'au repos.
/// Renvoie les positions dessinées image par image, et le nombre d'images du geste.
fn gesture(h: &mut Harness, steps: Vec<Vec<Event>>) -> (f32, Vec<f32>, usize) {
    let y0 = ys(h).0;
    let n = steps.len();
    let mut out = Vec::new();
    for ev in steps {
        h.frame(ev);
        out.push(ys(h).0);
    }
    for _ in 0..600 {
        let (_, again) = h.frame(Vec::new());
        out.push(ys(h).0);
        let k = out.len();
        if !again && out[k - 1] == out[k - 2] {
            break;
        }
    }
    (y0, out, n)
}

/// Images (comptées depuis la première du geste, 1 = celle-là) où la position dessinée atteint
/// la fraction `f` du chemin.
fn reach(y0: f32, ys: &[f32], f: f32) -> usize {
    let fin = *ys.last().unwrap_or(&y0);
    let want = y0 + (fin - y0) * f;
    ys.iter().position(|&y| if fin >= y0 { y >= want - 0.5 } else { y <= want + 0.5 }).map_or(ys.len(), |i| i + 1)
}

fn wheel(dy: f32) -> Event {
    Event::MouseWheel { unit: MouseWheelUnit::Line, delta: vec2(0.0, dy), phase: TouchPhase::Move, source: MouseWheelSource::Wheel, modifiers: Modifiers::NONE }
}

fn pad(dy: f32, phase: TouchPhase) -> Event {
    Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, dy), phase, source: MouseWheelSource::Trackpad, modifiers: Modifiers::NONE }
}

/// Médiane, p95 et pire des images étiquetées `label` : temps écoulé, puis processeur.
fn times(h: &Harness, label: &str) -> String {
    let pick = |cpu: bool| -> Vec<f64> {
        let mut v: Vec<f64> = h.report.frames.iter().zip(&h.report.cpu).filter(|(f, _)| f.0 == label).map(|(f, c)| if cpu { *c } else { f.1 }).collect();
        v.sort_by(f64::total_cmp);
        v
    };
    let (wall, cpu) = (pick(false), pick(true));
    if wall.is_empty() {
        return String::new();
    }
    let at = |v: &[f64], p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    format!(
        "{} images · médiane {:.2} ms · p95 {:.2} ms · pire {:.2} ms · processeur : médiane {:.2} ms · p95 {:.2} ms · pire {:.2} ms",
        wall.len(),
        at(&wall, 0.5),
        at(&wall, 0.95),
        wall[wall.len() - 1],
        at(&cpu, 0.5),
        at(&cpu, 0.95),
        cpu[cpu.len() - 1]
    )
}

fn to_top(h: &mut Harness) {
    h.act("haut");
    h.key(Key::Home, Modifiers::COMMAND);
    h.settle(Duration::from_secs(3));
}

fn scroll_bench(c: &corpus::Corpus, name: &str, minimap: bool) -> Report {
    let Some(file) = c.editor_files.iter().find(|f| f.ends_with("Huge.php")).cloned() else {
        return Report { name: format!("{name} (Huge.php absent)"), ..Default::default() };
    };
    let hz: f64 = std::env::var("TENET_BENCH_HZ").ok().and_then(|v| v.parse().ok()).unwrap_or(120.0);
    let sticky = std::env::var("TENET_BENCH_STICKY").map_or(true, |v| v != "0");
    play(name, &c.root, None, |h| {
        h.app.settings.sticky_scroll = sticky;
        h.app.settings.minimap = minimap;
        h.act("ouvrir");
        h.open(&file);
        h.settle(Duration::from_secs(15));
        let p = h.editor_point();
        h.move_to(p);
        h.pace(Some(hz));
        let mut notes = vec![format!("cadence {hz} Hz · défilement collant {} · minimap {}", if sticky { "oui" } else { "non" }, if minimap { "oui" } else { "non" })];

        // Crans isolés : le geste le plus courant, le premier cran doit se voir tout de suite.
        h.act("molette: cran isolé");
        let (mut first, mut done, mut ninety) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..12 {
            let (y0, v, _) = gesture(h, vec![vec![wheel(-1.0)]]);
            let fin = *v.last().unwrap();
            first.push(((v[0] - y0) / (fin - y0).max(0.01) * 100.0).round());
            ninety.push(reach(y0, &v, 0.9));
            done.push(reach(y0, &v, 1.0));
        }
        notes.push(format!("molette, cran isolé : 1re image {:?} % du cran · 90 % à l'image {:?} · arrivée à l'image {:?}", first[0], ninety[0], done[0]));
        notes.push(format!("   {}", times(h, "molette: cran isolé")));

        // Rafale : un cran par image ; ce qui compte est le retard au dernier cran.
        h.act("molette: rafale");
        let mut gap = 0.0f32;
        for _ in 0..20 {
            h.frame(vec![wheel(-1.0)]);
            let (p, t) = ys(h);
            gap = (t - p).abs();
        }
        let (_, v, _) = gesture(h, Vec::new());
        let fin = *v.last().unwrap();
        let after = v.iter().position(|&y| (y - fin).abs() < 0.5).map_or(v.len(), |i| i + 1);
        notes.push(format!("molette, rafale de 20 crans (un par image) : écart cible-image au dernier cran {gap:.0} px · arrivée {after} image(s) après"));
        notes.push(format!("   {}", times(h, "molette: rafale")));

        // Pavé tactile : 80 deltas de 6 points, puis le lâcher (l'élan).
        h.act("pavé tactile");
        let mut steps = vec![vec![pad(-6.0, TouchPhase::Start)]];
        steps.extend((0..80).map(|_| vec![pad(-6.0, TouchPhase::Move)]));
        steps.push(vec![pad(0.0, TouchPhase::End)]);
        let mut worst_gap = 0.0f32;
        let n = steps.len();
        let y0 = ys(h).0;
        let mut v = Vec::new();
        for ev in steps {
            h.frame(ev);
            let (p, t) = ys(h);
            worst_gap = worst_gap.max((t - p).abs());
            v.push(p);
        }
        let (_, rest, _) = gesture(h, Vec::new());
        let coast = rest.len();
        notes.push(format!(
            "pavé tactile, 82 images : écart cible-image au pire {worst_gap:.1} px · parcouru {:.0} px · élan {coast} image(s)",
            v[n - 1] - y0
        ));
        notes.push(format!("   {}", times(h, "pavé tactile")));

        // Page suivante.
        to_top(h);
        h.act("page suivante");
        let (mut done, mut first) = (Vec::new(), Vec::new());
        for _ in 0..8 {
            let down = |pressed| Event::Key { key: Key::PageDown, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            let (y0, v, _) = gesture(h, vec![vec![down(true)], vec![down(false)]]);
            let fin = *v.last().unwrap();
            first.push(((v[0] - y0) / (fin - y0).max(0.01) * 100.0).round());
            done.push(reach(y0, &v, 1.0));
        }
        notes.push(format!("page suivante : 1re image {:?} % · arrivée à l'image {:?}", first[0], done[0]));
        notes.push(format!("   {}", times(h, "page suivante")));

        // Glisser du pouce : 60 pas de 4 points.
        to_top(h);
        h.act("glisser le pouce");
        let bar = view(h).map_or(Rect::NOTHING, |v| v.vbar);
        let x = bar.center().x;
        let mut y = bar.top() + 12.0;
        h.move_to(pos2(x, y));
        h.frame(vec![Event::PointerButton { pos: pos2(x, y), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let (mut late, mut worst) = (0usize, 0.0f32);
        for k in 0..60 {
            y += 4.0;
            h.frame(vec![Event::PointerMoved(pos2(x, y))]);
            let shown = ys(h).0;
            let now = view(h).map_or(0.0, |v| v.scroll.y);
            // Les premiers pas ne sont pas encore un glisser pour egui.
            if k >= 3 && (now - shown).abs() > 0.5 {
                late += 1;
                worst = worst.max((now - shown).abs());
            }
        }
        h.frame(vec![Event::PointerButton { pos: pos2(x, y), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        notes.push(format!("glisser le pouce, 57 pas : {late} image(s) dessinée(s) en retard sur le pouce, au pire {worst:.0} px"));
        notes.push(format!("   {}", times(h, "glisser le pouce")));

        if minimap {
            // Glisser la zone visible de la minimap : 60 pas de 3 points.
            to_top(h);
            h.act("glisser la minimap");
            let mm = view(h).map_or(Rect::NOTHING, |v| v.minimap_rect);
            let x = mm.center().x;
            let mut y = mm.top() + 6.0;
            h.move_to(pos2(x, y));
            h.frame(vec![Event::PointerButton { pos: pos2(x, y), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            for _ in 0..60 {
                y += 3.0;
                h.frame(vec![Event::PointerMoved(pos2(x, y))]);
            }
            h.frame(vec![Event::PointerButton { pos: pos2(x, y), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            notes.push(format!("glisser la minimap, 60 pas : arrivé à {:.0} px", ys(h).0));
            notes.push(format!("   {}", times(h, "glisser la minimap")));
        }
        // Frappe au milieu du fichier : les morceaux visibles de la minimap se redessinent.
        h.act("frappe");
        let before = view(h).map_or(0, |v| v.minimap.built);
        h.move_to(h.editor_point());
        h.click(h.editor_point());
        h.text("$abc = 1;");
        h.settle(Duration::from_secs(3));
        let built = view(h).map_or(0, |v| v.minimap.built) - before;
        let (all, us) = view(h).map_or((0, 0), |v| (v.minimap.built, v.minimap.build_us));
        notes.push(format!("minimap : {all} morceau(x) dessiné(s) en tout, {:.2} ms chacun en moyenne", us as f64 / 1000.0 / all.max(1) as f64));
        notes.push(format!("frappe de 9 caractères : {built} morceau(x) de minimap redessiné(s)"));
        notes.push(format!("   {}", times(h, "frappe")));
        h.report.notes = notes;
    })
}

/// Le défilement collant et la minimap dans la vraie application : les en-têtes figés après
/// quelques crans de molette, le clic sur l'un d'eux, la minimap dessinée, son clic qui défile.
#[test]
fn sticky_lines_and_minimap_in_the_app() {
    let dir = std::env::temp_dir().join(format!("tenet-sticky-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.php");
    let mut src = String::from("<?php\nclass Foo\n{\n    public function bar()\n    {\n        if ($x) {\n");
    for i in 0..200 {
        src.push_str(&format!("            echo {i};\n"));
    }
    src.push_str("        }\n    }\n}\n");
    std::fs::write(&file, &src).unwrap();
    let mut h = Harness::new(&dir, Some(&file));
    h.app.settings.smooth_scroll = false;
    h.app.settings.minimap = true;
    h.open(&file);
    h.settle(Duration::from_secs(5));
    let stuck = |h: &Harness| view(h).map(|v| v.sticky_hits.iter().map(|x| x.1).collect::<Vec<_>>()).unwrap_or_default();
    assert!(stuck(&h).is_empty(), "en haut du fichier : rien de collé");
    let p = h.editor_point();
    h.move_to(p);
    h.wheel(-10);
    h.settle(Duration::from_secs(2));
    // La classe, la méthode et le if, dans cet ordre.
    assert_eq!(stuck(&h), [1, 3, 5]);
    // La minimap est là, dessinée, et la barre de défilement reste à sa droite.
    let v = view(&h).unwrap();
    let (mm, bar) = (v.minimap_rect, v.vbar);
    assert!(mm.width() > 40.0 && mm.right() <= bar.left() + 0.5, "{mm:?} {bar:?}");
    assert!(v.minimap.built > 0);
    // Clic sur la ligne de la méthode : le curseur y va ; elle s'affiche sous la classe, seule
    // collée.
    let hit = v.sticky_hits.iter().find(|x| x.1 == 3).unwrap().0;
    h.click(hit.center());
    h.settle(Duration::from_secs(2));
    let t = h.app.editor().unwrap();
    assert_eq!(t.doc.line_of(t.doc.primary().head), 3);
    assert_eq!(stuck(&h), [1]);
    // Clic en bas de la minimap : l'éditeur descend vers la fin.
    let before = view(&h).unwrap().scroll.y;
    h.click(pos2(mm.center().x, mm.bottom() - 4.0));
    h.settle(Duration::from_secs(2));
    assert!(view(&h).unwrap().scroll.y > before + 500.0, "{before} → {}", view(&h).unwrap().scroll.y);
    // Désactivés : plus de lignes collées ni de minimap.
    h.app.settings.sticky_scroll = false;
    h.app.settings.minimap = false;
    h.settle(Duration::from_secs(1));
    let v = view(&h).unwrap();
    assert!(v.sticky_hits.is_empty() && v.minimap_rect == Rect::NOTHING);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Mémoire résidente du processus, en Mo (Linux).
fn rss_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0)
}

/// Un fichier PHP d'au moins `bytes` octets : des classes complètes (méthodes, chaînes,
/// heredoc, closures), des fonctions, comme un gros fichier généré ou concaténé.
fn big_php(bytes: usize) -> String {
    use std::fmt::Write as _;
    let mut s = String::from("<?php\n\nnamespace App\\Bench;\n\nuse App\\Base\\{Repository, Clock};\n\n");
    let mut n = 0;
    while s.len() < bytes {
        let _ = write!(s, "/**\n * Service {n}.\n */\nfinal class Service{n} extends Base implements Contract\n{{\n    public const LIMIT = {n};\n    private array $items = ['alpha' => 1, 'beta' => [1, 2, 3]];\n\n");
        for m in 0..8 {
            let _ = write!(
                s,
                "    public function find{m}(int $a, string $b = 'x'): ?array\n    {{\n        $sql = \"SELECT id FROM users_{n} WHERE id = $a\";\n        $html = <<<HTML\n<div class=\"row-{m}\">{{$b}}</div>\nHTML;\n        foreach ($this->items as $k => $v) {{\n            if ($k === '{m}') {{\n                $a += match (true) {{ $v > 10 => 2, default => 3 }};\n            }}\n        }}\n        return [$sql, $html, fn($x) => $x * $a, self::LIMIT];\n    }}\n\n"
            );
        }
        let _ = write!(s, "}}\n\nfunction helper_{n}(array $rows): array\n{{\n    return array_map(fn($r) => $r['id'] ?? {n}, $rows);\n}}\n\n");
        n += 1;
    }
    s
}

/// Des images jusqu'à ce que les analyses de fond du fichier affiché soient reprises (fenêtre,
/// parcours du fichier entier), au plus 60 s.
fn quiet_syntax(h: &mut Harness) {
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until && h.app.editor().is_some_and(|t| t.doc.syntax_pending()) {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
    h.settle(Duration::from_secs(5));
}

fn run_big(c: &corpus::Corpus) -> Report {
    let mb: usize = std::env::var("TENET_BENCH_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(10);
    let file = c.root.join("gros/Big.php");
    let _ = std::fs::create_dir_all(file.parent().unwrap());
    std::fs::write(&file, big_php(mb << 20)).unwrap();
    play("defilement-gros", &c.root, None, |h| {
        let rss0 = rss_mb();
        h.act("ouvrir");
        let t = Instant::now();
        h.open(&file);
        let ready = t.elapsed();
        h.settle(Duration::from_secs(60));
        quiet_syntax(h);
        let mut notes = vec![format!("fichier de {mb} Mo · ouvert en {:.0} ms · calme (fenêtre, structure du fichier entier) après {:.1} s · mémoire résidente {:.0} → {:.0} Mo", ready.as_secs_f64() * 1000.0, t.elapsed().as_secs_f64(), rss0, rss_mb())];
        let p = h.editor_point();
        h.move_to(p);
        h.click(p);
        h.pace(Some(120.0));

        h.act("molette");
        for _ in 0..60 {
            h.frame(vec![wheel(-3.0)]);
        }
        let _ = gesture(h, Vec::new());
        notes.push(format!("molette, 60 crans : {}", times(h, "molette")));

        h.act("page suivante");
        for _ in 0..150 {
            let down = |pressed| Event::Key { key: Key::PageDown, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            h.frame(vec![down(true)]);
            h.frame(vec![down(false)]);
        }
        let _ = gesture(h, Vec::new());
        notes.push(format!("page suivante ×150 : {}", times(h, "page suivante")));

        // Le pouce de la barre, du haut en bas : la vue traverse tout le fichier, la fenêtre de
        // l'arbre la suit.
        to_top(h);
        h.act("glisser le pouce");
        let bar = view(h).map_or(Rect::NOTHING, |v| v.vbar);
        let (x, top) = (bar.center().x, bar.top() + 6.0);
        let steps = 200;
        let dy = (bar.height() - 12.0) / steps as f32;
        h.move_to(pos2(x, top));
        h.frame(vec![Event::PointerButton { pos: pos2(x, top), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        for k in 1..=steps {
            h.frame(vec![Event::PointerMoved(pos2(x, top + dy * k as f32))]);
        }
        let end = pos2(x, top + dy * steps as f32);
        h.frame(vec![Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        notes.push(format!("glisser le pouce de bout en bout, {steps} pas : {}", times(h, "glisser le pouce")));
        h.pace(None);
        h.act("calme en bas");
        let t = Instant::now();
        h.settle(Duration::from_secs(30));
        quiet_syntax(h);
        let covered = h.app.editor().and_then(|t| t.doc.syntax_covered().map(|r| (r.len(), t.doc.rope.len_bytes(), t.doc.rope.byte_to_line(r.start))));
        notes.push(format!("arbre à jour en bas après {:.0} ms · fenêtre {:?} (octets, taille du texte, 1re ligne)", t.elapsed().as_secs_f64() * 1000.0, covered));
        h.pace(Some(120.0));

        h.act("molette en bas");
        for _ in 0..60 {
            h.frame(vec![wheel(3.0)]);
        }
        let _ = gesture(h, Vec::new());
        notes.push(format!("molette vers le haut, 60 crans : {}", times(h, "molette en bas")));

        h.act("frappe");
        h.click(h.editor_point());
        h.text("$abc = 1;");
        h.settle(Duration::from_secs(5));
        notes.push(format!("frappe : {}", times(h, "frappe")));

        h.act("début");
        h.key(Key::Home, Modifiers::COMMAND);
        h.settle(Duration::from_secs(10));
        notes.push(format!("retour au début : {}", times(h, "début")));
        notes.push(format!("mémoire résidente à la fin : {:.0} Mo", rss_mb()));
        h.report.notes = notes;
    })
}
