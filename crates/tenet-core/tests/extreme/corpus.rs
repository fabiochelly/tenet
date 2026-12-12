//! Le corpus « extrême » : des générateurs déterministes (rien de géant n'est commité) de
//! fichiers, de code et de projets capables de faire planter ou ralentir l'éditeur.
//!
//! Ce fichier ne dépend que de `std` : il est inclus (`#[path]`) par les tests de tenet-core
//! (`tests/extreme.rs`), par le générateur en ligne de commande
//! (`cargo run -p tenet-core --example gen_extreme -- DOSSIER`) et par le banc de l'application
//! (`tenet-app/src/app/bench/corpus.rs`).
//!
//! Deux échelles : rapide (par défaut, quelques dizaines de Mo en tout, pour les tests) et lourde
//! (`TENET_EXTREME_HEAVY=1` : fichiers de centaines de Mo, ligne de 50 Mo, un million de fichiers).

#![allow(dead_code)]

use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// L'échelle du corpus.
#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub heavy: bool,
}

impl Scale {
    pub fn from_env() -> Self {
        Self { heavy: std::env::var("TENET_EXTREME_HEAVY").is_ok_and(|v| v != "0" && !v.is_empty()) }
    }
    /// `quick` en mode rapide, `heavy` en mode lourd.
    pub fn pick(self, quick: usize, heavy: usize) -> usize {
        if self.heavy { heavy } else { quick }
    }
}

/// Un générateur pseudo-aléatoire déterministe (xorshift).
#[derive(Clone)]
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

type Gen = Box<dyn Fn(&mut dyn Write) -> io::Result<()> + Send + Sync>;

/// Un fichier du corpus : un nom de cas, un chemin relatif (l'extension choisit le langage) et
/// de quoi écrire son contenu (en flux : les gros cas ne tiennent pas en mémoire deux fois).
pub struct FileCase {
    pub name: String,
    pub rel: String,
    /// Taille approximative, pour l'information et les limites.
    pub approx: usize,
    pub make: Gen,
}

impl FileCase {
    pub fn write_to(&self, root: &Path) -> io::Result<PathBuf> {
        let p = root.join(&self.rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut w = io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&p)?);
        (self.make)(&mut w)?;
        w.flush()?;
        Ok(p)
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.approx);
        (self.make)(&mut v).unwrap();
        v
    }
}

fn case(v: &mut Vec<FileCase>, name: &str, rel: &str, approx: usize, make: impl Fn(&mut dyn Write) -> io::Result<()> + Send + Sync + 'static) {
    v.push(FileCase { name: name.into(), rel: rel.into(), approx, make: Box::new(make) });
}

fn bytes(v: &mut Vec<FileCase>, name: &str, rel: &str, data: impl Into<Vec<u8>>) {
    let data: Vec<u8> = data.into();
    let n = data.len();
    case(v, name, rel, n, move |w| w.write_all(&data));
}

/// `count` fois `unit`, en flux.
fn repeat(w: &mut dyn Write, unit: &[u8], count: usize) -> io::Result<()> {
    let block: Vec<u8> = unit.repeat((1 << 16) / unit.len().max(1) + 1);
    let per = block.len() / unit.len().max(1);
    let mut left = count;
    while left > 0 {
        let k = left.min(per);
        w.write_all(&block[..k * unit.len()])?;
        left -= k;
    }
    Ok(())
}

fn nest(open: &str, inner: &str, close: &str, n: usize) -> String {
    format!("{}{inner}{}", open.repeat(n), close.repeat(n))
}

fn utf16(s: &str, le: bool, bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if bom {
        out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
    }
    for u in s.encode_utf16() {
        out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
    }
    out
}

/// Une classe PHP saine de `methods` méthodes.
pub fn php_class(ns: &str, name: &str, extends: Option<&str>, methods: usize) -> String {
    let mut s = format!("<?php\n\nnamespace {ns};\n\nclass {name}{}\n{{\n", extends.map(|e| format!(" extends {e}")).unwrap_or_default());
    for i in 0..methods {
        let _ = write!(s, "    public function m{i}(int $a): int\n    {{\n        return $this->m{}($a + {i});\n    }}\n\n", (i + 1) % methods.max(1));
    }
    s.push_str("}\n");
    s
}

/// Les fichiers extrêmes (contenu) : encodages, lignes, Unicode, code pathologique, formats.
pub fn file_cases(scale: Scale) -> Vec<FileCase> {
    let mut v = Vec::new();
    let deep = scale.pick(10_000, 100_000);

    // ------------------------------------------------------------------ vides et encodages
    bytes(&mut v, "vide", "enc/empty.php", "");
    bytes(&mut v, "BOM UTF-8 seul", "enc/bom_only.py", "\u{feff}");
    bytes(&mut v, "BOM UTF-8 puis code", "enc/bom.php", "\u{feff}<?php\necho 'é';\n");
    bytes(&mut v, "BOM UTF-16 LE seul", "enc/bom16_only.txt", vec![0xFF, 0xFE]);
    let sample = "<?php\n// Résumé : façade naïve — 日本語 😀\nfunction f($a) { return \"é$a\"; }\n".repeat(2000);
    bytes(&mut v, "UTF-16 LE avec BOM", "enc/utf16le_bom.php", utf16(&sample, true, true));
    bytes(&mut v, "UTF-16 BE avec BOM", "enc/utf16be_bom.php", utf16(&sample, false, true));
    bytes(&mut v, "UTF-16 LE sans BOM", "enc/utf16le.php", utf16(&sample, true, false));
    bytes(&mut v, "UTF-16 BE sans BOM", "enc/utf16be.py", utf16(&"def f():\n    return 'é'\n".repeat(3000), false, false));
    let latin1: Vec<u8> = "<?php\n// R\u{e9}sum\u{e9} na\u{ef}f, cha\u{ee}ne \u{ab} \u{bb}\n$x = 'caf\u{e9}';\n".repeat(3000).chars().map(|c| c as u32 as u8).collect();
    bytes(&mut v, "Latin-1", "enc/latin1.php", latin1);
    {
        // UTF-8 invalide sous toutes ses formes : octets de suite seuls, séquences tronquées,
        // formes trop longues, demi-substituts, au-delà de U+10FFFF, octets interdits.
        let mut b = b"<?php\n$s = '".to_vec();
        for k in 0..5000u32 {
            for bad in [&[0x80u8][..], &[0xC3], &[0xE2, 0x82], &[0xF0, 0x9F, 0x98], &[0xC0, 0xAF], &[0xE0, 0x80, 0xAF], &[0xED, 0xA0, 0x80], &[0xF4, 0x90, 0x80, 0x80], &[0xFE], &[0xFF], &[0xF8, 0x88, 0x80, 0x80, 0x80]] {
                b.extend_from_slice(bad);
            }
            b.push(b'a' + (k % 26) as u8);
            if k % 50 == 0 {
                b.extend_from_slice(b"';\n$s = '");
            }
        }
        b.extend_from_slice(b"';\n");
        bytes(&mut v, "UTF-8 invalide", "enc/invalid_utf8.php", b);
    }
    bytes(&mut v, "UTF-8 tronqué à la fin", "enc/truncated_tail.js", [b"const s = '\xE6\x97\xA5\xE6\x9C".as_slice()].concat());

    // ------------------------------------------------------------------ fins de ligne
    bytes(&mut v, "fins de ligne mélangées", "eol/mixed.php", "<?php\r\nfunction a() {\r\n\treturn 1;\n}\r\rfunction b() {\n\r\treturn 2;\r\n}\n\r".repeat(5000));
    bytes(&mut v, "\\r seuls", "eol/cr_only.py", "def f():\r    return 1\r\rclass A:\r    pass\r".repeat(10_000));
    bytes(&mut v, "\\r\\r\\n", "eol/crcrlf.js", "let a = 1;\r\r\n".repeat(10_000));
    bytes(&mut v, "séparateurs Unicode", "eol/unicode_seps.txt", "ligne\u{2028}sép\u{2029}para\u{85}nel\u{b}vt\u{c}ff\n".repeat(10_000));
    bytes(&mut v, "un million de \\n", "eol/newlines.txt", "\n".repeat(scale.pick(1_000_000, 10_000_000)));
    bytes(&mut v, "un million de \\r", "eol/crs.txt", "\r".repeat(scale.pick(1_000_000, 10_000_000)));
    bytes(&mut v, "\\r\\n coupé par un \\r final", "eol/cr_end.php", "<?php\r\n$a = 1;\r");

    // ------------------------------------------------------------------ octets de contrôle
    bytes(&mut v, "NUL dans du PHP", "ctl/nul.php", "<?php\n$a = '\0\0';\0\0 function \0f() {}\n".repeat(20_000));
    {
        let mut s = String::new();
        for c in (0u32..0x20).chain(0x7F..0xA0).filter_map(char::from_u32) {
            let _ = writeln!(s, "x{c}y = '{c}'; // {:?}", c);
        }
        bytes(&mut v, "caractères de contrôle C0/C1", "ctl/controls.js", s.repeat(500));
    }
    bytes(&mut v, "échappements de terminal", "ctl/ansi.log", "\x1b[31mrouge\x1b[0m \x1b]0;titre\x07 \x1b[2J\x1b[H\x1b[?1049h\x08\x08\x08\n".repeat(20_000));
    bytes(&mut v, "binaire déguisé en .php", "ctl/binary.php", {
        let mut r = Rng(42);
        (0..2_000_000).map(|_| r.next() as u8).collect::<Vec<u8>>()
    });
    bytes(&mut v, "binaire sans NUL en .py", "ctl/binary_nonul.py", {
        let mut r = Rng(43);
        (0..2_000_000).map(|_| (r.next() as u8).max(1)).collect::<Vec<u8>>()
    });
    bytes(&mut v, "ELF déguisé en .py", "ctl/elf.py", [b"\x7fELF\x02\x01\x01\0".as_slice(), &[0u8; 100_000]].concat());

    // ------------------------------------------------------------------ Unicode difficile
    {
        let mut s = String::from("<?php\n");
        for i in 0..3000 {
            let _ = writeln!(
                s,
                "$t{i} = \"\u{202e}esrever\u{202c} \u{2067}עברית ومرحبا\u{2069} \u{200f}\u{200e}\u{2066}x\u{2069}\"; // \u{202d}LRO \u{202b}RLE\u{202a}LRE"
            );
        }
        bytes(&mut v, "RTL et bidi (Trojan Source)", "uni/bidi.php", s);
    }
    {
        // Un seul caractère et 100 000 diacritiques combinants : une grappe de graphèmes géante.
        let mut s = String::from("a");
        for i in 0..scale.pick(100_000, 1_000_000) {
            s.push(char::from_u32(0x300 + (i % 0x70) as u32).unwrap());
        }
        s.push_str(" fin\nZ̴̡̢̛̖̗̘̙̜̝̞̟̠̤̥̦̩̪̫a̷l̶g̸o\n");
        bytes(&mut v, "zalgo : une grappe de 100 000 combinants", "uni/zalgo.txt", s);
    }
    bytes(&mut v, "emoji ZWJ", "uni/emoji.md", "👩‍👩‍👧‍👦 🏳️‍🌈 🇫🇷🇩🇪🇯🇵 👨🏽‍🚒 🧑‍🤝‍🧑 1️⃣ ❤️‍🔥 \n".repeat(20_000));
    bytes(&mut v, "chaîne ZWJ sans fin", "uni/zwj_chain.txt", "👩\u{200d}".repeat(200_000));
    bytes(&mut v, "drapeaux (paires régionales) impairs", "uni/flags.txt", "🇫".repeat(300_001));
    bytes(&mut v, "largeur double et invisibles", "uni/wide.js", "const ｘ = '日本語　全角'; // \u{200b}\u{2060}\u{feff}\u{ad}\u{180e}\n".repeat(20_000));
    bytes(&mut v, "caractères hors BMP", "uni/astral.py", "𝕏 = '𝔘𝔫𝔦𝔠𝔬𝔡𝔢 𓀀𓀁 🀄'\n".repeat(20_000));
    bytes(&mut v, "non-caractères et privés", "uni/noncharacters.txt", "\u{fffe}\u{ffff}\u{e000}\u{10fffd}\u{fdd0}\u{fffd}\n".repeat(20_000));

    // ------------------------------------------------------------------ lignes et tabulations
    bytes(&mut v, "tabulations géantes", "lines/tabs.py", format!("x = 1{}# fin\n{}y\n", "\t".repeat(200_000), "\t".repeat(100_000)));
    bytes(&mut v, "ligne d'un million de caractères", "lines/one_million.php", format!("<?php $a = '{}';\n", "a".repeat(1_000_000)));
    bytes(&mut v, "ligne d'un million de « é »", "lines/accents.txt", "é".repeat(1_000_000));
    bytes(&mut v, "ligne d'un million d'espaces", "lines/spaces.js", format!("{}x\n", " ".repeat(1_000_000)));
    bytes(&mut v, "un mot d'un million de lettres", "lines/word.py", format!("x = {}\n", "a".repeat(1_000_000)));
    let big_line = scale.pick(5 << 20, 50 << 20);
    case(&mut v, "une seule ligne géante", "lines/single_line.json", big_line, move |w| {
        w.write_all(b"[")?;
        repeat(w, b"{\"k\":\"vvvvvvvvvvvvvvvvvvv\"},", big_line / 26)?;
        w.write_all(b"0]")
    });
    {
        let mut s = String::new();
        for i in 0..scale.pick(9000, 90_000) {
            let _ = write!(s, "function f{i}(a,b){{return a.map(x=>x*{i}).filter(Boolean).reduce((p,c)=>p+c,0)}};var v{i}=f{i}([1,2,3],\"{i}\");");
        }
        bytes(&mut v, "JavaScript minifié", "lines/app.min.js", s);
    }
    {
        let mut s = String::from("<?php ");
        for i in 0..20_000 {
            let _ = write!(s, "function f{i}($a){{if($a>{i}){{return f{}($a-1);}}return [$a,'{i}'];}}", i + 1);
        }
        bytes(&mut v, "PHP minifié", "lines/min.php", s);
    }
    let huge = scale.pick(33 << 20, 300 << 20);
    case(&mut v, "fichier énorme", "huge/huge.log", huge, move |w| {
        let mut n = 0usize;
        let mut written = 0usize;
        let mut line = String::new();
        while written < huge {
            line.clear();
            let _ = writeln!(line, "2026-12-12T10:{:02}:{:02} INFO [w{}] request {n} needle took {} ms", n / 60 % 60, n % 60, n % 16, n % 997);
            w.write_all(line.as_bytes())?;
            written += line.len();
            n += 1;
        }
        Ok(())
    });
    let huge_php = scale.pick(6 << 20, 120 << 20);
    case(&mut v, "PHP énorme et sain", "huge/Huge.php", huge_php, move |w| {
        w.write_all(b"<?php\n\nnamespace App;\n\nclass Huge\n{\n")?;
        let mut i = 0;
        let mut written = 0;
        while written < huge_php {
            let s = format!("    public function m{i}(int $a): int\n    {{\n        // TODO {i}\n        return $this->m{}($a) + strlen(\"<div>{i}</div>\");\n    }}\n\n", i + 1);
            w.write_all(s.as_bytes())?;
            written += s.len();
            i += 1;
        }
        w.write_all(b"}\n")
    });

    // ------------------------------------------------------------------ imbrications
    bytes(&mut v, "10 000 parenthèses PHP", "nest/parens.php", format!("<?php\n$x = {};\n", nest("(", "1", ")", deep)));
    bytes(&mut v, "10 000 parenthèses non fermées PHP", "nest/parens_open.php", format!("<?php\n$x = {}1;\nfunction after() {{}}\n", "(".repeat(deep)));
    bytes(&mut v, "10 000 fermantes seules", "nest/closers.js", format!("{}\nfunction after() {{}}\n", ")]}".repeat(deep)));
    bytes(&mut v, "10 000 blocs PHP", "nest/blocks.php", format!("<?php\nfunction f($a) {{\n{}\n}}\n", nest("if ($a) {\n", "$a->b();\n", "}\n", deep)));
    bytes(&mut v, "10 000 blocs Python", "nest/blocks.py", {
        let mut s = String::new();
        for i in 0..scale.pick(2000, 10_000) {
            let _ = writeln!(s, "{}if a{i}:", " ".repeat(i));
        }
        let _ = writeln!(s, "{}pass", " ".repeat(scale.pick(2000, 10_000)));
        s
    });
    bytes(&mut v, "10 000 fonctions JS imbriquées", "nest/callbacks.js", nest("function () { f(", "1", "); }", deep));
    bytes(&mut v, "10 000 tableaux JSON", "nest/deep.json", nest("[", "1", "]", deep * 10));
    bytes(&mut v, "10 000 objets JSON", "nest/deep_obj.json", nest("{\"a\":", "1", "}", deep));
    bytes(&mut v, "100 000 ternaires PHP", "nest/ternary.php", format!("<?php\n$x = {}1;\n", "$a ? 1 : ".repeat(deep)));
    bytes(&mut v, "100 000 concaténations PHP", "nest/concat.php", format!("<?php\n$sql = 'SELECT a'{};\n$db->query($sql);\n", " . $b . 'c'".repeat(deep)));
    bytes(&mut v, "chaîne de 10 000 appels", "nest/chain.ts", format!("const b = a{};\n", ".b()".repeat(deep)));
    bytes(&mut v, "HTML de 10 000 div", "nest/divs.html", nest("<div>", "x", "</div>", deep));
    bytes(&mut v, "HTML non fermé", "nest/open_divs.html", "<div><span><p><table><tr><td>".repeat(deep));
    bytes(&mut v, "XML profond", "nest/deep.xml", format!("<?xml version=\"1.0\"?>{}", nest("<a x=\"1\">", "t", "</a>", deep)));
    bytes(&mut v, "CSS imbriqué", "nest/nested.css", nest("a { ", "color: red;", " }", deep));
    bytes(&mut v, "Rust imbriqué", "nest/deep.rs", format!("fn main() {{ let x = {}; }}", nest("vec![", "1", "]", deep)));
    bytes(&mut v, "Bash imbriqué", "nest/deep.sh", format!("echo {}\n", nest("$(echo ", "x", ")", scale.pick(2000, 10_000))));
    bytes(&mut v, "Lua imbriqué", "nest/deep.lua", format!("x = {}\n", nest("{", "1", "}", deep)));
    bytes(&mut v, "SQL : 1 000 sous-requêtes", "nest/subqueries.sql", format!("SELECT * FROM {} t;\n", nest("(SELECT * FROM ", "x", ") s", scale.pick(1000, 10_000))));

    // ------------------------------------------------------------------ chaînes, commentaires, heredocs
    bytes(&mut v, "chaîne PHP non fermée", "unclosed/string.php", format!("<?php\n$a = \"{}\n", "function f() { return 1; }\n".repeat(50_000)));
    bytes(&mut v, "commentaire PHP non fermé", "unclosed/comment.php", format!("<?php\n/* {}\n", "function f() { return 1; }\n".repeat(50_000)));
    bytes(&mut v, "docblock non fermé", "unclosed/docblock.php", format!("<?php\n/**\n{}", " * @param int $a\n".repeat(50_000)));
    bytes(&mut v, "heredoc non fermé", "unclosed/heredoc.php", format!("<?php\n$a = <<<EOT\n{}", "<div>{$x}</div>\n".repeat(50_000)));
    bytes(&mut v, "gabarit JS non fermé", "unclosed/template.js", format!("const t = `{}", "${a} <b>\n".repeat(50_000)));
    bytes(&mut v, "triple guillemet Python non fermé", "unclosed/docstring.py", format!("def f():\n    \"\"\"{}", "x = 1\n".repeat(50_000)));
    bytes(&mut v, "commentaire CSS non fermé", "unclosed/comment.css", format!("a {{ color: red; }} /* {}", "b { x: y; }\n".repeat(50_000)));
    bytes(&mut v, "balise PHP jamais fermée dans du HTML", "unclosed/mixed.php", "<html><?php if ($a): ?><div><?= $b ?></div><?php endif; ?>\n<?php echo '".repeat(10_000));
    {
        // Heredocs dans des interpolations de heredocs, et nowdocs.
        let mut s = String::from("<?php\n$x = ");
        let n = scale.pick(200, 2000);
        for i in 0..n {
            let _ = write!(s, "<<<EOT{i}\nniveau {i} {{${{");
        }
        s.push_str("'centre'");
        for i in (0..n).rev() {
            let _ = write!(s, "}}}}\nEOT{i}\n");
        }
        s.push_str(";\n$n = <<<'NOW'\n{$pas} ${interpolé}\nNOW;\n");
        bytes(&mut v, "heredocs imbriqués", "unclosed/nested_heredoc.php", s);
    }
    bytes(&mut v, "1 000 000 de guillemets", "unclosed/quotes.php", format!("<?php\n{}", "'\"`".repeat(scale.pick(300_000, 3_000_000))));

    // ------------------------------------------------------------------ langages injectés
    {
        let mut s = String::from("<?php\n");
        for i in 0..5000 {
            let _ = writeln!(s, "$sql{i} = \"SELECT a.*, (SELECT COUNT(*) FROM b WHERE b.x = a.{i}) FROM a JOIN c ON c.id = a.c WHERE a.name = '{{$name}}' AND a.v IN ({}) ORDER BY 1\";", (0..30).map(|k| k.to_string()).collect::<Vec<_>>().join(","));
            let _ = writeln!(s, "$html{i} = '<div class=\"c{i}\" onclick=\"alert(1)\"><style>a{{color:red}}</style><script>var x = {{a: [1,2,{i}]}};</script></div>';");
            let _ = writeln!(s, "$css{i} = <<<CSS\n.c{i} {{ color: #{i:06x}; background: url(\"data:image/png;base64,AAAA\"); }}\nCSS;");
            let _ = writeln!(s, "$js{i} = <<<JS\nfunction g{i}() {{ return `${{x}}` + '<?php ?>'; }}\nJS;");
            let _ = writeln!(s, "$q{i} = <<<SQL\nSELECT * FROM t{i} WHERE x = '{{$y}}' AND z = \"w\"\nSQL;");
        }
        bytes(&mut v, "PHP : HTML, CSS, JS, SQL injectés", "inject/injected.php", s);
    }
    bytes(&mut v, "SQL géant dans une chaîne", "inject/huge_sql.php", format!("<?php\n$q = \"SELECT {} FROM t\";\n", (0..scale.pick(50_000, 500_000)).map(|i| format!("c{i}")).collect::<Vec<_>>().join(", ")));
    bytes(&mut v, "script dans du HTML dans du PHP", "inject/page.php", "<?php $a = 1; ?>\n<html><head><style>body { color: red; }</style><script>let x = '<?= $a ?>'; if (x < 1) { document.write('</script>'); }</script></head></html>\n".repeat(10_000));

    // ------------------------------------------------------------------ symboles et types
    {
        let n = scale.pick(100_000, 300_000);
        let mut s = String::from("<?php\n\nnamespace Many;\n\n");
        for i in 0..n {
            match i % 4 {
                0 => {
                    let _ = writeln!(s, "function f{i}(int $a): int {{ return $a; }}");
                }
                1 => {
                    let _ = writeln!(s, "const C{i} = {i};");
                }
                2 => {
                    let _ = writeln!(s, "class K{i} {{ public $p; }}");
                }
                _ => {
                    let _ = writeln!(s, "interface I{i} {{}}");
                }
            }
        }
        bytes(&mut v, "PHP : 100 000 symboles", "symbols/many.php", s);
    }
    bytes(
        &mut v,
        "héritage circulaire",
        "symbols/circular.php",
        "<?php\nclass A extends B { function a() { return $this->b(); } }\nclass B extends C { function b() { return $this->c(); } }\nclass C extends A { function c() { return $this->a(); } }\nclass D extends D {}\ninterface I extends J {}\ninterface J extends I {}\ntrait T { use T; }\n$x = new A();\n$x->zzz();\n",
    );
    bytes(&mut v, "classes de même nom", "symbols/same_name.php", (0..2000).map(|i| format!("<?php\nnamespace N{};\nclass Same extends \\N{}\\Same {{ function m() {{ return parent::m(); }} }}\n", i % 3, (i + 1) % 3)).collect::<String>());
    bytes(&mut v, "imports Python circulaires", "symbols/a.py", "from b import B\nimport a\nfrom . import a as aa\nclass A(B):\n    pass\n");
    bytes(&mut v, "imports Python circulaires (b)", "symbols/b.py", "from a import A\nclass B(A):\n    pass\n");
    bytes(&mut v, "import JS de soi-même", "symbols/self.js", "import { a } from './self.js';\nexport * from './self.js';\nexport const a = a;\n");
    bytes(&mut v, "10 000 décorateurs Python", "symbols/decorators.py", format!("{}def f():\n    pass\n", "@d\n".repeat(scale.pick(10_000, 100_000))));

    // ------------------------------------------------------------------ formats de données
    {
        let mut s = String::new();
        for i in 0..scale.pick(2000, 20_000) {
            let _ = writeln!(s, "{}k{i}:", "  ".repeat(i));
        }
        bytes(&mut v, "YAML profond", "data/deep.yaml", s);
    }
    bytes(&mut v, "YAML : bombe d'alias", "data/bomb.yaml", {
        let mut s = String::from("a: &a [\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\"]\n");
        for (i, c) in ('b'..='z').enumerate() {
            let p = (b'a' + i as u8) as char;
            let _ = writeln!(s, "{c}: &{c} [*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p}]");
        }
        s
    });
    bytes(&mut v, "YAML : flux imbriqué", "data/flow.yaml", format!("a: {}\n", nest("[", "1", "]", deep)));
    bytes(&mut v, "TOML : tables en ligne profondes", "data/deep.toml", format!("a = {}\n", nest("{ b = ", "1", " }", deep)));
    bytes(&mut v, "TOML : tableaux profonds", "data/deep_arrays.toml", format!("a = {}\n", nest("[", "1", "]", deep)));
    bytes(&mut v, "TOML : 100 000 tables", "data/tables.toml", (0..scale.pick(100_000, 1_000_000)).map(|i| format!("[[t]]\nk = {i}\n")).collect::<String>());
    let big_json = scale.pick(20 << 20, 200 << 20);
    case(&mut v, "JSON géant", "data/big.json", big_json, move |w| {
        w.write_all(b"[\n")?;
        let mut written = 0;
        let mut i = 0;
        while written < big_json {
            let s = format!("  {{\"id\": {i}, \"name\": \"item {i}\", \"tags\": [\"a\", \"b\"], \"nested\": {{\"x\": [1, 2, {{\"y\": null}}]}}}},\n");
            w.write_all(s.as_bytes())?;
            written += s.len();
            i += 1;
        }
        w.write_all(b"  {}\n]\n")
    });
    bytes(&mut v, "JSON : clés dupliquées et nombres extrêmes", "data/weird.json", format!("{{{}\"n\": [1e999999, -0, 123456789012345678901234567890, 0.0000000000000000000000001, NaN, Infinity]}}", "\"a\": 1, ".repeat(100_000)));
    bytes(&mut v, "JSON : chaîne d'échappements", "data/escapes.json", format!("[\"{}\"]", "\\u0000\\ud800\\udfff\\\\\\\"".repeat(100_000)));
    let csv_rows = scale.pick(300_000, 3_000_000);
    case(&mut v, "CSV énorme", "data/huge.csv", csv_rows * 60, move |w| {
        w.write_all(b"id,name,amount,comment\n")?;
        for i in 0..csv_rows {
            write!(w, "{i},item {i},{}.{:02},\"virgule, et \"\"guillemets\"\"\"\n", i * 7 % 100_000, i % 100)?;
        }
        Ok(())
    });
    {
        let mut s = String::from("a,b,c\n");
        s.push_str("1,\"guillemet jamais fermé,2,3\n");
        for i in 0..50_000 {
            let _ = writeln!(s, "{i},{}", ",".repeat(i % 50));
        }
        s.push_str(&"x;".repeat(10_000));
        s.push('\n');
        let _ = writeln!(s, "\"{}\"", "cellule ".repeat(500_000));
        s.push_str("\r\n\r\n\0,\0\n\"\"\"\n");
        bytes(&mut v, "CSV mal formé", "data/malformed.csv", s);
    }
    bytes(&mut v, "CSV : 20 000 colonnes", "data/wide.csv", format!("{}\n{}\n", (0..20_000).map(|i| format!("c{i}")).collect::<Vec<_>>().join(","), (0..20_000).map(|i| i.to_string()).collect::<Vec<_>>().join(",")));
    bytes(&mut v, "TSV avec \\r seuls", "data/cr.tsv", "a\tb\rc\td\r".repeat(50_000));

    // ------------------------------------------------------------------ Markdown
    bytes(&mut v, "Markdown : citations imbriquées", "md/quotes.md", format!("{} fond\n", ">".repeat(deep)));
    bytes(&mut v, "Markdown : listes imbriquées", "md/lists.md", (0..scale.pick(3000, 20_000)).map(|i| format!("{}- item {i}\n", "  ".repeat(i))).collect::<String>());
    bytes(&mut v, "Markdown : emphases", "md/emphasis.md", format!("{}\n{}\n", "*a**".repeat(50_000), "_".repeat(100_000)));
    bytes(&mut v, "Markdown : liens imbriqués", "md/links.md", format!("{}\n", nest("[", "x", "](u)", deep)));
    bytes(&mut v, "Markdown : références de liens", "md/refs.md", format!("{}\n{}", "[a][b]".repeat(50_000), (0..10_000).map(|i| format!("[b{i}]: http://x/{i}\n")).collect::<String>()));
    bytes(&mut v, "Markdown : bloc de code non fermé", "md/fence.md", format!("```php\n{}", "<?php echo 1;\n".repeat(50_000)));
    bytes(&mut v, "Markdown : 10 000 accents graves", "md/backticks.md", format!("{} x {}\n", "`".repeat(deep), "`".repeat(deep - 1)));
    bytes(&mut v, "Markdown : tableau énorme", "md/table.md", format!("|{}|\n|{}|\n{}", "c|".repeat(2000), "-|".repeat(2000), format!("|{}|\n", "x|".repeat(2000)).repeat(500)));
    bytes(&mut v, "Markdown : HTML brut", "md/html.md", nest("<div>\n\n", "texte", "\n\n</div>", scale.pick(2000, 10_000)));
    bytes(&mut v, "Markdown : titres", "md/headings.md", "# h\n## h\n###### h\n####### pas un titre\n=\n-\n".repeat(50_000));

    // ------------------------------------------------------------------ .http
    bytes(&mut v, ".http : séparateurs seuls", "http/seps.http", "###\n".repeat(100_000));
    bytes(&mut v, ".http : sans méthode", "http/nomethod.http", "### a\n\n\n{{\n}}\n<\n< \n<> \n>>\n".repeat(20_000));
    bytes(&mut v, ".http : 100 000 requêtes", "http/many.http", (0..scale.pick(100_000, 500_000)).map(|i| format!("### r{i}\nGET http://localhost/{i}?a={{{{x}}}}\nAccept: */*\n\n")).collect::<String>());
    bytes(&mut v, ".http : variables récursives", "http/vars.http", "@a = {{b}}\n@b = {{a}}\n@c = {{c}}{{c}}{{c}}\n@d = {{{{{{{{{{\nGET http://x/{{a}}{{c}}{{d}}{{$random.uuid}}{{$timestamp}}{{$}}{{}}\n".repeat(5000));
    bytes(&mut v, ".http : corps de /dev/zero", "http/devzero.http", "POST http://localhost/\nContent-Type: application/octet-stream\n\n< /dev/zero\n\n###\nPOST http://localhost/\n\n< ../../../../../../../../etc/shadow\n");
    bytes(&mut v, ".http : en-têtes géants", "http/headers.http", format!("GET http://x/\n{}\n", (0..50_000).map(|i| format!("X-H{i}: {}\n", "v".repeat(100))).collect::<String>()));
    bytes(&mut v, ".http : URL multiligne", "http/url.http", format!("GET http://x/\n{}\n", "    &a=1\n".repeat(100_000)));

    // ------------------------------------------------------------------ autres langages
    bytes(&mut v, "Dockerfile pathologique", "other/Dockerfile", format!("FROM a\nRUN {}\n", "echo \\\n".repeat(100_000)));
    bytes(&mut v, "nginx imbriqué", "other/nginx/nginx.conf", nest("server { location / { ", "return 200;", " } }", scale.pick(2000, 10_000)));
    bytes(&mut v, "ini géant", "other/php.ini", (0..100_000).map(|i| format!("[s{i}]\nk{i} = \"v\\\"\n")).collect::<String>());
    bytes(&mut v, "properties : continuations", "other/a.properties", format!("k = {}v\n", "a\\\n".repeat(100_000)));
    bytes(&mut v, "Pascal imbriqué", "other/deep.pas", format!("begin {} end.", nest("begin ", "x := 1;", " end;", scale.pick(2000, 10_000))));
    bytes(&mut v, "TSX : balises non fermées", "other/open.tsx", format!("const x = {};", "<div>".repeat(deep)));
    v
}

/// Le texte d'un cas (perte des octets invalides, comme l'ouverture dans l'éditeur).
pub fn lossy(case: &FileCase) -> String {
    String::from_utf8_lossy(&case.bytes()).into_owned()
}

/// Des motifs de recherche pathologiques : (motif, rationale).
pub fn regex_cases() -> Vec<(&'static str, &'static str)> {
    vec![
        ("(a*)*b", "retour arrière catastrophique (ailleurs)"),
        ("(a|a)*b", "alternatives identiques"),
        ("(a|aa)+$", "alternatives chevauchantes"),
        ("(.*a){20}", "répétitions de .*"),
        ("^(\\w+\\s?)*$", "classique ReDoS"),
        ("", "motif vide : une correspondance vide par caractère"),
        ("^", "début de ligne : une correspondance vide par ligne"),
        ("$", "fin de ligne"),
        ("\\b", "frontière de mot"),
        ("(?s).*", "tout le fichier d'un coup"),
        (".*", "chaque ligne entière"),
        ("a{1000}", "répétition comptée"),
        ("[\\s\\S]{1,1000}x", "fenêtre glissante"),
        ("(?i)ǅ", "casse Unicode"),
        ("\\p{L}+", "classes Unicode"),
        ("((((((((((a))))))))))\\10", "rétroréférence (refusée par regex)"),
        ("a{100}{100}{100}", "explosion de taille (refusée)"),
        ("[", "motif invalide"),
        ("(?=a)", "anticipation (refusée par regex)"),
    ]
}

/// Les fichiers « spéciaux » d'un projet : tout ce que le système de fichiers sait faire de
/// tordu. Renvoie (nom du cas, chemin).
#[cfg(unix)]
pub fn special_files(root: &Path) -> Vec<(String, PathBuf)> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let mut out = Vec::new();
    let dir = root.join("special");
    let _ = std::fs::create_dir_all(&dir);
    let mut add = |name: &str, p: PathBuf| out.push((name.to_string(), p));

    // FIFO : ouvrir en lecture bloque tant qu'aucun écrivain n'est là ; lire ne finit jamais.
    let fifo = dir.join("pipe.php");
    let _ = std::fs::remove_file(&fifo);
    if std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
        add("FIFO déguisée en .php", fifo);
    }
    // Comme /dev/zero : lire ne finit jamais (et remplit la mémoire).
    let _ = symlink("/dev/zero", dir.join("zero.txt"));
    add("lien vers /dev/zero", dir.join("zero.txt"));
    let _ = symlink("/dev/urandom", dir.join("random.py"));
    add("lien vers /dev/urandom", dir.join("random.py"));
    let _ = symlink("/dev/null", dir.join("null.js"));
    add("lien vers /dev/null", dir.join("null.js"));
    let _ = symlink("/proc/self/maps", dir.join("maps.txt"));
    add("fichier de /proc (taille 0, contenu non nul)", dir.join("maps.txt"));
    // Liens en boucle et pendants.
    let _ = symlink("loop_b", dir.join("loop_a"));
    let _ = symlink("loop_a", dir.join("loop_b"));
    add("liens en boucle (a → b → a)", dir.join("loop_a"));
    let _ = symlink("self_loop", dir.join("self_loop"));
    add("lien vers lui-même", dir.join("self_loop"));
    let _ = symlink(".", dir.join("dot_loop"));
    add("lien vers son dossier", dir.join("dot_loop"));
    let _ = symlink("..", dir.join("parent_loop"));
    add("lien vers le dossier parent", dir.join("parent_loop"));
    let _ = symlink("/", dir.join("root_link"));
    add("lien vers /", dir.join("root_link"));
    let _ = symlink("nowhere/at/all.php", dir.join("dangling.php"));
    add("lien pendant", dir.join("dangling.php"));
    // Droits.
    let locked = dir.join("locked.php");
    let _ = std::fs::write(&locked, "<?php // illisible\n");
    let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000));
    add("fichier sans droit de lecture", locked);
    let wo = dir.join("write_only.py");
    let _ = std::fs::write(&wo, "x = 1\n");
    let _ = std::fs::set_permissions(&wo, std::fs::Permissions::from_mode(0o200));
    add("fichier en écriture seule", wo);
    let ro = dir.join("read_only.js");
    let _ = std::fs::write(&ro, "let x = 1;\n");
    let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o444));
    add("fichier en lecture seule", ro);
    let ld = dir.join("locked_dir");
    let _ = std::fs::create_dir_all(ld.join("inner"));
    let _ = std::fs::write(ld.join("inner/x.php"), "<?php\n");
    let _ = std::fs::set_permissions(&ld, std::fs::Permissions::from_mode(0o000));
    add("dossier sans droit", ld);
    let xd = dir.join("noexec_dir");
    let _ = std::fs::create_dir_all(&xd);
    let _ = std::fs::write(xd.join("x.php"), "<?php\n");
    let _ = std::fs::set_permissions(&xd, std::fs::Permissions::from_mode(0o644));
    add("dossier lisible mais pas traversable", xd.join("x.php"));
    // Noms tordus.
    let raw = |b: &[u8]| dir.join(std::ffi::OsStr::from_bytes(b));
    for (name, b) in [
        ("nom non UTF-8 (Latin-1)", &b"caf\xe9.php"[..]),
        ("nom non UTF-8 (octet seul)", &b"\xff\xfe.txt"[..]),
        ("nom avec saut de ligne", &b"new\nline.php"[..]),
        ("nom avec retour chariot", &b"cr\rname.js"[..]),
        ("nom avec tabulation", &b"tab\tname.py"[..]),
        ("nom avec échappement de terminal", &b"\x1b[31mred.txt"[..]),
        ("nom bidi", "\u{202e}gnp.php".as_bytes()),
        ("nom en emoji ZWJ", "👩‍👩‍👧‍👦.md".as_bytes()),
        ("nom qui commence par un tiret", &b"-rf.sh"[..]),
        ("nom : seulement des espaces", &b"   "[..]),
        ("nom avec barre oblique inverse", &b"back\\slash.php"[..]),
        ("nom : guillemets et glob", &b"\"*?[].php"[..]),
        ("nom décomposé (NFD)", "e\u{301}te\u{301}.php".as_bytes()),
        ("nom composé (NFC)", "été.php".as_bytes()),
        ("nom sans extension avec points", &b"...."[..]),
        ("nom .php seul", &b".php"[..]),
    ] {
        let p = raw(b);
        if std::fs::write(&p, "<?php echo 1;\n").is_ok() {
            add(name, p);
        }
    }
    let long = dir.join(format!("{}.php", "n".repeat(251)));
    if std::fs::write(&long, "<?php\n").is_ok() {
        add("nom de 255 octets", long);
    }
    // Un fichier creux énorme (rien sur le disque) : 4 Go annoncés.
    let sparse = dir.join("sparse.log");
    if let Ok(f) = std::fs::File::create(&sparse) {
        let _ = f.set_len(4 << 30);
        add("fichier creux de 4 Go", sparse);
    }
    out
}

/// Remet les droits (pour pouvoir supprimer le dossier).
#[cfg(unix)]
pub fn unlock(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for d in ["special/locked_dir", "special/noexec_dir", "special/locked.php", "special/write_only.py", "tree/locked"] {
        let _ = std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o755));
    }
}

/// Un fichier qui change ou disparaît pendant qu'on le lit : un fil le réécrit (taille qui
/// varie, tronqué, supprimé, recréé) jusqu'à `stop`.
pub fn churn(path: PathBuf, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut r = Rng(7);
        let mut k = 0usize;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            match k % 4 {
                0 => {
                    let _ = std::fs::write(&path, "<?php\n".to_string() + &"function f() { return 'é'; }\n".repeat(r.below(20_000)));
                }
                1 => {
                    // Tronqué au milieu d'un caractère.
                    let _ = std::fs::write(&path, b"<?php $a = '\xC3");
                }
                2 => {
                    let _ = std::fs::remove_file(&path);
                }
                _ => {
                    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
                        let _ = f.set_len(r.below(100_000) as u64);
                    }
                }
            }
            k += 1;
        }
    })
}

/// Une arborescence de projet tordue : beaucoup de fichiers, très profonde, `.gitignore`
/// piégeux. Renvoie le nombre de fichiers écrits.
pub fn project_tree(root: &Path, scale: Scale) -> usize {
    let tree = root.join("tree");
    let _ = std::fs::create_dir_all(&tree);
    let mut count = 0;
    // Beaucoup de fichiers (TENET_EXTREME_FILES pour forcer le nombre ; un million en lourd).
    let files: usize = std::env::var("TENET_EXTREME_FILES").ok().and_then(|v| v.parse().ok()).unwrap_or(scale.pick(20_000, 1_000_000));
    for i in 0..files {
        let d = tree.join(format!("many/d{}/e{}", i / 10_000, i / 500 % 20));
        if i % 500 == 0 {
            let _ = std::fs::create_dir_all(&d);
        }
        if std::fs::write(d.join(format!("f{i}.php")), format!("<?php function f{i}() {{ return 'needle'; }}\n")).is_ok() {
            count += 1;
        }
    }
    // Un dossier plat de 50 000 entrées.
    let flat = tree.join("flat");
    let _ = std::fs::create_dir_all(&flat);
    for i in 0..scale.pick(10_000, 100_000) {
        if std::fs::write(flat.join(format!("{i:06}.txt")), "").is_ok() {
            count += 1;
        }
    }
    // Profondeur : jusqu'à la limite de PATH_MAX (4 096 octets), puis un peu plus par des
    // chemins relatifs (des liens qui raccourcissent).
    let mut deep = tree.join("deep");
    for i in 0..scale.pick(400, 1000) {
        let next = deep.join(format!("d{i}"));
        if next.as_os_str().len() > 4000 || std::fs::create_dir_all(&next).is_err() {
            break;
        }
        deep = next;
    }
    if std::fs::write(deep.join("bottom.php"), "<?php // tout au fond\n").is_ok() {
        count += 1;
    }
    // .gitignore piégeux : négations, `**`, motifs invalides, BOM, CRLF, lignes énormes, des
    // dizaines de milliers de règles, un .gitignore qui s'ignore lui-même.
    let gi = tree.join("ignored");
    let _ = std::fs::create_dir_all(gi.join("sub/deeper"));
    let mut rules = String::from("\u{feff}*\r\n!*/\r\n!*.php\r\n/sub/**/deeper/\r\n!/sub/**/keep.php\r\n[\r\n\\\r\n**/**/**/**/**/**/**/**/**/**/x\r\n!!!\r\n#!\r\n  \r\n.gitignore\r\n");
    for i in 0..scale.pick(20_000, 200_000) {
        let _ = writeln!(rules, "pattern{i}/**/*.{{tmp,bak}}{}", if i % 3 == 0 { "/" } else { "" });
    }
    let _ = writeln!(rules, "{}", "a*".repeat(5000));
    let _ = std::fs::write(gi.join(".gitignore"), rules);
    let _ = std::fs::write(gi.join("sub/.gitignore"), "!*\n*\n!*.php\n");
    for f in ["a.php", "a.txt", "sub/b.php", "sub/deeper/c.php", "sub/deeper/keep.php"] {
        if std::fs::write(gi.join(f), "<?php\n").is_ok() {
            count += 1;
        }
    }
    let _ = std::fs::write(tree.join(".ignore"), b"\xff\xfe\0*\n");
    let _ = std::fs::write(tree.join(".gitignore"), "/flat/\n!/flat/000001.txt\n");
    #[cfg(unix)]
    {
        // Un dossier sans droit dans l'arbre, et des liens qui reviennent en arrière.
        use std::os::unix::fs::{PermissionsExt, symlink};
        let locked = tree.join("locked");
        let _ = std::fs::create_dir_all(locked.join("x"));
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000));
        let _ = symlink("../..", tree.join("many/up"));
        let _ = symlink("../../deep", tree.join("deep/d0/back"));
    }
    count
}

/// Des dépôts git tordus : corrompus, sous-modules, worktrees, gros historique. Chaque cas
/// est un dossier sous `root/git/`. Renvoie (nom, dossier).
pub fn git_repos(root: &Path, scale: Scale) -> Vec<(String, PathBuf)> {
    let base = root.join("git");
    let _ = std::fs::create_dir_all(&base);
    let git = |dir: &Path, args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "x")
            .env("GIT_AUTHOR_EMAIL", "x@example.invalid")
            .env("GIT_COMMITTER_NAME", "x")
            .env("GIT_COMMITTER_EMAIL", "x@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let mut out = Vec::new();
    let init = |name: &str| -> PathBuf {
        let d = base.join(name);
        let _ = std::fs::create_dir_all(&d);
        git(&d, &["init", "-q", "-b", "main"]);
        let _ = std::fs::write(d.join("a.php"), "<?php\necho 1;\n");
        git(&d, &["add", "-A"]);
        git(&d, &["commit", "-q", "-m", "init"]);
        d
    };
    // HEAD corrompu.
    let d = init("bad_head");
    let _ = std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/\u{0}\n");
    out.push(("HEAD corrompu".into(), d));
    // Objets corrompus.
    let d = init("bad_objects");
    if let Ok(rd) = std::fs::read_dir(d.join(".git/objects")) {
        for e in rd.flatten().filter(|e| e.file_name().len() == 2) {
            for f in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(f.path(), std::fs::Permissions::from_mode(0o644));
                }
                let _ = std::fs::write(f.path(), b"garbage");
            }
        }
    }
    out.push(("objets corrompus".into(), d));
    // Index tronqué.
    let d = init("bad_index");
    let _ = std::fs::write(d.join(".git/index"), b"DIRC\0\0\0\x02\xff\xff");
    out.push(("index tronqué".into(), d));
    // .git fichier pointant nulle part.
    let d = base.join("gitfile_nowhere");
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join(".git"), "gitdir: /nonexistent/.git/worktrees/x\n");
    let _ = std::fs::write(d.join("a.php"), "<?php\n");
    out.push(("fichier .git vers nulle part".into(), d));
    // .git vide.
    let d = base.join("empty_git_dir");
    let _ = std::fs::create_dir_all(d.join(".git"));
    out.push((".git vide".into(), d));
    // Sous-module (et sous-module cassé).
    let sub = init("submodule_src");
    let d = init("with_submodule");
    let ok = std::process::Command::new("git")
        .args(["-c", "protocol.file.allow=always", "submodule", "add", "-q"])
        .arg(&sub)
        .arg("vendor/sub")
        .current_dir(&d)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        git(&d, &["commit", "-q", "-m", "sub"]);
    }
    let _ = std::fs::write(d.join(".gitmodules"), "[submodule \"broken\"]\n\tpath = broken\n\turl = /nonexistent\n[submodule\n");
    out.push(("sous-modules (dont un cassé)".into(), d));
    // Worktrees.
    let d = init("with_worktrees");
    for i in 0..3 {
        git(&d, &["worktree", "add", "-q", "-b", &format!("w{i}"), &format!("wt{i}")]);
    }
    // Un worktree dont le dossier a disparu.
    let _ = std::fs::remove_dir_all(d.join("wt2"));
    out.push(("worktrees (dont un disparu)".into(), d));
    // Conflit de fusion en cours.
    let d = init("conflict");
    git(&d, &["checkout", "-q", "-b", "other"]);
    let _ = std::fs::write(d.join("a.php"), "<?php\necho 2;\n");
    git(&d, &["commit", "-q", "-am", "other"]);
    git(&d, &["checkout", "-q", "main"]);
    let _ = std::fs::write(d.join("a.php"), "<?php\necho 3;\n");
    git(&d, &["commit", "-q", "-am", "main"]);
    git(&d, &["merge", "-q", "other"]);
    out.push(("fusion en conflit".into(), d));
    // Gros historique : beaucoup de commits et de fichiers modifiés (fast-import : rapide).
    let d = base.join("big_history");
    let _ = std::fs::create_dir_all(&d);
    git(&d, &["init", "-q", "-b", "main"]);
    let commits = scale.pick(2000, 50_000);
    let mut stream = String::new();
    for c in 0..commits {
        let _ = write!(stream, "commit refs/heads/main\ncommitter x <x@example.invalid> {} +0000\ndata 8\ncommit {:01}\n", 1_700_000_000 + c, c % 10);
        if c == 0 {
            stream.push_str("deleteall\n");
        } else {
            let _ = write!(stream, "from refs/heads/main^0\n");
        }
        for f in 0..5 {
            let content = format!("<?php // {c} {f}\n");
            let _ = write!(stream, "M 644 inline f{}.php\ndata {}\n{content}\n", (c * 5 + f) % 3000, content.len());
        }
    }
    if let Ok(mut child) = std::process::Command::new("git").args(["fast-import", "--quiet"]).current_dir(&d).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stream.as_bytes());
        }
        let _ = child.wait();
        git(&d, &["checkout", "-q", "-f", "main"]);
    }
    out.push(("gros historique".into(), d));
    // Fichiers non suivis en masse et un fichier énorme modifié.
    let d = init("dirty");
    for i in 0..scale.pick(5000, 100_000) {
        let _ = std::fs::write(d.join(format!("untracked{i}.txt")), "x");
    }
    out.push(("milliers de fichiers non suivis".into(), d));
    out
}
