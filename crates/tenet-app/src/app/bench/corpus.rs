//! Le corpus extrême du banc d'essai : un projet git où chaque fichier pousse un cas limite.
//! Engendré à chaque fois (déterministe), dans un dossier temporaire.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub(in crate::app) struct Corpus {
    pub root: PathBuf,
    /// Les fichiers à ouvrir dans l'éditeur (les cas limites du texte).
    pub editor_files: Vec<PathBuf>,
    /// Les autres (images, archives, tableaux…), ouverts par leurs propres vues.
    pub other_files: Vec<PathBuf>,
    pub count: usize,
}

fn write(root: &Path, rel: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
    let p = root.join(rel);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(&p, bytes).unwrap();
    p
}

/// Un générateur pseudo-aléatoire déterministe.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// Une classe PHP de `methods` méthodes qui s'appellent entre elles.
fn php_class(name: &str, methods: usize) -> String {
    let mut s = format!("<?php\n\nnamespace App\\Bench;\n\nclass {name}\n{{\n    private array $items = [];\n\n");
    for i in 0..methods {
        let _ = write!(
            s,
            "    /**\n     * Méthode {i}.\n     */\n    public function method{i}(int $a, string $b = 'x'): int\n    {{\n        $total = $a + strlen($b);\n        foreach ($this->items as $k => $v) {{\n            $total += $k * {i};\n        }}\n        if ($total > {i}) {{\n            return $this->method{}($total, \"needle {i}\");\n        }}\n        return $total;\n    }}\n\n",
            (i + 1) % methods.max(1)
        );
    }
    s.push_str("}\n");
    s
}

/// Du JavaScript lisible, `functions` fonctions.
fn js_source(functions: usize) -> String {
    let mut s = String::new();
    for i in 0..functions {
        let _ = writeln!(s, "export function get_value{i}(list, key) {{\n  const out = list.filter((d, i) => d.id === key && i > {i});\n  return out.map((x) => ({{ ...x, needle: '{i}' }}));\n}}\n");
    }
    s
}

pub(in crate::app) fn build(root: &Path) -> Corpus {
    let _ = std::fs::remove_dir_all(root);
    std::fs::create_dir_all(root).unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut editor = Vec::new();
    let mut other = Vec::new();

    // --- Le texte normal, pour comparer.
    editor.push(write(root, "src/Normal.php", php_class("Normal", 60)));
    editor.push(write(root, "src/app.js", js_source(300)));
    // --- Énorme mais sain : 80 000 lignes de PHP.
    editor.push(write(root, "src/Huge.php", php_class("Huge", 5500)));
    // --- Minifié : 3 Mo sur une ligne, et un bundle de lignes de 40 000 caractères.
    let one_line: String = js_source(9000).replace('\n', "");
    editor.push(write(root, "build/app.min.js", &one_line));
    let bundle: String = js_source(6000).lines().collect::<Vec<_>>().chunks(900).map(|c| c.join("")).collect::<Vec<_>>().join("\n");
    editor.push(write(root, "build/bundle.3a34e8.js", bundle));
    // --- Une ligne de 2 Mo de texte sans espace.
    editor.push(write(root, "data/longline.txt", "x".repeat(2 << 20)));
    // --- Plus gros que les seuils de l'éditeur : 12 Mo de journal.
    let mut log = String::with_capacity(12 << 20);
    let mut n = 0;
    while log.len() < 12 << 20 {
        let _ = writeln!(log, "2026-12-11T10:{:02}:{:02} INFO [worker-{}] request {n} needle took {} ms", n / 60 % 60, n % 60, n % 16, rng.below(900));
        n += 1;
    }
    editor.push(write(root, "logs/huge.log", log));
    // --- JSON : imbriqué sur 5 000 niveaux, et un gros tableau.
    let deep = format!("{}{}", "[{\"a\":".repeat(5000), "1}]".repeat(5000));
    editor.push(write(root, "data/deep.json", deep));
    let mut big = String::from("[\n");
    for i in 0..60_000 {
        let _ = writeln!(big, "  {{\"id\": {i}, \"name\": \"item {i}\", \"needle\": true, \"tags\": [\"a\", \"b\"]}},");
    }
    big.push_str("  {}\n]\n");
    editor.push(write(root, "data/big.json", big));
    // --- Fins de ligne mélangées, tabulations, espaces en fin de ligne.
    editor.push(write(root, "src/mixed_eol.js", "function a() {\r\n\treturn 1;   \r\n}\n\rfunction b() {\r\treturn 2;\n}\r\n".repeat(2000)));
    // --- UTF-8 invalide, octets nuls, binaire déguisé en texte.
    let mut bad = b"valid start\n".to_vec();
    for i in 0..20_000u32 {
        bad.extend_from_slice(&[0xff, 0xfe, 0xc3, 0x28, b'a' + (i % 26) as u8, b'\n']);
    }
    editor.push(write(root, "data/invalid_utf8.txt", bad));
    let nul: Vec<u8> = (0..200_000u32).map(|i| if i % 7 == 0 { 0 } else { b'a' + (i % 26) as u8 }).collect();
    editor.push(write(root, "data/nul.txt", nul));
    let binary: Vec<u8> = (0..1_000_000u32).map(|_| rng.next() as u8).collect();
    editor.push(write(root, "data/random.txt", binary));
    // --- Unicode difficile : zalgo, droite-à-gauche, emoji composés, combinants, largeur
    // double, caractères de contrôle.
    let mut uni = String::new();
    for i in 0..3000 {
        let _ = writeln!(
            uni,
            "{i} Z̴̡̢̛̖̗̘̙̜̝̞̟̠̤̥̦̩̪̫̬̭̮̯̰̱̲̳̹̺̻̼͇͈͉͍͎̀́̂̃̄̅̆̇̈̉̊̋̌̍̎̏̐̑̒̓̔̽̾̿̀́͂̓̈́͆͊͋͌̕̚ͅa̷l̶g̸o עברית ومرحبا 👩‍👩‍👧‍👦🏳️‍🌈🇫🇷 e\u{301}\u{302}\u{303} 日本語テキスト \u{200b}\u{202e}inversé\u{202c} \u{7}\u{1b}[31m needle"
        );
    }
    editor.push(write(root, "docs/unicode.md", uni));
    // --- Beaucoup de lignes vides, et un million de correspondances.
    editor.push(write(root, "data/newlines.txt", "\n".repeat(1_000_000)));
    editor.push(write(root, "data/matches.txt", "needle needle needle needle needle\n".repeat(200_000)));
    // --- Vides.
    editor.push(write(root, "src/empty.php", ""));
    editor.push(write(root, "src/only_bom.js", "\u{feff}"));

    // --- Des milliers de fichiers, et une arborescence profonde.
    for i in 0..20_000 {
        write(root, &format!("many/d{}/file{i}.php", i / 500), format!("<?php\nfunction file{i}() {{ return 'needle {i}'; }}\n"));
    }
    let mut deep_dir = String::from("deep");
    for i in 0..60 {
        let _ = write!(deep_dir, "/level{i}");
    }
    write(root, &format!("{deep_dir}/bottom.php"), php_class("Bottom", 3));
    // --- Noms étranges.
    write(root, "weird/espace et accents é ü ñ.php", php_class("Accents", 2));
    write(root, &format!("weird/{}.txt", "n".repeat(240)), "nom très long\n");
    #[cfg(unix)]
    {
        write(root, "weird/new\nline.txt", "saut de ligne dans le nom\n");
        write(root, "weird/back\\slash.txt", "barre oblique inverse\n");
        // Liens : en boucle, pendant, vers un dossier.
        let _ = std::os::unix::fs::symlink(".", root.join("weird/loop"));
        let _ = std::os::unix::fs::symlink("nowhere/at/all", root.join("weird/dangling"));
        let _ = std::os::unix::fs::symlink("../many", root.join("weird/many_link"));
        // Illisible.
        let locked = write(root, "weird/locked.php", "<?php // illisible\n");
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000));
        let _ = std::fs::create_dir_all(root.join("weird/locked_dir/inner"));
        let _ = std::fs::set_permissions(root.join("weird/locked_dir"), std::fs::Permissions::from_mode(0o000));
    }

    // --- Autres vues : tableau énorme, images (énorme, corrompue), archive de 10 000 entrées.
    let mut csv = String::from("id,name,amount,needle,comment\n");
    for i in 0..300_000 {
        let _ = writeln!(csv, "{i},item {i},{}.{:02},needle,\"virgule, et \"\"guillemets\"\"\"", rng.below(100_000), rng.below(100));
    }
    other.push(write(root, "data/huge.csv", csv));
    let img = image::RgbaImage::from_fn(6000, 6000, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    other.push(write(root, "assets/huge.png", png));
    other.push(write(root, "assets/corrupt.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\xff\xff\0\0\xff\xff\x08\x06garbage"));
    other.push(write(root, "assets/zero.jpg", b""));
    {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        for i in 0..10_000 {
            z.start_file(format!("dir{}/entry{i}.txt", i / 100), zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, b"contenu\n").unwrap();
        }
        z.finish().unwrap();
        other.push(write(root, "assets/many.zip", buf.into_inner()));
    }
    other.push(write(root, "assets/truncated.zip", b"PK\x03\x04\x14\0\0\0\x08\0"));

    // --- Git : un dépôt, un commit, puis de grosses modifications (diff, gouttière, changements).
    let git = |args: &[&str]| {
        let _ = std::process::Command::new("git").args(args).current_dir(root).env("GIT_AUTHOR_NAME", "bench").env("GIT_AUTHOR_EMAIL", "bench@example.invalid").env("GIT_COMMITTER_NAME", "bench").env("GIT_COMMITTER_EMAIL", "bench@example.invalid").output();
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "corpus"]);
    // Après le commit : chaque troisième ligne de Huge.php change, et 2 000 fichiers modifiés.
    let huge = std::fs::read_to_string(root.join("src/Huge.php")).unwrap();
    let changed: String = huge.lines().enumerate().map(|(i, l)| if i % 3 == 0 { format!("{l} // modifié\n") } else { format!("{l}\n") }).collect();
    std::fs::write(root.join("src/Huge.php"), changed).unwrap();
    for i in (0..20_000).step_by(10) {
        let _ = std::fs::write(root.join(format!("many/d{}/file{i}.php", i / 500)), format!("<?php\nfunction file{i}() {{ return 'changed {i}'; }}\n"));
    }

    // --- Navigation : une fonction et une méthode appelées des dizaines de milliers de fois
    // (usages, aller à la déclaration), et des TODO par milliers (panneau TODO).
    write(root, "usages/Helper.php", "<?php\n\nfunction shared_helper($x)\n{\n    return $x;\n}\n\nclass Service\n{\n    public function run(int $n): int\n    {\n        return $n;\n    }\n}\n");
    for i in 0..1500 {
        let mut s = String::from("<?php\n\n");
        for k in 0..20 {
            let _ = writeln!(s, "$v{k} = shared_helper({i}); // TODO revoir {i}.{k}\n$s{k} = (new Service())->run({k});");
        }
        write(root, &format!("usages/u{}/caller{i}.php", i / 100), s);
    }
    let mut todos = String::from("<?php\n");
    for i in 0..50_000 {
        let _ = writeln!(todos, "// TODO tâche {i} FIXME aussi");
    }
    write(root, "usages/todos.php", todos);

    let count = walk_count(root);
    Corpus { root: root.to_path_buf(), editor_files: editor, other_files: other, count }
}

fn walk_count(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => walk_count(&e.path()),
            Ok(t) if t.is_file() => 1,
            _ => 0,
        })
        .sum()
}
