//! Le clavier et les dialogues : ce qui se tape sous un dialogue ou un menu n'atteint jamais le
//! document, et Tab tourne entre les boutons du dialogue.

use super::bench::Harness;
use super::*;

fn open_file(name: &str) -> (PathBuf, PathBuf, Harness) {
    let dir = std::env::temp_dir().join(format!("tenet-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.php");
    std::fs::write(&path, "<?php\necho 1;\n").unwrap();
    let mut h = Harness::new(&dir, None);
    h.settle(Duration::from_secs(10));
    h.open(&path);
    h.settle(Duration::from_secs(5));
    let p = h.editor_point();
    h.click(p);
    h.key(Key::Home, Modifiers::COMMAND);
    (dir, path, h)
}

fn first_line(h: &mut Harness) -> String {
    h.app.editor().unwrap().doc.line_text(0).trim_end().to_string()
}

#[test]
fn typing_under_a_dialog_never_reaches_the_document() {
    let (dir, path, mut h) = open_file("focus-type");
    h.app.overlay = Overlay::DeleteFiles { paths: vec![path.clone()] };
    h.text("a");
    h.key(Key::Tab, Modifiers::NONE);
    h.text("bc");
    h.key(Key::Backspace, Modifiers::NONE);
    assert_eq!(first_line(&mut h), "<?php");
    h.key(Key::Escape, Modifiers::NONE);
    assert!(matches!(h.app.overlay, Overlay::None));
    // Fermé : l'éditeur reprend le clavier.
    h.frame(vec![]);
    h.text("x");
    assert_eq!(first_line(&mut h), "x<?php");
    h.cmd(Cmd::ShowIntentions);
    assert!(!matches!(h.app.overlay, Overlay::None));
    h.text("yz");
    assert_eq!(first_line(&mut h), "x<?php");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Tab mène aux boutons du dialogue et n'en sort pas ; Entrée est alors pour le bouton choisi :
/// « Ne rien supprimer » ne supprime rien.
#[test]
fn enter_on_the_cancel_button_deletes_nothing() {
    let (dir, path, mut h) = open_file("focus-cancel");
    h.app.overlay = Overlay::DeleteFiles { paths: vec![path.clone()] };
    h.frame(vec![]);
    h.frame(vec![]);
    let mut seen = Vec::new();
    for _ in 0..4 {
        h.key(Key::Tab, Modifiers::NONE);
        h.frame(vec![]);
        let id = h.ctx.memory(|m| m.focused()).expect("Tab donne le focus à un bouton");
        let r = h.ctx.read_response(id).unwrap();
        assert_eq!(r.layer_id.order, egui::Order::Foreground, "le focus reste dans le dialogue");
        seen.push((r.rect.min.x as i32, id));
    }
    assert!(h.app.keyboard_nav);
    assert_eq!((seen[0].1, seen[1].1), (seen[2].1, seen[3].1), "Tab tourne entre les deux boutons");
    assert_ne!(seen[0].1, seen[1].1);
    // « Ne rien supprimer » est à gauche.
    if seen[3].0 > seen[2].0 {
        h.key(Key::Tab, Modifiers::NONE);
        h.frame(vec![]);
    }
    h.key(Key::Enter, Modifiers::NONE);
    h.frame(vec![]);
    assert!(matches!(h.app.overlay, Overlay::None), "le bouton a fermé le dialogue");
    assert!(path.exists(), "rien n'est supprimé");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hors dialogue, Tab parcourt vraiment la fenêtre, sans rester sur le premier bouton.
#[test]
fn tab_walks_through_the_window() {
    let (dir, _, mut h) = open_file("focus-walk");
    h.app.close(&h.ctx.clone(), 0);
    h.cmd(Cmd::ShowChanges);
    h.settle(Duration::from_secs(5));
    let mut seen = std::collections::HashSet::new();
    for k in 0..12 {
        h.key(Key::Tab, Modifiers::NONE);
        h.frame(vec![]);
        seen.insert(h.ctx.memory(|m| m.focused()).unwrap_or_else(|| panic!("focus perdu au Tab n° {k}")));
    }
    assert!(seen.len() >= 8, "Tab tourne en rond : {} éléments", seen.len());
    let _ = std::fs::remove_dir_all(&dir);
}
