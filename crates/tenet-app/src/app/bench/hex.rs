//! Banc de l'éditeur hexa : un fichier creux de 8 Go (ouverture, molette, pages, fin, aller à,
//! frappe en hexa et en texte, enregistrement en place, insertion, suppression, annulation,
//! recherche jusqu'à 6 Go, défilement pendant une recherche), puis un petit binaire modifié en
//! longueur et enregistré par copie. Les fichiers sont créés hors du projet (le corpus) : la
//! recherche dans le projet des autres scénarios ne lit pas 8 Go.

use std::io::{Seek, SeekFrom, Write};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};

use super::*;

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![Scenario { name: "hex", run }]
}

/// L'onglet actif, s'il est hexa.
fn hex(h: &Harness) -> Option<&crate::hexview::HexTab> {
    match h.app.tabs.get(h.app.active) {
        Some(Tab::Hex(t)) => Some(t),
        _ => None,
    }
}

/// Des images jusqu'à la fin de la recherche ou de l'enregistrement (au plus `max`).
fn wait(h: &mut Harness, max: Duration) {
    let until = Instant::now() + max;
    while Instant::now() < until && hex(h).is_some_and(|t| t.busy()) {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
    h.settle(Duration::from_secs(2));
}

fn write_at(f: &mut std::fs::File, off: u64, bytes: &[u8]) {
    f.seek(SeekFrom::Start(off)).unwrap();
    f.write_all(bytes).unwrap();
}

fn run(c: &corpus::Corpus) -> Report {
    let dir = std::env::temp_dir().join(format!("tenet-bench-hex-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("huit-go.bin");
    let size: u64 = 8 << 30;
    {
        let mut f = std::fs::File::create(&big).unwrap();
        f.set_len(size).unwrap();
        write_at(&mut f, 0, b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
        write_at(&mut f, 6 << 30, b"NEEDLE-HEX");
        write_at(&mut f, size - 8, b"THE-END!");
    }
    let small = dir.join("petit.bin");
    let mut x: u32 = 12345;
    let data: Vec<u8> = (0..1 << 20)
        .map(|i| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            if i % 7 == 0 { 0 } else { (x >> 16) as u8 }
        })
        .collect();
    std::fs::write(&small, &data).unwrap();
    let report = play("hex", &c.root, None, |h| {
        h.act("ouvrir 8 Go");
        h.open(&big);
        h.settle(Duration::from_secs(5));
        assert_eq!(hex(h).map(|t| t.len()), Some(size), "le fichier de 8 Go s'ouvre dans l'éditeur hexa");
        let p = h.editor_point();
        h.move_to(p);
        h.act("molette 8 Go");
        h.wheel(-40);
        h.act("page bas 8 Go");
        h.keys(Key::PageDown, Modifiers::NONE, 20);
        h.act("fin 8 Go");
        h.key(Key::End, Modifiers::COMMAND);
        h.act("molette en fin 8 Go");
        h.wheel(10);
        h.act("début 8 Go");
        h.key(Key::Home, Modifiers::COMMAND);
        h.act("aller à 7 Go");
        h.cmd(Cmd::GotoMember);
        h.text("0x1C0000000");
        h.key(Key::Enter, Modifiers::NONE);
        assert_eq!(hex(h).map(|t| t.cursor()), Some(7 << 30), "aller à");
        h.act("frappe hexa");
        h.text("deadbeef");
        h.act("frappe texte");
        h.key(Key::Tab, Modifiers::NONE);
        h.text("tenet");
        h.key(Key::Tab, Modifiers::NONE);
        h.act("enregistrer en place 8 Go");
        h.cmd(Cmd::Save);
        wait(h, Duration::from_secs(30));
        assert_eq!(hex(h).map(|t| t.dirty()), Some(false), "enregistré");
        h.act("insertion");
        h.key(Key::Insert, Modifiers::NONE);
        h.text("0011223344");
        h.act("suppression");
        h.keys(Key::Delete, Modifiers::NONE, 5);
        h.keys(Key::Backspace, Modifiers::NONE, 3);
        h.act("annuler");
        h.keys(Key::Z, Modifiers::COMMAND, 6);
        h.act("rétablir");
        h.keys(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT, 3);
        h.keys(Key::Z, Modifiers::COMMAND, 10);
        h.key(Key::Insert, Modifiers::NONE);
        assert_eq!(hex(h).map(|t| t.dirty()), Some(false), "tout annulé");
        h.act("tout sélectionner 8 Go");
        h.key(Key::A, Modifiers::COMMAND);
        h.key(Key::Escape, Modifiers::NONE);
        h.act("recherche 8 Go");
        h.key(Key::Home, Modifiers::COMMAND);
        h.cmd(Cmd::Find);
        h.text("4E 45 45 44 4C 45 2D 48 45 58");
        h.key(Key::Enter, Modifiers::NONE);
        wait(h, Duration::from_secs(120));
        assert_eq!(hex(h).map(|t| t.cursor()), Some((6 << 30) + 10), "trouvé à 6 Go");
        h.act("molette pendant une recherche");
        h.key(Key::Escape, Modifiers::NONE);
        h.cmd(Cmd::Find);
        h.key(Key::A, Modifiers::COMMAND);
        h.text("CA FE BA BE 00 11");
        h.key(Key::Enter, Modifiers::NONE);
        h.move_to(p);
        for _ in 0..30 {
            h.wheel(-3);
            h.keys(Key::PageDown, Modifiers::NONE, 1);
        }
        h.act("arrêter la recherche");
        h.cmd(Cmd::Find);
        h.key(Key::Escape, Modifiers::NONE);
        h.settle(Duration::from_secs(2));
        h.act("fermer 8 Go");
        h.cmd(Cmd::CloseTab);
        assert!(hex(h).is_none(), "fermé");
        h.act("ouvrir petit binaire");
        h.open(&small);
        h.settle(Duration::from_secs(5));
        let p = h.editor_point();
        h.move_to(p);
        h.act("molette petit binaire");
        h.wheel(-30);
        h.act("page bas petit binaire");
        h.keys(Key::PageDown, Modifiers::NONE, 20);
        h.key(Key::Home, Modifiers::COMMAND);
        h.act("insertion petit binaire");
        h.key(Key::Insert, Modifiers::NONE);
        h.text("cafebabe");
        h.keys(Key::Delete, Modifiers::NONE, 16);
        h.act("enregistrer par copie");
        h.cmd(Cmd::Save);
        wait(h, Duration::from_secs(30));
        assert_eq!(hex(h).map(|t| t.dirty()), Some(false), "enregistré par copie");
        h.act("fermer petit binaire");
        h.cmd(Cmd::CloseTab);
        // Polices déjà prêtes (comme dans l'application, où l'éditeur les a servies) : le coût
        // d'une ouverture ordinaire.
        h.act("rouvrir 8 Go");
        h.open(&big);
        h.settle(Duration::from_secs(5));
        h.act("fermer 8 Go");
        h.cmd(Cmd::CloseTab);
    });
    // Ce que les enregistrements ont écrit.
    if report.panic.is_none() {
        let mut f = std::fs::File::open(&big).unwrap();
        let mut b = [0u8; 9];
        f.seek(SeekFrom::Start(7 << 30)).unwrap();
        std::io::Read::read_exact(&mut f, &mut b).unwrap();
        assert_eq!(&b, b"\xde\xad\xbe\xeftenet", "enregistrement en place");
        assert_eq!(std::fs::metadata(&big).unwrap().len(), size);
        let saved = std::fs::read(&small).unwrap();
        let mut expect = data.clone();
        expect.splice(0..16, [0xca, 0xfe, 0xba, 0xbe]);
        assert_eq!(saved.len(), expect.len(), "enregistrement par copie");
        assert!(saved == expect, "enregistrement par copie");
    }
    let _ = std::fs::remove_dir_all(&dir);
    report
}
