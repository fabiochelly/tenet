//! Les emoji en couleur dans l'éditeur. egui ne dessine que des contours monochromes : un ✅
//! sortirait en coche grise. On prend donc l'image du caractère dans la police couleur du
//! système (Noto Color Emoji, des PNG intégrés) et on la peint à la place du glyphe, laissé
//! transparent pendant la mise en page (il garde sa largeur).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use egui::{Color32, ColorImage, Context, TextureHandle, TextureOptions};

/// La police couleur du système, avec des images (PNG) : Noto Color Emoji (Linux), Apple Color
/// Emoji (macOS). Windows n'en a pas (Segoe UI Emoji est vectorielle) : la fenêtre des outils
/// propose de télécharger Noto Color Emoji.
/// Sous Linux, elle vient du catalogue de fontconfig déjà lu pour les polices (pas de fc-match
/// à lancer) ; `fc-match` ne sert que si le catalogue n'est pas encore lu.
pub fn system_font() -> Option<std::path::PathBuf> {
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(not(any(windows, target_os = "macos")))]
    match crate::fonts::color_emoji_file() {
        Some(found) => candidates.extend(found.map(|p| p.to_string_lossy().into_owned())),
        None => {
            if let Ok(out) = std::process::Command::new("fc-match").args(["-f", "%{file}", "Noto Color Emoji"]).output() {
                candidates.push(String::from_utf8_lossy(&out.stdout).trim().to_string());
            }
        }
    }
    candidates.extend(["/usr/share/fonts/noto/NotoColorEmoji.ttf", "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf", "/System/Library/Fonts/Apple Color Emoji.ttc"].map(String::from));
    candidates
        .into_iter()
        .filter(|p| {
            let l = p.to_ascii_lowercase();
            l.contains("coloremoji") || l.contains("color emoji")
        })
        .map(std::path::PathBuf::from)
        .find(|p| p.is_file())
}

/// La police couleur, ouverte une fois (None : absente) : celle téléchargée par Tenet, sinon
/// celle du système. Projetée en mémoire plutôt que lue (Apple Color Emoji pèse 180 Mo, seules
/// les images dessinées sont chargées), et analysée une seule fois : `wanted` est appelé pour
/// chaque caractère non ASCII mis en page.
fn face() -> Option<&'static ttf_parser::Face<'static>> {
    static FACE: OnceLock<Option<ttf_parser::Face<'static>>> = OnceLock::new();
    FACE.get_or_init(|| {
        let own = crate::tools::fonts_dir().join("font-emoji/NotoColorEmoji.ttf");
        let file = std::fs::File::open(Some(own).filter(|p| p.is_file()).or_else(system_font)?).ok()?;
        // SAFETY: lecture seule ; une police remplacée l'est par un nouveau fichier.
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        // Gardée jusqu'à la fin du programme (une seule fois) : la `Face` y renvoie.
        let bytes: &'static [u8] = Box::leak(Box::new(map));
        ttf_parser::Face::parse(bytes, 0).ok()
    })
    .as_ref()
}

/// Caractères affichés en emoji par défaut, sous U+1F000 (les autres, comme ✔ ou ☺, restent
/// des symboles de texte, sauf s'ils sont suivis de U+FE0F).
const PRESENTATION: &[char] = &[
    '⌚', '⌛', '⏩', '⏪', '⏫', '⏬', '⏰', '⏳', '◽', '◾', '☔', '☕', '♈', '♉', '♊', '♋', '♌', '♍', '♎', '♏', '♐', '♑', '♒', '♓', '♿', '⚓', '⚡', '⚪', '⚫',
    '⚽', '⚾', '⛄', '⛅', '⛎', '⛔', '⛪', '⛲', '⛳', '⛵', '⛺', '⛽', '✅', '✊', '✋', '✨', '❌', '❎', '❓', '❔', '❕', '❗', '➕', '➖', '➗', '➰', '➿', '⬛',
    '⬜', '⭐', '⭕',
];

/// Ce caractère (suivi de `next`) se dessine en emoji couleur.
pub fn wanted(c: char, next: Option<char>) -> bool {
    let emoji_like = c as u32 >= 0x1F000 || PRESENTATION.contains(&c) || (next == Some('\u{FE0F}') && c as u32 >= 0x2000);
    emoji_like && glyph(c).is_some()
}

fn glyph(c: char) -> Option<ttf_parser::GlyphId> {
    face()?.glyph_index(c)
}

/// L'image de l'emoji, en texture (mise en cache ; None : pas d'image).
pub fn texture(ctx: &Context, c: char) -> Option<TextureHandle> {
    static CACHE: OnceLock<Mutex<HashMap<char, Option<TextureHandle>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().ok()?.get(&c) {
        return t.clone();
    }
    let made = (|| {
        let face = face()?;
        let img = face.glyph_raster_image(face.glyph_index(c)?, 128)?;
        if img.format != ttf_parser::RasterImageFormat::PNG {
            return None;
        }
        let rgba = image::load_from_memory(img.data).ok()?.to_rgba8();
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        let pixels: Vec<Color32> = rgba.pixels().map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3])).collect();
        Some(ctx.load_texture(format!("emoji-{}", c as u32), ColorImage::new([w, h], pixels), TextureOptions::LINEAR))
    })();
    if let Ok(mut m) = cache.lock() {
        m.insert(c, made.clone());
    }
    made
}
