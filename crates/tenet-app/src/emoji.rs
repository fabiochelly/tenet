//! Les emoji en couleur dans l'éditeur. egui ne dessine que des contours monochromes : un ✅
//! sortirait en coche grise. On prend donc l'image du caractère dans la police couleur du
//! système (Noto Color Emoji, des PNG intégrés) et on la peint à la place du glyphe, laissé
//! transparent pendant la mise en page (il garde sa largeur).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use egui::{Color32, ColorImage, Context, TextureHandle, TextureOptions};

/// La police couleur, lue une fois (None : absente).
fn font() -> Option<&'static [u8]> {
    static FONT: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    FONT.get_or_init(|| {
        let out = std::process::Command::new("fc-match").args(["-f", "%{file}", "Noto Color Emoji"]).output().ok()?;
        let path = String::from_utf8(out.stdout).ok()?;
        let candidates = [path.trim().to_string(), "/usr/share/fonts/noto/NotoColorEmoji.ttf".into(), "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf".into()];
        candidates.iter().filter(|p| p.to_ascii_lowercase().contains("coloremoji")).find_map(|p| std::fs::read(p).ok())
    })
    .as_deref()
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
    let face = ttf_parser::Face::parse(font()?, 0).ok()?;
    face.glyph_index(c)
}

/// L'image de l'emoji, en texture (mise en cache ; None : pas d'image).
pub fn texture(ctx: &Context, c: char) -> Option<TextureHandle> {
    static CACHE: OnceLock<Mutex<HashMap<char, Option<TextureHandle>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(t) = cache.lock().ok()?.get(&c) {
        return t.clone();
    }
    let made = (|| {
        let face = ttf_parser::Face::parse(font()?, 0).ok()?;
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
