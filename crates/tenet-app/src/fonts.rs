//! Polices, trouvées par fontconfig (repris du module base de données) : l'interface en Inter, le code dans une
//! police à chasse fixe, plus son italique (commentaires). Les graisses sont de vraies variantes.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use egui::epaint::text::{Blob, FontTweak, VariationCoords};
use egui::{FontData, FontDefinitions, FontFamily};

/// First found wins, as in csvfab.
const CODE_STACK: &[&str] =
    &["MonoLisa", "MonolisaNerd", "MonoLisa Nerd Font", "MonoLisaCode locked", "Cascadia Code", "Monaco", "JetBrains Mono", "JetBrainsMono Nerd Font", "Cascadia Mono", "Consolas", "Menlo", "DejaVu Sans Mono"];
/// La police d'interface native d'abord : San Francisco sur macOS (« .SF NS » dans
/// /System/Library/Fonts/SFNS.ttf, ou SF Pro si elle est installée), Segoe UI sur Windows ;
/// sur Linux, Inter (téléchargeable par la fenêtre des outils). Puis les recours.
#[cfg(target_os = "macos")]
const UI_STACK: &[&str] = &[".SF NS", "System Font", "SF Pro Text", "SF Pro", "Helvetica Neue", "Inter", "Roboto", "Noto Sans"];
#[cfg(windows)]
const UI_STACK: &[&str] = &["Segoe UI", "Inter", "Roboto", "Noto Sans"];
#[cfg(not(any(windows, target_os = "macos")))]
const UI_STACK: &[&str] = &["Inter", "Roboto", "Noto Sans", "Liberation Sans", "DejaVu Sans"];
/// Les recours pour les symboles absents des polices choisies (⏵ ✻ ◐ ❯ ⎿…, très utilisés par
/// les programmes du terminal comme Claude Code) : toutes celles présentes, dans l'ordre, avant
/// la police d'emoji. Chasse fixe d'abord, pour garder l'alignement des colonnes.
#[cfg(target_os = "macos")]
const SYMBOL_STACK: &[&str] = &["Menlo", "Apple Symbols", "STIX Two Math"];
#[cfg(windows)]
const SYMBOL_STACK: &[&str] = &["Cascadia Mono", "Consolas", "Segoe UI Symbol", "Cambria Math"];
#[cfg(not(any(windows, target_os = "macos")))]
const SYMBOL_STACK: &[&str] = &["DejaVu Sans Mono", "Adwaita Mono", "Noto Sans Symbols 2", "Noto Sans Symbols", "Noto Sans Math", "Symbola", "DejaVu Sans"];

/// Taille optique des polices d'interface variables qui en ont l'axe (SF, Inter variable) :
/// celle du texte courant, pas des titres.
const UI_OPTICAL_SIZE: f32 = 14.0;

pub const UI_MEDIUM: &str = "ui-medium";
pub const UI_SEMIBOLD: &str = "ui-semibold";
pub const UI_BOLD: &str = "ui-bold";
/// Italique de la police de code (commentaires), ou la police de code elle-même à défaut.
pub const CODE_ITALIC: &str = "code-italic";
/// Gras de la police de code (la grille de données : totaux, repères), ou la police de code.
pub const MONO_BOLD: &str = "mono-bold";

const FONTCONFIG_REGULAR: f32 = 80.0;
const FONTCONFIG_MEDIUM: f32 = 100.0;
const FONTCONFIG_SEMIBOLD: f32 = 180.0;
const FONTCONFIG_BOLD: f32 = 200.0;

#[derive(Clone, Debug, PartialEq)]
struct Face {
    family: String,
    path: PathBuf,
    index: u32,
    weight: (f32, f32),
    italic: bool,
    declared_mono: bool,
    /// Chasse normale (ni condensée ni étendue) : Helvetica Neue range ses Condensed Bold et
    /// Black dans la même famille que ses graisses ordinaires.
    normal_width: bool,
}

impl Face {
    fn is_variable(&self) -> bool {
        self.weight.0 != self.weight.1
    }
}

fn parse_weight(text: &str) -> Option<(f32, f32)> {
    let text = text.trim().trim_start_matches('[').trim_end_matches(']');
    let mut parts = text.split_whitespace();
    let low: f32 = parts.next()?.parse().ok()?;
    let high = parts.next().map_or(Some(low), |p| p.parse().ok())?;
    Some((low, high))
}

fn parse_face(line: &str) -> Option<Face> {
    let mut fields = line.split('\t');
    let family = fields.next()?.to_owned();
    let path = PathBuf::from(fields.next()?);
    // Above 2^16: a named instance of a variable font.
    let index = fields.next()?.parse::<u32>().ok()? & 0xFFFF;
    let weight = parse_weight(fields.next()?)?;
    let slant = fields.next()?;
    let spacing = fields.next().unwrap_or("");
    // fontconfig : 100 = chasse normale.
    let normal_width = fields.next().is_none_or(|w| w.trim().is_empty() || w.trim() == "100");
    Some(Face { family, path, index, weight, italic: slant.trim() != "0", declared_mono: spacing.trim() == "100", normal_width })
}

/// Linux : les polices de fontconfig, plus celles que Tenet a téléchargées.
#[cfg(not(any(windows, target_os = "macos")))]
fn catalogue() -> Vec<Face> {
    let output = std::process::Command::new("fc-list").args(["--format", "%{family[0]}\t%{file}\t%{index}\t%{weight}\t%{slant}\t%{spacing}\t%{width}\n"]).output();
    let mut faces: Vec<Face> = output.map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(parse_face).collect()).unwrap_or_default();
    faces.extend(scan_dirs(vec![crate::tools::fonts_dir()]));
    faces
}

/// Windows et macOS : pas de fontconfig ; on lit les polices des dossiers du système (et
/// celles que Tenet a téléchargées).
#[cfg(any(windows, target_os = "macos"))]
fn catalogue() -> Vec<Face> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        dirs.extend(std::env::var_os("WINDIR").map(|w| PathBuf::from(w).join("Fonts")));
        dirs.extend(std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Microsoft/Windows/Fonts")));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        dirs.extend(crate::platform::home().map(|h| h.join("Library/Fonts")));
    }
    dirs.push(crate::tools::fonts_dir());
    scan_dirs(dirs)
}

/// Les polices de ces dossiers (et sous-dossiers), lues avec ttf-parser.
fn scan_dirs(dirs: Vec<PathBuf>) -> Vec<Face> {
    // Graisse CSS (100–900) vers l'échelle de fontconfig, sur laquelle travaille le reste.
    fn fc_weight(css: f32) -> f32 {
        const P: [(f32, f32); 9] = [(100.0, 0.0), (200.0, 40.0), (300.0, 50.0), (400.0, 80.0), (500.0, 100.0), (600.0, 180.0), (700.0, 200.0), (800.0, 205.0), (900.0, 210.0)];
        let css = css.clamp(100.0, 900.0);
        let i = P.iter().position(|p| p.0 >= css).unwrap_or(8).max(1);
        let ((a, fa), (b, fb)) = (P[i - 1], P[i]);
        fa + (fb - fa) * (css - a) / (b - a).max(1.0)
    }
    let mut faces = Vec::new();
    let mut stack = dirs;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                continue;
            }
            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
            for index in 0..count {
                let Ok(face) = ttf_parser::Face::parse(&data, index) else {
                    continue;
                };
                let name = |id| face.names().into_iter().filter(|n| n.name_id == id).find_map(|n| n.to_string());
                let Some(family) = name(ttf_parser::name_id::TYPOGRAPHIC_FAMILY).or_else(|| name(ttf_parser::name_id::FAMILY)) else {
                    continue;
                };
                let w = face.weight().to_number() as f32;
                let weight = face
                    .variation_axes()
                    .into_iter()
                    .find(|a| a.tag == ttf_parser::Tag::from_bytes(b"wght"))
                    .map_or((fc_weight(w), fc_weight(w)), |a| (fc_weight(a.min_value), fc_weight(a.max_value)));
                faces.push(Face { family, path: path.clone(), index, weight, italic: face.is_italic(), declared_mono: face.is_monospaced(), normal_width: face.width() == ttf_parser::Width::Normal });
            }
        }
    }
    faces
}

/// The face of `family` closest to `weight`, on fontconfig's scale.
fn best<'a>(faces: &'a [Face], family: &str, weight: f32) -> Option<&'a Face> {
    best_slant(faces, family, weight, false)
}

fn best_slant<'a>(faces: &'a [Face], family: &str, weight: f32, italic: bool) -> Option<&'a Face> {
    let distance = |face: &Face| {
        if weight < face.weight.0 {
            face.weight.0 - weight
        } else if weight > face.weight.1 {
            weight - face.weight.1
        } else {
            0.0
        }
    };
    faces.iter().filter(|face| face.italic == italic && face.family.eq_ignore_ascii_case(family)).min_by(|a, b| {
        let key = |face: &Face| (!face.normal_width, distance(face), face.is_variable());
        key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
    })
}

fn css_weight(fontconfig: f32) -> f32 {
    if fontconfig >= FONTCONFIG_BOLD {
        700.0
    } else if fontconfig >= FONTCONFIG_SEMIBOLD {
        600.0
    } else if fontconfig >= FONTCONFIG_MEDIUM {
        500.0
    } else {
        400.0
    }
}

/// The bytes of a font file, mapped rather than read: Inter.ttc weighs 13 MB for its 36 faces,
/// and only the pages of the faces used are ever loaded.
fn blob(path: &std::path::Path) -> Option<Blob> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: read-only and private to this process; a font package is replaced by renaming a
    // new file over the old one, which leaves this mapping on the old one.
    match unsafe { memmap2::Mmap::map(&file) } {
        Ok(map) => Some(Arc::new(map)),
        Err(_) => Some(Arc::new(std::fs::read(path).ok()?)),
    }
}

fn font_data(face: &Face, weight: f32, optical_size: Option<f32>, files: &mut BTreeMap<PathBuf, Blob>) -> Option<FontData> {
    let bytes = match files.get(&face.path) {
        Some(bytes) => bytes.clone(),
        None => {
            let bytes = blob(&face.path)?;
            files.insert(face.path.clone(), bytes.clone());
            bytes
        }
    };
    let mut data = FontData::from_blob(bytes, face.index);
    if face.is_variable() {
        // Un axe que la police n'a pas (opsz) est ignoré.
        let mut coords = VariationCoords::new([(b"wght", css_weight(weight))]);
        if let Some(size) = optical_size {
            coords.push(b"opsz", size);
        }
        data = data.tweak(FontTweak { coords, ..FontTweak::default() });
    }
    Some(data)
}

/// The installed families (lowercase), as seen by the last [`install`].
static FAMILIES: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Is this family installed (system or downloaded by Tenet)?
pub fn has_family(family: &str) -> bool {
    FAMILIES.lock().ok().and_then(|f| f.as_ref().map(|s| s.contains(&family.to_lowercase()))).unwrap_or(false)
}

/// La police d'emoji en couleur trouvée dans le catalogue (None : pas encore lu, ou absente).
static COLOR_EMOJI: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// La police d'emoji en couleur du catalogue lu par [`install`] : `Some(None)` si le catalogue
/// n'en a pas, `None` s'il n'est pas encore lu.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn color_emoji_file() -> Option<Option<PathBuf>> {
    COLOR_EMOJI.lock().ok()?.clone()
}

fn is_color_emoji(path: &std::path::Path) -> bool {
    let l = path.to_string_lossy().to_ascii_lowercase();
    l.contains("coloremoji") || l.contains("color emoji")
}

/// The catalogue asked for by [`prefetch`], when it was.
static PREFETCHED: Mutex<Option<JoinHandle<Vec<Face>>>> = Mutex::new(None);

/// Starts listing the fonts (fc-list: 40 ms) on a thread, while the window and its GL context
/// are created. [`install`] takes the result.
pub fn prefetch() {
    if let Ok(mut slot) = PREFETCHED.lock() {
        *slot = std::thread::Builder::new().name("tenet-fonts".into()).spawn(catalogue).ok();
    }
}

/// The interface family chosen by the last [`install`] (None: egui's own).
static UI_FAMILY: Mutex<Option<String>> = Mutex::new(None);

/// La famille de l'interface en usage (None : la police embarquée d'egui).
#[allow(dead_code)]
pub fn ui_family() -> Option<String> {
    UI_FAMILY.lock().ok()?.clone()
}

/// Installs the interface and code fonts. `code_family`: a family from [`list_monospace`];
/// `ui_family`: any installed family. When absent or no longer installed, the first of the
/// usual ones.
pub fn install(ctx: &egui::Context, code_family: Option<&str>, ui_family: Option<&str>) {
    let prefetched = PREFETCHED.lock().ok().and_then(|mut slot| slot.take()).and_then(|thread| thread.join().ok());
    let faces = prefetched.unwrap_or_else(catalogue);
    if let Ok(mut f) = FAMILIES.lock() {
        *f = Some(faces.iter().map(|face| face.family.to_lowercase()).collect());
    }
    if let Ok(mut e) = COLOR_EMOJI.lock() {
        *e = Some(faces.iter().find(|f| is_color_emoji(&f.path)).map(|f| f.path.clone()));
    }
    let mut definitions = FontDefinitions::default();
    let mut files = BTreeMap::new();
    let code_base = definitions.families[&FontFamily::Monospace].clone();
    let ui_base = definitions.families[&FontFamily::Proportional].clone();

    let code = code_family.into_iter().chain(CODE_STACK.iter().copied()).find_map(|family| best(&faces, family, FONTCONFIG_REGULAR));
    let ui_family = ui_family.into_iter().chain(UI_STACK.iter().copied()).find(|family| best(&faces, family, FONTCONFIG_REGULAR).is_some());
    if let Ok(mut f) = UI_FAMILY.lock() {
        *f = ui_family.map(str::to_owned);
    }
    crate::prof::startup(&format!("police d'interface : {}", ui_family.unwrap_or("egui")));

    let mut add = |name: &str, face: Option<&Face>, weight: f32| -> bool {
        let optical_size = name.starts_with("ui").then_some(UI_OPTICAL_SIZE);
        let Some(data) = face.and_then(|face| font_data(face, weight, optical_size, &mut files)) else {
            return false;
        };
        definitions.font_data.insert(name.to_owned(), Arc::new(data));
        true
    };
    let has_code = add("code", code, FONTCONFIG_REGULAR);
    let code_italic = code.and_then(|face| best_slant(&faces, &face.family, FONTCONFIG_REGULAR, true));
    let has_code_italic = add("code-italic-face", code_italic, FONTCONFIG_REGULAR);
    let code_bold = code.and_then(|face| best(&faces, &face.family, FONTCONFIG_BOLD));
    let has_code_bold = add("code-bold-face", code_bold, FONTCONFIG_BOLD);
    let ui_face = |weight| ui_family.and_then(|family| best(&faces, family, weight));
    let has_ui = add("ui", ui_face(FONTCONFIG_REGULAR), FONTCONFIG_REGULAR);
    let has_medium = add("ui-medium-face", ui_face(FONTCONFIG_MEDIUM), FONTCONFIG_MEDIUM);
    let has_semibold = add("ui-semibold-face", ui_face(FONTCONFIG_SEMIBOLD), FONTCONFIG_SEMIBOLD);
    let has_bold = add("ui-bold-face", ui_face(FONTCONFIG_BOLD), FONTCONFIG_BOLD);

    let chain = |first: &[(bool, &str)], base: &[String]| -> Vec<String> { first.iter().filter(|(present, _)| *present).map(|(_, name)| name.to_string()).chain(base.iter().cloned()).collect() };
    let families = [
        (FontFamily::Monospace, chain(&[(has_code, "code"), (has_ui, "ui")], &code_base)),
        (FontFamily::Proportional, chain(&[(has_ui, "ui"), (has_code, "code")], &ui_base)),
        (FontFamily::Name(CODE_ITALIC.into()), chain(&[(has_code_italic, "code-italic-face"), (has_code, "code")], &code_base)),
        (FontFamily::Name(MONO_BOLD.into()), chain(&[(has_code_bold, "code-bold-face"), (has_code, "code")], &code_base)),
        (FontFamily::Name(UI_MEDIUM.into()), chain(&[(has_medium, "ui-medium-face"), (has_ui, "ui")], &ui_base)),
        (FontFamily::Name(UI_SEMIBOLD.into()), chain(&[(has_semibold, "ui-semibold-face"), (has_ui, "ui")], &ui_base)),
        (FontFamily::Name(UI_BOLD.into()), chain(&[(has_bold, "ui-bold-face"), (has_semibold, "ui-semibold-face"), (has_ui, "ui")], &ui_base)),
    ];
    // Les emoji et symboles (✅ ❌ 🚀…) : egui 0.37 ne met plus de police d'emoji dans ses
    // familles ; sans elle, ces caractères s'affichent en rectangles barrés. La police Noto
    // Emoji (monochrome) qu'il embarque est remise en dernier recours partout.
    definitions.font_data.insert("emoji".to_owned(), Arc::new(FontData::from_static(epaint_default_fonts::NOTO_EMOJI_REGULAR)));
    // Les symboles absents (touches ⌘ ⌥ ⇧ de macOS, ⏵ ✻ ◐ des programmes du terminal) : les
    // polices de symboles du système, en recours.
    let mut symbols: Vec<String> = Vec::new();
    for family in SYMBOL_STACK {
        let Some(face) = best(&faces, family, FONTCONFIG_REGULAR) else { continue };
        let name = format!("symbols-{family}");
        if let Some(data) = font_data(face, FONTCONFIG_REGULAR, None, &mut files) {
            definitions.font_data.insert(name.clone(), Arc::new(data));
            symbols.push(name);
        }
    }
    for (family, mut list) in families {
        for s in &symbols {
            if !list.contains(s) {
                list.push(s.clone());
            }
        }
        list.push("emoji".to_owned());
        definitions.families.insert(family, list);
    }
    ctx.set_fonts(definitions);
    // Lignes de code façonnées en un passage (voir `codelayout`) : seulement dans une famille
    // vérifiée.
    crate::codelayout::set_enabled(ctx, code.map(|face| face.family.as_str()));
}

#[allow(dead_code)]
const STYLE_WORDS: &[&str] = &["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Black"];

/// True when the Latin letters, digits and punctuation of a font all share one advance:
/// a font's own claim of being monospace is not trusted.
#[allow(dead_code)]
fn is_fixed_width(data: &[u8], index: u32) -> bool {
    let Ok(face) = ttf_parser::Face::parse(data, index) else {
        return false;
    };
    let advance = |c: char| face.glyph_index(c).and_then(|glyph| face.glyph_hor_advance(glyph));
    let Some(reference) = advance('0') else {
        return false;
    };
    "iMWl.,0 _".chars().all(|c| advance(c) == Some(reference))
}

/// The installed monospace families, verified on their glyphs. Slow: not on the interface thread.
#[allow(dead_code)]
pub fn list_monospace() -> Vec<String> {
    let faces = catalogue();
    let looks_mono = |face: &Face| {
        let name = face.family.to_lowercase();
        face.declared_mono || ["mono", "code", "consol", "courier", "term"].iter().any(|w| name.contains(w))
    };
    let mut checked = HashSet::new();
    let mut families = Vec::new();
    for face in faces.iter().filter(|face| !face.italic && looks_mono(face)) {
        if checked.insert(face.family.clone()) && std::fs::read(&face.path).is_ok_and(|data| is_fixed_width(&data, face.index)) {
            families.push(face.family.clone());
        }
    }
    // "Aptos Mono Bold" is a weight of "Aptos Mono", not a family of its own.
    let bases: HashSet<String> = families.iter().cloned().collect();
    families.retain(|family| family.rsplit_once(' ').is_none_or(|(base, style)| !STYLE_WORDS.contains(&style) || !bases.contains(base)));
    families.sort_by_key(|family| family.to_lowercase());
    families
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(family: &str, weight: (f32, f32), italic: bool) -> Face {
        Face { family: family.to_owned(), path: PathBuf::from(format!("/{family}-{}-{}", weight.0, weight.1)), index: 0, weight, italic, declared_mono: false, normal_width: true }
    }

    #[test]
    fn fontconfig_lines_are_parsed() {
        let parsed = parse_face("Inter\t/f/Inter.ttc\t65537\t80\t0\t").unwrap();
        assert_eq!(parsed.family, "Inter");
        assert_eq!(parsed.index, 1);
        assert_eq!(parsed.weight, (80.0, 80.0));
        assert!(!parsed.italic && !parsed.declared_mono);
        let variable = parse_face("Code\t/f/c.ttf\t0\t[50 210]\t100\t100").unwrap();
        assert_eq!(variable.weight, (50.0, 210.0));
        assert!(variable.italic && variable.declared_mono && variable.is_variable());
    }

    #[test]
    fn the_exact_upright_face_wins_over_a_variable_one() {
        let faces = [face("Inter", (50.0, 210.0), false), face("Inter", (80.0, 80.0), true), face("Inter", (100.0, 100.0), false), face("Inter", (80.0, 80.0), false)];
        assert_eq!(best(&faces, "inter", 80.0), Some(&faces[3]));
        assert_eq!(best(&faces, "Inter", 100.0), Some(&faces[2]));
        assert_eq!(best(&faces, "Inter", 180.0), Some(&faces[0]));
        assert_eq!(best(&faces, "Other", 80.0), None);
    }

    /// Helvetica Neue : son Condensed Bold, de la même famille, ne passe pas pour le gras.
    #[test]
    fn a_condensed_face_never_wins_over_a_normal_one() {
        let mut condensed = face("Helvetica Neue", (200.0, 200.0), false);
        condensed.normal_width = false;
        let faces = [condensed, face("Helvetica Neue", (100.0, 100.0), false)];
        assert_eq!(best(&faces, "Helvetica Neue", 200.0), Some(&faces[1]));
        assert!(!parse_face("H\t/f/h.ttc\t0\t200\t0\t0\t75").unwrap().normal_width);
        assert!(parse_face("H\t/f/h.ttc\t0\t200\t0\t0\t100").unwrap().normal_width);
    }

    /// macOS : les touches ⌘ ⌥ ⇧ ont un glyphe (Apple Symbols, ajoutée en recours).
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_key_symbols_have_glyphs() {
        let data = std::fs::read("/System/Library/Fonts/Apple Symbols.ttf").unwrap();
        let face = ttf_parser::Face::parse(&data, 0).unwrap();
        for c in ['⌘', '⌥', '⇧'] {
            assert!(face.glyph_index(c).is_some(), "{c}");
        }
    }

    #[test]
    fn a_proportional_font_is_never_listed_as_monospace() {
        let definitions = FontDefinitions::default();
        let bytes = |name: &str| (*definitions.font_data[name].font).as_ref().to_vec();
        assert!(is_fixed_width(&bytes("Hack"), 0));
        assert!(!is_fixed_width(&bytes("Ubuntu-Light"), 0));
    }
}
