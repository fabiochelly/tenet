//! Un projet sur un disque lent (SFTP monté par gvfs, partage réseau) : les images de
//! l'application ne doivent pas attendre le disque. Se lance avec `disque_lent.c`, qui
//! ralentit le projet SLOW_ROOT (la commande y est écrite).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::Harness;

#[test]
#[ignore]
fn distant() {
    let Some(root) = std::env::var_os("SLOW_ROOT").map(PathBuf::from) else { return };
    super::isolate(&std::env::temp_dir().join(format!("tenet-distant-{}", std::process::id())));
    let pump = |h: &mut Harness, label: &str, secs: u64| {
        h.act(label);
        let until = Instant::now() + Duration::from_secs(secs);
        let (mut n, mut worst, mut slow) = (0, 0f64, 0);
        while Instant::now() < until {
            let ms = h.frame(Vec::new()).0;
            n += 1;
            worst = worst.max(ms);
            slow += usize::from(ms > 30.0);
            std::thread::sleep(Duration::from_millis(16));
        }
        eprintln!("[distant] {label} : {n} images, {slow} de plus de 30 ms, pire {worst:.0} ms");
    };
    let t = Instant::now();
    let mut h = Harness::new(&root, Some(&root.join("config.inc.php")));
    eprintln!("[distant] lancement : {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    pump(&mut h, "repos", 12);
    h.text("$x = 1;");
    pump(&mut h, "frappe", 4);
    let ctx = h.ctx.clone();
    let t = Instant::now();
    h.app.run(&ctx, crate::commands::Cmd::Save);
    eprintln!("[distant] enregistrer : {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    pump(&mut h, "après enregistrement", 3);
    let t = Instant::now();
    h.open(&root.join("classes/c3.php"));
    eprintln!("[distant] ouvrir : {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    pump(&mut h, "deuxième fichier", 6);
}
