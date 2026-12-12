//! Le débogueur dans l'application entière (banc, sans fenêtre), sur le faux adaptateur :
//! valeur au survol, Alt-F8, ajouter à la surveillance, Alt-F9.

use std::time::{Duration, Instant};

use super::bench::Harness;
use super::*;
use crate::debug::session::{ExChoice, tests::fake_session_on};

#[test]
fn hover_evaluate_watch_and_run_to_cursor_in_the_app() {
    let dir = std::env::temp_dir().join(format!("tenet-debug-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.py");
    std::fs::write(&file, "def f(n):\n    x = n\n    obj = {\"a\": 1}\n    y = x + 1\n    y = x + 2\n    y = x + 3\n    y = x + 4\n    y = x + 5\n    y = x + 6\n    return y + len(obj)\n").unwrap();
    let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new(&dir, Some(&file));
    h.open(&file);
    h.settle(Duration::from_secs(5));
    let (s, _fake) = fake_session_on(&file, ExChoice::new(), vec![2], vec![]);
    h.app.debugger.session = Some(s);
    h.app.debugger.panel = true;
    let until = Instant::now() + Duration::from_secs(10);
    while h.app.debugger.exec_line(&file) != Some(2) {
        assert!(Instant::now() < until, "pas d'arrêt");
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(10));
    }
    // Survol de « obj » : sa valeur, dépliable, en tête de l'infobulle.
    let pos = h.app.editor().unwrap().doc.pos(2, 5);
    h.app.editor().unwrap().doc.set_cursor(pos, false);
    h.frame(Vec::new());
    let caret = h.app.editor().unwrap().view.caret_screen;
    h.move_to(caret + vec2(2.0, -6.0));
    let until = Instant::now() + Duration::from_secs(10);
    while h.app.debugger.hover_value().is_none() || !h.app.debugger.hover.as_ref().is_some_and(|c| c.rect.is_positive()) {
        if Instant::now() > until {
            let (hov, paused) = (format!("{:?}", h.app.debugger.hover), h.app.debugger.paused());
            let t = h.app.editor().unwrap();
            panic!("pas de valeur au survol : {hov} caret {caret:?} survol {:?} pause {paused} doc {:?}", t.view.hovered(), t.view.doc_popup.is_some());
        }
        h.move_to(caret + vec2(2.0, -6.0));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.app.debugger.hover.as_ref().unwrap().expr, "obj");
    assert_eq!(h.app.debugger.hover_value().unwrap().value, "Obj()");
    // La souris s'en va loin du mot : la carte part.
    h.move_to(pos2(5.0, 5.0));
    h.frame(Vec::new());
    assert!(h.app.debugger.hover.is_none());
    // Alt-F8 : la fenêtre, préremplie avec le nom sous le curseur, et son résultat.
    h.cmd(Cmd::DebugEvaluate);
    assert_eq!(h.app.debugger.eval.as_ref().map(|d| d.input.as_str()), Some("obj"));
    h.settle(Duration::from_secs(2));
    // Ajouter à la surveillance : « x » de la ligne 1.
    let p = h.app.editor().unwrap().doc.pos(1, 4);
    h.app.editor().unwrap().doc.set_cursor(p, false);
    h.cmd(Cmd::DebugAddWatch);
    assert_eq!(h.app.debugger.watches, ["x"]);
    // Alt-F9 : jusqu'à la ligne 6.
    let p = h.app.editor().unwrap().doc.pos(6, 4);
    h.app.editor().unwrap().doc.set_cursor(p, false);
    h.cmd(Cmd::DebugRunToCursor);
    let until = Instant::now() + Duration::from_secs(10);
    while h.app.debugger.exec_line(&file) != Some(6) {
        assert!(Instant::now() < until, "pas d'arrêt au curseur");
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(10));
    }
    h.app.debugger.eval = None;
    h.app.debugger.session = None;
    let _ = std::fs::remove_dir_all(&dir);
}
