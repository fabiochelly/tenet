//! Scénarios des vues autres que l'éditeur : tableaux et gros fichiers (grille), images et
//! archives, comparaison, historique git et local, résolution de conflits, aperçu Markdown,
//! terminal intégré, client HTTP. Chacun fabrique ses propres fichiers (à côté du corpus, dans
//! le dossier temporaire du banc) : le corpus commun n'est pas touché.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};

use super::corpus::Corpus;
use super::{Harness, Scenario, play};
use crate::app::Tab;
use crate::commands::Cmd;

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> PathBuf {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
    path.to_path_buf()
}

/// Le dossier des fichiers de ces scénarios, à côté du projet du corpus.
fn base(c: &Corpus) -> PathBuf {
    c.root.parent().unwrap_or(&c.root).join("vues")
}

/// Des images jusqu'à ce que `done` soit vrai (au plus `max`) ; pas atteint : noté « jamais
/// calme ». Une image tous les 8 ms.
fn until(h: &mut Harness, max: Duration, mut done: impl FnMut(&mut Harness) -> bool) -> bool {
    let end = Instant::now() + max;
    while Instant::now() < end {
        h.frame(Vec::new());
        if done(h) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let a = h.action.clone();
    h.report.unsettled.push(a);
    false
}

/// Ouvre `path`, attend le calme, parcourt (molette, pages, fin, début), ferme.
fn browse(h: &mut Harness, path: &Path, label: &str) {
    h.act(&format!("ouvrir {label}"));
    h.open(path);
    h.settle(Duration::from_secs(20));
    let p = h.editor_point();
    h.move_to(p);
    h.act(&format!("molette {label}"));
    h.wheel(-40);
    h.act(&format!("pages {label}"));
    h.keys(Key::PageDown, Modifiers::NONE, 10);
    h.act(&format!("fin {label}"));
    h.key(Key::End, Modifiers::COMMAND);
    h.key(Key::ArrowDown, Modifiers::COMMAND);
    h.settle(Duration::from_secs(10));
    h.act(&format!("début {label}"));
    h.key(Key::Home, Modifiers::COMMAND);
    h.key(Key::ArrowUp, Modifiers::COMMAND);
    h.settle(Duration::from_secs(10));
}

fn close(h: &mut Harness) {
    h.act("fermer");
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::W, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
}

// ---------------------------------------------------------------- tableaux et gros fichiers

fn sheet_files(c: &Corpus) -> Vec<(PathBuf, &'static str)> {
    let dir = base(c).join("sheet");
    let mut out = Vec::new();
    // Plus gros que `sheet::BIG_FILE` : du texte brut lu par le moteur.
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("huge40.log");
    if !big.exists() {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&big).unwrap());
        let mut n = 0u64;
        let mut size = 0u64;
        while size < 40 << 20 {
            let line = format!("2026-12-11T10:{:02}:{:02} INFO [worker-{}] request {n} needle took {} ms\n", n / 60 % 60, n % 60, n % 16, n * 7919 % 900);
            size += line.len() as u64;
            f.write_all(line.as_bytes()).unwrap();
            n += 1;
        }
    }
    out.push((big, "huge40.log"));
    // Une cellule d'un million de caractères.
    let mut cell = String::from("id,blob,after\n1,\"");
    cell.push_str(&"abcdefghij".repeat(100_000));
    cell.push_str("\",x\n2,court,y\n");
    for i in 3..2000 {
        let _ = writeln!(cell, "{i},ligne {i},z");
    }
    out.push((write(&dir.join("bigcell.csv"), cell), "bigcell.csv"));
    // Lignes de longueurs diverses, guillemets non fermés.
    let mut ragged = String::from("a,b,c\n");
    for i in 0..50_000 {
        match i % 7 {
            0 => ragged.push_str("1\n"),
            1 => ragged.push_str("1,2,3,4,5,6,7,8,9,10,11,12\n"),
            2 => ragged.push_str("\"non fermé,2,3\n"),
            3 => ragged.push_str("x,\"a\"\"b,c\n"),
            4 => ragged.push_str(",,,,,,,,\n"),
            5 => ragged.push_str("\"\"\"\",\"\n\n\",z\n"),
            _ => {
                let _ = writeln!(ragged, "{i},{},\u{202e}droite", "é".repeat(i % 50));
            }
        }
    }
    ragged.push_str("\"le fichier finit dans une cellule ouverte");
    out.push((write(&dir.join("ragged.csv"), ragged), "ragged.csv"));
    out
}

fn sheet_mut(h: &mut Harness) -> Option<&mut crate::sheet::Sheet> {
    match h.app.tabs.get_mut(h.app.active) {
        Some(Tab::Sheet(s)) => Some(s),
        _ => None,
    }
}

fn sheet_walk(h: &mut Harness, path: &Path, label: &str) {
    browse(h, path, label);
    let p = h.editor_point();
    h.act(&format!("cliquer {label}"));
    h.click(p);
    h.act(&format!("flèches {label}"));
    h.keys(Key::ArrowRight, Modifiers::NONE, 3);
    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
    h.act(&format!("modifier une cellule {label}"));
    h.key(Key::F2, Modifiers::NONE);
    h.text("tenet");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    // La deuxième cellule de la première ligne (bigcell.csv : un million de caractères).
    h.act(&format!("éditer la grosse cellule {label}"));
    h.key(Key::Home, Modifiers::COMMAND);
    h.key(Key::ArrowRight, Modifiers::NONE);
    h.key(Key::F2, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.key(Key::End, Modifiers::NONE);
    h.text("z");
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.act(&format!("tout sélectionner {label}"));
    h.key(Key::A, Modifiers::COMMAND);
    h.settle(Duration::from_secs(10));
    h.act(&format!("colonne entière {label}"));
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::ArrowUp, Modifiers::COMMAND);
    h.key(Key::ArrowDown, Modifiers::COMMAND | Modifiers::SHIFT);
    h.settle(Duration::from_secs(10));
    h.act(&format!("copier la colonne {label}"));
    h.frame(vec![egui::Event::Copy]);
    h.settle(Duration::from_secs(15));
    h.act(&format!("chercher {label}"));
    h.key(Key::Escape, Modifiers::NONE);
    h.key(Key::F, Modifiers::COMMAND);
    h.text("needle 29999");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(15));
    h.key(Key::F3, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.key(Key::Escape, Modifiers::NONE);
    h.act(&format!("trier {label}"));
    let ctx = h.ctx.clone();
    if let Some(s) = sheet_mut(h) {
        s.tab.sort = vec![tenet_grid_engine::view::SortKey { col: 1, desc: true }];
        s.tab.refresh(&ctx);
    }
    h.settle(Duration::from_secs(30));
    h.act(&format!("filtrer {label}"));
    if let Some(s) = sheet_mut(h) {
        s.tab.filter.global = "99".into();
        s.tab.refresh(&ctx);
    }
    h.settle(Duration::from_secs(30));
    h.act(&format!("défiler trié {label}"));
    h.wheel(-30);
    h.key(Key::ArrowDown, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
    h.act(&format!("annuler {label}"));
    h.keys(Key::Z, Modifiers::COMMAND, 2);
    h.settle(Duration::from_secs(10));
    // Ne pas laisser de fichier modifié : la fermeture demanderait.
    h.act("fermer");
    if let Some(Tab::Sheet(_)) = h.app.tabs.get(h.app.active) {
        let i = h.app.active;
        h.app.tabs.remove(i);
        h.app.active = h.app.active.min(h.app.tabs.len().saturating_sub(1));
    }
    h.settle(Duration::from_secs(5));
}

// ---------------------------------------------------------------- images et archives

/// Le CRC-32 d'un bloc PNG.
fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// Un PNG valide qui annonce `w`×`h` en RGBA, avec `zeros` octets nuls compressés.
fn png_bomb(w: u32, h: u32, zeros: usize) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    let block = vec![0u8; 1 << 20];
    for _ in 0..zeros / block.len() {
        z.write_all(&block).unwrap();
    }
    png_chunk(&mut out, b"IDAT", &z.finish().unwrap());
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn media_files(c: &Corpus) -> Vec<(PathBuf, &'static str)> {
    let dir = base(c).join("media");
    let mut out = Vec::new();
    out.push((c.root.join("assets/huge.png"), "huge.png"));
    out.push((write(&dir.join("bomb.png"), png_bomb(60_000, 60_000, 64 << 20)), "bomb.png"));
    out.push((write(&dir.join("bomb_mid.png"), png_bomb(15_000, 15_000, 16 << 20)), "bomb_mid.png"));
    let huge = std::fs::read(c.root.join("assets/huge.png")).unwrap_or_default();
    out.push((write(&dir.join("truncated.png"), &huge[..huge.len() / 3]), "truncated.png"));
    out.push((write(&dir.join("zero.png"), b""), "zero.png"));
    out.push((write(&dir.join("garbage.jpg"), (0..100_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<_>>()), "garbage.jpg"));
    // Un GIF animé de 5 000 images.
    let gif = dir.join("anim.gif");
    if !gif.exists() {
        let mut buf = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new_with_speed(&mut buf, 30);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for i in 0..5000u32 {
                let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([(i % 256) as u8, 0, 0, 255]));
                enc.encode_frame(image::Frame::new(img)).unwrap();
            }
        }
        write(&gif, buf);
    }
    out.push((gif, "anim.gif"));
    // Une archive de 100 000 entrées.
    let big = dir.join("many100k.zip");
    if !big.exists() {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for i in 0..100_000 {
            z.start_file(format!("d{}/sous/entry{i}.txt", i / 1000), opt).unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
        write(&big, buf.into_inner());
    }
    out.push((big, "many100k.zip"));
    // Des noms absurdes, et des tailles annoncées démesurées.
    {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let names = [
            "n".repeat(60_000),
            "a/".repeat(5_000) + "fond.txt",
            "saut\nde\nligne\r\t.txt".to_string(),
            "\u{202e}txt.exe".to_string(),
            "Z̴̡̢̛̖̗̘̙̜̝̞̟̠̤̥̦̩̪̫̬̭̮̯̰̱̲̳̹̺̻̼͇͈͉͍͎̀́̂̃̄̅̆̇̈̉̊̋̌̍̎̏̐̑̒̓̔̽̾̿̀́͂̓̈́͆͊͋͌̕̚ͅ".repeat(200),
            "../../../../etc/passwd".to_string(),
            "/absolu".to_string(),
            "\u{0}nul".to_string(),
            "👩‍👩‍👧‍👦".repeat(3000),
        ];
        for n in &names {
            if z.start_file(n.as_str(), opt).is_ok() {
                z.write_all(b"contenu").unwrap();
            }
        }
        for i in 0..200 {
            z.start_file(format!("gros{i}.bin"), opt).unwrap();
            z.write_all(b"y").unwrap();
        }
        z.finish().unwrap();
        let mut bytes = buf.into_inner();
        // Les tailles décompressées du répertoire central : près de 4 Gio chacune.
        let mut i = 0;
        while i + 46 <= bytes.len() {
            if bytes[i..i + 4] == *b"PK\x01\x02" {
                bytes[i + 24..i + 28].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
                i += 46;
            } else {
                i += 1;
            }
        }
        out.push((write(&dir.join("absurd.zip"), bytes), "absurd.zip"));
    }
    // Un répertoire central qui annonce 65 535 entrées, et rien derrière.
    let mut eocd = b"PK\x05\x06\0\0\0\0\xff\xff\xff\xff".to_vec();
    eocd.extend_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    eocd.extend_from_slice(&0u32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    out.push((write(&dir.join("lying.zip"), eocd), "lying.zip"));
    out.push((c.root.join("assets/truncated.zip"), "truncated.zip"));
    out
}

fn media_walk(h: &mut Harness, path: &Path, label: &str) {
    h.act(&format!("ouvrir {label}"));
    h.open(path);
    h.settle(Duration::from_secs(30));
    let p = h.editor_point();
    h.move_to(p);
    h.act(&format!("zoomer {label}"));
    h.wheel(15);
    h.act(&format!("dézoomer {label}"));
    h.wheel(-25);
    h.act(&format!("glisser {label}"));
    let b = |pressed, pos| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    h.frame(vec![b(true, p)]);
    for k in 0..20 {
        h.move_to(p + egui::vec2(k as f32 * 7.0, k as f32 * 3.0));
    }
    let q = p + egui::vec2(140.0, 60.0);
    h.frame(vec![b(false, q)]);
    h.act(&format!("double-clic {label}"));
    h.move_to(p);
    h.click(p);
    h.click(p);
    h.settle(Duration::from_secs(5));
    // Une archive : filtrer.
    if path.extension().is_some_and(|e| e == "zip") {
        h.act(&format!("filtrer {label}"));
        h.click(egui::pos2(h.editor_point().x - 300.0, 95.0));
        if let Some(Tab::Media(m)) = h.app.tabs.get_mut(h.app.active) {
            m.set_filter("entry9");
        }
        h.frame(Vec::new());
        h.wheel(-30);
        h.keys(Key::PageDown, Modifiers::NONE, 5);
        h.settle(Duration::from_secs(5));
        h.act(&format!("défiler {label}"));
        if let Some(Tab::Media(m)) = h.app.tabs.get_mut(h.app.active) {
            m.set_filter("");
        }
        h.wheel(-60);
        h.settle(Duration::from_secs(5));
    }
    close(h);
}

// ---------------------------------------------------------------- git, historique, conflits

/// Un dépôt de 20 000 commits (git fast-import), avec Huge.php (80 000 lignes, un tiers modifié
/// ensuite), un fichier minifié de 3 Mo sur une ligne (modifié), un fichier de conflits.
fn git_repo(c: &Corpus) -> PathBuf {
    let repo = base(c).join("git");
    if repo.join(".git").exists() {
        return repo;
    }
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str], input: Option<&[u8]>| {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args).current_dir(&repo).env("GIT_AUTHOR_NAME", "bench").env("GIT_AUTHOR_EMAIL", "bench@example.invalid").env("GIT_COMMITTER_NAME", "bench").env("GIT_COMMITTER_EMAIL", "bench@example.invalid");
        cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let mut child = cmd.spawn().unwrap();
        if let Some(i) = input {
            child.stdin.take().unwrap().write_all(i).unwrap();
        }
        drop(child.stdin.take());
        child.wait().unwrap();
    };
    git(&["init", "-q", "-b", "main"], None);
    let huge = std::fs::read_to_string(c.root.join("src/Huge.php")).unwrap_or_default();
    let huge: String = huge.lines().map(|l| l.strip_suffix(" // modifié").unwrap_or(l)).map(|l| format!("{l}\n")).collect();
    let min = std::fs::read(c.root.join("build/app.min.js")).unwrap_or_default();
    let mut s: Vec<u8> = Vec::new();
    let blob = |s: &mut Vec<u8>, mark: u32, data: &[u8]| {
        let _ = write!(s, "blob\nmark :{mark}\ndata {}\n", data.len());
        s.extend_from_slice(data);
        s.push(b'\n');
    };
    blob(&mut s, 1, huge.as_bytes());
    blob(&mut s, 2, &min);
    for i in 0..20_000u32 {
        let msg = format!("commit {i} : {}", "un message un peu long ".repeat((i % 5) as usize + 1));
        let _ = write!(s, "commit refs/heads/main\ncommitter bench <bench@example.invalid> {} +0000\ndata {}\n{msg}\n", 1_700_000_000 + i as u64 * 60, msg.len());
        if i == 0 {
            s.extend_from_slice(b"M 100644 :1 src/Huge.php\nM 100644 :2 build/app.min.js\n");
        }
        let content = format!("compteur {i}\n");
        let _ = write!(s, "M 100644 inline counter.txt\ndata {}\n{content}\n", content.len());
    }
    git(&["fast-import", "--quiet"], Some(&s));
    git(&["checkout", "-q", "-f", "main"], None);
    // Les modifications de la copie de travail.
    let changed: String = huge.lines().enumerate().map(|(i, l)| if i % 3 == 0 { format!("{l} // modifié\n") } else { format!("{l}\n") }).collect();
    write(&repo.join("src/Huge.php"), changed);
    let mut min2 = min.clone();
    let mid = min2.len() / 2;
    min2[mid] = b'#';
    min2.extend_from_slice(b"console.log('fin');");
    write(&repo.join("build/app.min.js"), min2);
    // 4 000 conflits.
    let mut conflicts = String::new();
    for i in 0..4000 {
        let _ = write!(conflicts, "ligne commune {i}\n<<<<<<< HEAD\nà nous {i}\nencore {i}\n=======\nà eux {i}\n>>>>>>> branche\n");
    }
    write(&repo.join("conflicts.txt"), conflicts);
    repo
}

// ---------------------------------------------------------------- Markdown

fn md_files(c: &Corpus) -> Vec<(PathBuf, &'static str)> {
    let dir = base(c).join("md");
    let mut out = Vec::new();
    let mut big = String::new();
    for i in 0..20_000 {
        let _ = write!(big, "## Titre {i}\n\nUn paragraphe avec **gras**, *italique*, `code` et un [lien {i}](https://example.invalid/{i}) [local](other.md#t{i}).\n\n- élément\n  - sous-élément\n\n");
    }
    out.push((write(&dir.join("big.md"), big), "big.md"));
    out.push((write(&dir.join("nested_lists.md"), (0..5000).map(|i| format!("{}- niveau {i}\n", "  ".repeat(i))).collect::<String>()), "nested_lists.md"));
    out.push((write(&dir.join("nested_quotes.md"), format!("{} citation\n", ">".repeat(5000))), "nested_quotes.md"));
    out.push((write(&dir.join("nested_quotes_lines.md"), (0..5000).map(|i| format!("{} niveau {i}\n", ">".repeat(i + 1))).collect::<String>()), "nested_quotes_lines.md"));
    let mut table = String::from("|");
    for k in 0..30 {
        let _ = write!(table, " col{k} |");
    }
    table.push_str("\n|");
    table.push_str(&"---|".repeat(30));
    table.push('\n');
    for i in 0..20_000 {
        table.push('|');
        for k in 0..30 {
            let _ = write!(table, " {i}.{k} |");
        }
        table.push('\n');
    }
    out.push((write(&dir.join("table.md"), table), "table.md"));
    let mut links = String::new();
    for i in 0..30_000 {
        let _ = write!(links, "[l{i}](#a{i}) ");
    }
    links.push_str("\n\n");
    let data = "A".repeat(3 << 20);
    let _ = writeln!(links, "![inline](data:image/png;base64,{data})\n");
    for i in 0..200 {
        let _ = writeln!(links, "![grande {i}](../../projet/assets/huge.png) ![absente](nowhere{i}.png) ![bombe](../media/bomb.png)\n");
    }
    out.push((write(&dir.join("links.md"), links), "links.md"));
    out.push((write(&dir.join("emphasis.md"), "*a **b _c `d ".repeat(50_000)), "emphasis.md"));
    out.push((write(&dir.join("fence.md"), format!("```rust\n{}", "fn x() { let a = [1, 2, 3]; }\n".repeat(60_000))), "fence.md"));
    out
}

// ---------------------------------------------------------------- terminal

fn term_text(h: &Harness) -> String {
    h.app.terminals.get(h.app.term_active).map(|t| t.screen_text()).unwrap_or_default()
}

/// Tape une commande dans le terminal actif, puis des images jusqu'à `sentinel` à l'écran.
fn term_run(h: &mut Harness, label: &str, command: &str, sentinel: &str, max: Duration) {
    h.act(label);
    h.text(command);
    h.key(Key::Enter, Modifiers::NONE);
    until(h, max, |h| term_text(h).contains(sentinel));
    h.settle(Duration::from_secs(5));
}

/// Met SHELL le temps de `f` (le banc tourne seul : --test-threads=1).
fn with_shell<R>(shell: &str, f: impl FnOnce() -> R) -> R {
    let old = std::env::var_os("SHELL");
    // SAFETY : un seul fil de test, et les fils de l'application ne lisent pas SHELL.
    unsafe { std::env::set_var("SHELL", shell) };
    let r = f();
    match old {
        // SAFETY : idem.
        Some(o) => unsafe { std::env::set_var("SHELL", o) },
        None => unsafe { std::env::remove_var("SHELL") },
    }
    r
}

// ---------------------------------------------------------------- scénarios

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "vues_tableur",
            run: |c| {
                let files = sheet_files(c);
                let csv = c.root.join("data/huge.csv");
                play("vues_tableur", &c.root, None, |h| {
                    sheet_walk(h, &csv, "huge.csv");
                    for (f, label) in &files {
                        sheet_walk(h, f, label);
                    }
                })
            },
        },
        Scenario {
            name: "vues_media",
            run: |c| {
                let files = media_files(c);
                play("vues_media", &c.root, None, |h| {
                    for (f, label) in &files {
                        media_walk(h, f, label);
                    }
                })
            },
        },
        Scenario {
            name: "vues_git",
            run: |c| {
                let repo = git_repo(c);
                play("vues_git", &repo, None, |h| {
                    let huge = repo.join("src/Huge.php");
                    h.act("ouvrir Huge.php");
                    h.open(&huge);
                    h.settle(Duration::from_secs(20));
                    h.act("diff Huge.php");
                    h.cmd(Cmd::DiffHead);
                    h.settle(Duration::from_secs(20));
                    let p = h.editor_point();
                    h.move_to(p);
                    h.act("diff Huge.php molette");
                    h.wheel(-40);
                    h.act("diff Huge.php blocs suivants");
                    h.keys(Key::F7, Modifiers::NONE, 20);
                    h.keys(Key::PageDown, Modifiers::NONE, 10);
                    h.key(Key::End, Modifiers::COMMAND);
                    h.settle(Duration::from_secs(5));
                    close(h);
                    h.act("ouvrir app.min.js");
                    h.open(&repo.join("build/app.min.js"));
                    h.settle(Duration::from_secs(20));
                    h.act("diff app.min.js");
                    h.cmd(Cmd::DiffHead);
                    h.settle(Duration::from_secs(20));
                    h.move_to(p);
                    h.act("diff app.min.js molette");
                    h.wheel(-10);
                    h.frame(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(-50.0, 0.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::SHIFT }]);
                    h.settle(Duration::from_secs(5));
                    close(h);
                    h.act("journal git");
                    h.cmd(Cmd::GitLog);
                    h.settle(Duration::from_secs(30));
                    h.move_to(p);
                    h.act("journal git parcourir");
                    h.wheel(-60);
                    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
                    h.keys(Key::PageDown, Modifiers::NONE, 20);
                    h.key(Key::End, Modifiers::NONE);
                    h.settle(Duration::from_secs(10));
                    h.act("journal git sélection");
                    h.click(p);
                    h.settle(Duration::from_secs(10));
                    close(h);
                    h.act("historique de Huge.php");
                    h.cmd(Cmd::FileHistory);
                    h.settle(Duration::from_secs(30));
                    close(h);
                    h.act("annotations Huge.php");
                    h.cmd(Cmd::ToggleBlame);
                    h.settle(Duration::from_secs(30));
                    h.wheel(-30);
                    h.settle(Duration::from_secs(5));
                    h.cmd(Cmd::ToggleBlame);
                    h.act("fermer");
                    h.key(Key::W, Modifiers::COMMAND);
                    h.settle(Duration::from_secs(5));
                    // Historique local : 60 versions d'un fichier de 1,9 Mo.
                    let local = repo.join("local.txt");
                    let line = "une ligne de texte assez ordinaire pour l'historique local\n";
                    let body = line.repeat((1_900_000) / line.len());
                    write(&local, &body);
                    for v in 0..60 {
                        crate::history::record(&local, format!("{body}version {v}\n"));
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    let t0 = Instant::now();
                    while crate::history::versions(&local).len() < 60 && t0.elapsed() < Duration::from_secs(30) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    h.act("ouvrir local.txt");
                    h.open(&local);
                    h.settle(Duration::from_secs(20));
                    h.act("historique local");
                    h.cmd(Cmd::LocalHistory);
                    h.settle(Duration::from_secs(30));
                    h.move_to(p);
                    h.act("historique local parcourir");
                    h.keys(Key::ArrowDown, Modifiers::NONE, 20);
                    h.wheel(-30);
                    h.settle(Duration::from_secs(10));
                    close(h);
                    close(h);
                    h.act("conflits");
                    h.app.open_merge(&repo.join("conflicts.txt"));
                    h.frame(Vec::new());
                    h.settle(Duration::from_secs(20));
                    h.move_to(p);
                    h.act("conflits parcourir");
                    h.wheel(-40);
                    h.keys(Key::PageDown, Modifiers::NONE, 10);
                    h.key(Key::End, Modifiers::COMMAND);
                    h.settle(Duration::from_secs(5));
                    close(h);
                })
            },
        },
        Scenario {
            name: "vues_markdown",
            run: |c| {
                let files = md_files(c);
                // Les images référencées.
                let _ = media_files(c);
                play("vues_markdown", &c.root, None, |h| {
                    for (f, label) in &files {
                        h.act(&format!("ouvrir {label}"));
                        h.open(f);
                        h.settle(Duration::from_secs(20));
                        h.act(&format!("aperçu partagé {label}"));
                        h.cmd(Cmd::MarkdownPreview);
                        h.settle(Duration::from_secs(20));
                        h.act(&format!("frappe partagé {label}"));
                        h.text("x");
                        h.settle(Duration::from_secs(10));
                        h.act(&format!("aperçu seul {label}"));
                        h.cmd(Cmd::MarkdownPreview);
                        h.settle(Duration::from_secs(20));
                        let p = h.editor_point();
                        h.move_to(p);
                        h.act(&format!("aperçu molette {label}"));
                        h.wheel(-40);
                        h.act(&format!("aperçu pages {label}"));
                        h.keys(Key::PageDown, Modifiers::NONE, 10);
                        h.key(Key::End, Modifiers::NONE);
                        h.settle(Duration::from_secs(10));
                        h.key(Key::Home, Modifiers::NONE);
                        h.settle(Duration::from_secs(10));
                        h.cmd(Cmd::MarkdownPreview);
                        h.act("fermer");
                        h.keys(Key::Z, Modifiers::COMMAND, 2);
                        h.key(Key::W, Modifiers::COMMAND);
                        h.settle(Duration::from_secs(5));
                        // Fermeture refusée (modifié) : l'onglet est retiré.
                        if let Some(Tab::Editor(_)) = h.app.tabs.get(h.app.active) {
                            let i = h.app.active;
                            h.app.tabs.remove(i);
                            h.app.active = h.app.active.min(h.app.tabs.len().saturating_sub(1));
                            h.app.overlay = crate::app::Overlay::None;
                        }
                        h.settle(Duration::from_secs(5));
                    }
                })
            },
        },
        Scenario {
            name: "vues_terminal",
            run: |c| {
                let log = c.root.join("logs/huge.log");
                with_shell("/bin/bash", || {
                    play("vues_terminal", &c.root, None, |h| {
                        h.act("ouvrir le terminal");
                        h.cmd(Cmd::Terminal);
                        until(h, Duration::from_secs(10), |h| term_text(h).contains('$'));
                        h.settle(Duration::from_secs(5));
                        term_run(h, "seq 5 millions", "seq 1 5000000; echo FIN-$((1+1))", "FIN-2", Duration::from_secs(90));
                        term_run(h, "cat 12 Mo", &format!("cat '{}'; echo FIN-$((2+2))", log.display()), "FIN-4", Duration::from_secs(90));
                        term_run(h, "yes", "yes | head -c 60000000; echo FIN-$((3+3))", "FIN-6", Duration::from_secs(90));
                        term_run(h, "ligne de 5 Mo", "head -c 5000000 /dev/zero | tr '\\0' x; echo; echo FIN-$((4+4))", "FIN-8", Duration::from_secs(90));
                        term_run(h, "binaire", "head -c 3000000 /dev/urandom; echo; reset >/dev/null 2>&1; stty sane; echo FIN-$((5+5))", "FIN-10", Duration::from_secs(90));
                        term_run(h, "titre géant", "printf '\\033]0;%s\\007' \"$(head -c 1000000 /dev/zero | tr '\\0' t)\"; echo FIN-$((6+6))", "FIN-12", Duration::from_secs(30));
                        let p = h.editor_point();
                        h.act("terminal historique");
                        h.move_to(egui::pos2(p.x, 800.0));
                        h.wheel(200);
                        h.keys(Key::PageUp, Modifiers::SHIFT, 50);
                        h.wheel(-400);
                        h.settle(Duration::from_secs(5));
                        h.act("inonder puis défiler");
                        h.text("seq 1 3000000; echo FIN-$((7+7))");
                        h.key(Key::Enter, Modifiers::NONE);
                        for _ in 0..60 {
                            h.wheel(3);
                        }
                        until(h, Duration::from_secs(90), |h| {
                            h.app.terminals[h.app.term_active].scroll_to_bottom();
                            term_text(h).contains("FIN-14")
                        });
                        // Beaucoup de terminaux, chacun qui écrit.
                        h.act("20 terminaux");
                        let ctx = h.ctx.clone();
                        for _ in 0..20 {
                            h.app.new_terminal(&ctx, Some("seq 1 200000"));
                            h.frame(Vec::new());
                        }
                        h.settle(Duration::from_secs(30));
                        h.act("fermer les terminaux");
                        while h.app.terminals.len() > 1 {
                            h.app.terminals.pop();
                            h.frame(Vec::new());
                        }
                        h.app.term_active = 0;
                        h.settle(Duration::from_secs(5));
                        h.act("programme qui sort tout de suite");
                        with_shell("/bin/true", || h.app.new_terminal(&ctx, None));
                        h.settle(Duration::from_secs(5));
                        h.act("shell introuvable");
                        with_shell("/nonexistent/shell-tenet", || h.app.new_terminal(&ctx, None));
                        h.settle(Duration::from_secs(5));
                        h.act("terminal : sortie par exit");
                        h.app.term_active = 0;
                        h.app.term_focus_request = true;
                        h.frame(Vec::new());
                        h.text("exit");
                        h.key(Key::Enter, Modifiers::NONE);
                        h.settle(Duration::from_secs(5));
                    })
                })
            },
        },
        Scenario {
            name: "vues_http",
            run: |c| {
                let dir = base(c).join("http");
                // Un serveur local qui répond 40 Mo de JSON, puis 200 Mo de texte, puis rien.
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                std::thread::spawn(move || {
                    for (n, stream) in listener.incoming().enumerate() {
                        let Ok(mut s) = stream else { continue };
                        let mut buf = [0u8; 4096];
                        let _ = std::io::Read::read(&mut s, &mut buf);
                        let req = String::from_utf8_lossy(&buf);
                        let body: Vec<u8> = if req.contains("/json") {
                            let mut j = String::from("[");
                            for i in 0..400_000 {
                                let _ = write!(j, "{{\"id\":{i},\"name\":\"élément {i}\",\"tags\":[\"a\",\"b\"]}},");
                            }
                            j.push_str("{}]");
                            j.into_bytes()
                        } else if req.contains("/line") {
                            vec![b'x'; 30 << 20]
                        } else {
                            b"x\n".repeat(100 << 20)
                        };
                        let ct = if req.contains("/json") { "application/json" } else { "text/plain" };
                        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = s.write_all(&body);
                        let _ = n;
                    }
                });
                let file = write(&dir.join("req.http"), format!("GET http://127.0.0.1:{port}/json\n\n###\n\nGET http://127.0.0.1:{port}/line\n\n###\n\nGET http://127.0.0.1:{port}/lines\n"));
                play("vues_http", &c.root, None, |h| {
                    h.act("ouvrir req.http");
                    h.open(&file);
                    h.settle(Duration::from_secs(10));
                    for (k, label) in [(0usize, "json 40 Mo"), (4, "ligne 30 Mo"), (8, "200 Mo de lignes")] {
                        h.act(&format!("requête {label}"));
                        if let Some(Tab::Editor(t)) = h.app.tabs.get_mut(h.app.active) {
                            let at = t.doc.rope.line_to_char(k);
                            t.doc.set_cursor(at, false);
                        }
                        h.cmd(Cmd::HttpRun);
                        let t0 = Instant::now();
                        until(h, Duration::from_secs(60), |h| !h.app.http.busy() && t0.elapsed() > Duration::from_millis(300));
                        h.settle(Duration::from_secs(10));
                        let p = h.editor_point();
                        h.act(&format!("réponse molette {label}"));
                        h.move_to(egui::pos2(p.x + 300.0, p.y));
                        h.wheel(-50);
                        h.keys(Key::PageDown, Modifiers::NONE, 5);
                        h.settle(Duration::from_secs(5));
                    }
                })
            },
        },
    ]
}
