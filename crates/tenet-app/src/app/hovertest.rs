//! La souris dans l'éditeur : la documentation au survol, souris immobile (rien d'autre qu'elle
//! ne réveille l'écran), et les curseurs ajoutés par Alt-clic.

use super::bench::Harness;
use super::*;

#[test]
fn hover_shows_without_moving_again() {
    let dir = std::env::temp_dir().join(format!("tenet-hover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.php");
    std::fs::write(&path, "<?php\nfunction hover_me(int $x): int\n{\n    return $x + 1;\n}\n\nhover_me(1);\necho hover_me(2);\n").unwrap();
    let mut h = Harness::new(&dir, None);
    h.settle(Duration::from_secs(10));
    h.open(&path);
    h.settle(Duration::from_secs(5));
    // L'alerte de la ligne 6 est posée ici : la vraie demande un analyseur PHP, que toutes les
    // machines n'ont pas.
    let d = Diagnostic { line: 6, col: 0, end_line: 6, end_col: 8, severity: Severity::Warning, message: "résultat inutilisé".into(), source: "test", related: Vec::new() };
    h.app.tool_diags.entry(path.clone()).or_default().insert("test", vec![d]);
    // Sur le nom de l'appel, ligne 7.
    let v = &h.app.editor().unwrap().view;
    let at = v.spots.0 + vec2(70.0, v.line_height() * 7.0);
    h.move_to(at);
    h.idle(Duration::from_millis(900));
    let v = &h.app.editor().unwrap().view;
    assert!(v.doc_popup.is_some(), "la documentation est trouvée (survol {:?})", v.hovered());
    assert!(v.doc_shown(), "la bulle est dessinée sans autre mouvement");
    // Venue d'ailleurs, ou d'un nom signalé (résultat inutilisé, ligne 6) dont la bulle est
    // encore là : elle arrive sur le nom et s'arrête, sans autre geste.
    let flagged = at + vec2(-40.0, -h.app.editor().unwrap().view.line_height());
    for from in [at + vec2(300.0, 60.0), flagged] {
        h.move_to(from);
        h.idle(Duration::from_millis(700));
        h.idle(Duration::from_millis(50));
        let v = &h.app.editor().unwrap().view;
        assert_eq!((v.doc_shown(), v.diag_card_shown()), (false, from == flagged));
        h.move_to(at);
        h.idle(Duration::from_millis(900));
        assert!(h.app.editor().unwrap().view.doc_shown(), "la bulle vient en arrivant de {from:?}");
    }
    // Un clic sur le nom la ferme ; la souris restée dessus la fait revenir.
    h.click(at);
    h.idle(Duration::from_millis(900));
    assert!(h.app.editor().unwrap().view.doc_shown(), "la bulle revient après un clic");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Une constante en minuscules, définie dans un autre fichier : sa carte, et sa valeur sur celle
/// de la variable qui la reprend, jusque dans une chaîne.
#[test]
fn lowercase_constant_from_another_file() {
    let dir = std::env::temp_dir().join(format!("tenet-hoverconst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.php"), "<?php\ndefined('api_key') || define('api_key', 'abc');\n").unwrap();
    let path = dir.join("a.php");
    let src = "<?php\nfunction f() {\n    $key = api_key;\n    return \"?key=$key\";\n}\n";
    std::fs::write(&path, src).unwrap();
    let mut h = Harness::new(&dir, None);
    h.settle(Duration::from_secs(10));
    h.open(&path);
    h.settle(Duration::from_secs(5));
    let q = h.app.quick_info(src.find("api_key").unwrap() + 2).expect("la constante");
    assert_eq!((q.info.value.unwrap().code, q.source), ("'abc'".to_string(), "config.php:2".to_string()));
    let q = h.app.quick_info(src.find("$key\"").unwrap() + 2).expect("la variable dans la chaîne");
    assert_eq!((q.info.value.unwrap().code, q.info.resolved.unwrap().code), ("api_key".to_string(), "'abc'".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Alt-clic ajoute un curseur, même si la main tremble pendant le clic ; un vrai glissement
/// fait une sélection rectangulaire.
#[test]
fn alt_click_adds_a_cursor() {
    let dir = std::env::temp_dir().join(format!("tenet-altclick-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt");
    std::fs::write(&path, "un deux trois quatre\n".repeat(8)).unwrap();
    let mut h = Harness::new(&dir, None);
    h.settle(Duration::from_secs(10));
    h.open(&path);
    h.settle(Duration::from_secs(5));
    let v = &h.app.editor().unwrap().view;
    let (origin, lh) = (v.spots.0, v.line_height());
    let at = |line: usize| origin + vec2(40.0, lh * line as f32);
    let alt = |h: &mut Harness, from: egui::Pos2, to: egui::Pos2| {
        h.move_to(from);
        h.frame(vec![egui::Event::ModifiersChanged(egui::Modifiers::ALT)]);
        let b = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::ALT };
        h.frame(vec![b(from, true)]);
        h.move_to(to);
        h.frame(vec![b(to, false)]);
        h.frame(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
    };
    let lines = |h: &mut Harness| {
        let d = &h.app.editor().unwrap().doc;
        d.sels.iter().map(|s| d.line_of(s.head)).collect::<Vec<_>>()
    };
    h.click(at(0));
    alt(&mut h, at(2), at(2));
    assert_eq!(lines(&mut h), [0, 2]);
    // Cinq points de tremblement, à chaque point de départ d'une colonne : jamais perdus.
    for (i, dx) in [0.0, 2.0, 4.0, 6.0, 8.0].into_iter().enumerate() {
        let p = at(3 + i) + vec2(dx, 0.0);
        alt(&mut h, p, p + vec2(5.0, 0.0));
    }
    assert_eq!(lines(&mut h), [0, 2, 3, 4, 5, 6, 7]);
    assert!(h.app.editor().unwrap().doc.sels.iter().all(|s| s.is_empty()));
    h.text("X");
    assert_eq!(h.app.editor().unwrap().doc.rope.to_string().matches('X').count(), 7);
    // Un vrai glissement : le rectangle, seul.
    alt(&mut h, at(1), at(3) + vec2(40.0, 0.0));
    let d = &h.app.editor().unwrap().doc;
    assert_eq!(d.sels.len(), 3);
    assert!(d.sels.iter().all(|s| !s.is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}
