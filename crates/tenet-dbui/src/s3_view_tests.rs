use super::*;

#[test]
fn words_and_patterns() {
    assert!(matches("a/Facture-Été.PDF", "facture"));
    assert!(matches("a/Facture-Été.PDF", "ÉTÉ"));
    assert!(matches("a/b.pdf", "*.PDF"));
    assert!(!matches("a/b.pdf.txt", "*.pdf"));
    assert!(matches("x/img_12.png", "img_??.*"));
    assert!(!matches("x/img_1.png", "img_??.*"));
}

#[test]
fn names_and_parents() {
    assert_eq!(name_of("a/b/c/"), "c");
    assert_eq!(name_of("c"), "c");
    assert_eq!(parent_of("a/b/"), "a/");
    assert_eq!(parent_of("a/"), "");
    assert_eq!((name_of("/"), name_of("/var/")), ("/", "var"));
    assert_eq!((parent_of("/var/"), parent_of("/")), ("/", ""));
}

/// The page itself, without a window, on a storage served from a folder by rclone.
struct Page {
    server: std::process::Child,
    dir: PathBuf,
    ctx: egui::Context,
    s: S3Session,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const SCREEN: egui::Vec2 = vec2(1200.0, 640.0);

impl Page {
    fn open() -> Option<Self> {
        let dir = std::env::temp_dir().join(format!("tenet-s3-view-{}", tenet_db::config::new_id()));
        let b = dir.join("b");
        for (k, n) in [("factures/2025/a.pdf", 1200), ("factures/2026/b.pdf", 34_000), ("factures/2026/c.txt", 10), ("img/logo.png", 2_300_000), ("lisez-moi.txt", 420), ("sauvegarde-2026-12.sql.zst", 48_000_000)] {
            let p = b.join(k);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![b'x'; n]).unwrap();
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut server = std::process::Command::new("rclone");
        server.args(["serve", "s3", "--config", "/dev/null", "--auth-key", "access,secret", "--addr", &format!("127.0.0.1:{port}")]).arg(&dir);
        let Ok(server) = server.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() else {
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        };
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let vault = Vault::from_key(&[7; 32]);
        let mut a = S3Account::new("sauvegardes");
        a.endpoint = format!("http://127.0.0.1:{port}");
        a.region = "us-east-1".into();
        a.access_key = "access".into();
        a.secret = Some(vault.seal("secret"));
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None);
        crate::theme::apply_style(&ctx, 14.0);
        let s = S3Session::open(a, Some(&vault), &ctx);
        Some(Self { server, dir, ctx, s })
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        for t in self.s.poll() {
            if let Toast::Error(e) = t {
                panic!("{e}");
            }
        }
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), SCREEN)), events, ..Default::default() };
        let s = &mut self.s;
        let mut out = self.ctx.run_ui(raw, |ui| s.show(ui));
        out.textures_delta.clear();
        out
    }

    fn until(&mut self, what: &str, ok: impl Fn(&S3Session) -> bool) {
        let t = Instant::now();
        while !ok(&self.s) {
            assert!(t.elapsed().as_secs() < 10, "{what} : {:?}", self.s.error);
            self.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(10));
        }
        self.frame(Vec::new());
    }

    /// Where a text is drawn.
    fn find(&mut self, text: &str) -> egui::Pos2 {
        fn look(s: &egui::Shape, text: &str) -> Option<egui::Pos2> {
            match s {
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
                egui::Shape::Vec(v) => v.iter().find_map(|s| look(s, text)),
                _ => None,
            }
        }
        let out = self.frame(Vec::new());
        out.shapes.iter().find_map(|s| look(&s.shape, text)).unwrap_or_else(|| panic!("« {text} » n'est pas à l'écran"))
    }

    fn click(&mut self, text: &str, times: usize) {
        let pos = self.find(text);
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        for _ in 0..times {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        }
    }

    fn names(&self) -> Vec<&str> {
        self.s.order.iter().map(|i| name_of(&self.s.rows[*i as usize].key)).collect()
    }
}

#[test]
fn a_page_is_browsed_searched_measured_and_cleaned() {
    let Some(mut p) = Page::open() else { return };
    // The only bucket opens by itself.
    p.until("liste", |s| s.listing.is_none() && s.order.len() == 4);
    assert_eq!(p.names(), ["factures", "img", "lisez-moi.txt", "sauvegarde-2026-12.sql.zst"]);
    p.s.gauge();
    p.until("taille et accès", |s| s.measures.is_empty() && s.access.is_empty());
    assert_eq!(p.s.public.len(), 2, "the files, not the folders");
    assert_eq!(p.s.public["lisez-moi.txt"], Some(Ok(false)));
    p.find("Privé");
    assert_eq!(p.s.sizes["factures/"], Size { objects: 3, bytes: 35_210 });

    p.click("factures", 2);
    p.until("dossier", |s| s.prefix == "factures/" && s.listing.is_none() && s.order.len() == 2);
    p.s.filter = "*.pdf".into();
    p.s.search = Some("*.pdf".into());
    p.s.reload();
    p.until("recherche", |s| s.listing.is_none() && s.order.len() == 2);

    let bucket = p.s.bucket.clone();
    p.s.enter(bucket, String::new());
    p.until("retour", |s| s.listing.is_none() && s.order.len() == 4);
    p.click("lisez-moi.txt", 1);
    p.s.act(Act::Link);
    p.s.link = None;
    p.click("factures", 1);
    p.s.act(Act::Delete);
    p.until("décompte", |s| s.confirm.as_ref().is_some_and(|c| c.counting.is_empty()));
    assert_eq!(p.s.confirm.as_ref().unwrap().known.objects, 3);
    p.click("Supprimer", 1);
    p.until("suppression", |s| s.confirm.is_none() && !s.busy() && s.listing.is_none() && s.order.len() == 3);
    assert!(!p.dir.join("b/factures/2026/b.pdf").exists());

    // Read-only: nothing is written, whatever asks for it.
    p.s.account.read_only = true;
    p.s.start("x".into(), Task::Delete { items: vec![] });
    assert_eq!(p.s.notes.len(), 1);
}
