//! Banc du défilement de l'éditeur, sur le gros fichier PHP du corpus, à cadence d'écran
//! imposée (120 images par seconde, comme sous la synchronisation verticale) : crans de molette
//! isolés et en rafale, pavé tactile en petits deltas continus (puis l'élan), Page suivante,
//! glisser du pouce de la barre. Pour chaque geste : le temps des images (médiane, p95, pire) et
//! le retard de l'image sur le geste, mesuré sur la position avec laquelle les lignes ont
//! réellement été dessinées.
//!
//!   TENET_BENCH_ONLY=defilement TENET_BENCH_BUDGET=0 cargo test --profile fast -p tenet-app bench_app -- --ignored --nocapture --test-threads=1
//!
//! TENET_BENCH_HZ : la cadence (120 par défaut).

use egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, pos2, vec2};

use super::*;

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![Scenario { name: "defilement", run }]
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

fn run(c: &corpus::Corpus) -> Report {
    let Some(file) = c.editor_files.iter().find(|f| f.ends_with("Huge.php")).cloned() else {
        return Report { name: "defilement (Huge.php absent)".into(), ..Default::default() };
    };
    let hz: f64 = std::env::var("TENET_BENCH_HZ").ok().and_then(|v| v.parse().ok()).unwrap_or(120.0);
    play("defilement", &c.root, None, |h| {
        h.act("ouvrir");
        h.open(&file);
        h.settle(Duration::from_secs(15));
        let p = h.editor_point();
        h.move_to(p);
        h.pace(Some(hz));
        let mut notes = vec![format!("cadence {hz} Hz")];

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
        h.report.notes = notes;
    })
}
