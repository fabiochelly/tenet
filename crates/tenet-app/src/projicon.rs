//! L'icône d'un projet : choisie (commande « Icône du projet… »), sinon trouvée dans le projet
//! (.idea/icon.svg comme IntelliJ, favicon, logo…), sinon le dossier. SVG, PNG, ICO, JPEG ou
//! WebP, rastérisée à la taille exacte où elle s'affiche et gardée en cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Context, Id, Rect, TextureHandle, TextureOptions, pos2};

const EXTS: [&str; 6] = ["svg", "png", "ico", "jpg", "jpeg", "webp"];
/// Une image plus lourde n'est pas une icône.
const MAX_BYTES: u64 = 4 << 20;

/// Les emplacements habituels, du plus sûr au moins sûr.
const USUAL: &[&str] = &[
    ".idea/icon.svg",
    ".idea/icon.png",
    "icon.svg",
    "logo.svg",
    "favicon.svg",
    "public/favicon.svg",
    "public/logo.svg",
    "public/icon.svg",
    "static/favicon.svg",
    "assets/logo.svg",
    "assets/icon.svg",
    "src/assets/logo.svg",
    "resources/icon.svg",
    "icon.png",
    "logo.png",
    "public/favicon.png",
    "public/logo.png",
    "assets/icon.png",
    "assets/logo.png",
    "favicon.ico",
    "public/favicon.ico",
    "static/favicon.ico",
];

/// L'icône trouvée d'elle-même dans le projet.
pub fn detect(root: &Path) -> Option<PathBuf> {
    USUAL.iter().map(|r| root.join(r)).find(|p| p.is_file() && std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_BYTES))
}

/// Les images du projet qui ressemblent à une icône (nom en icon, logo, favicon, brand…), à
/// trois niveaux au plus, hors dépendances : les SVG d'abord, les moins profondes d'abord.
pub fn candidates(root: &Path) -> Vec<PathBuf> {
    const SKIP: [&str; 9] = ["node_modules", "vendor", "target", "dist", "build", ".git", "coverage", "cache", "storage"];
    let mut found = Vec::new();
    let mut dirs = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0;
    while let Some((dir, depth)) = dirs.pop() {
        seen += 1;
        if seen > 600 || found.len() > 200 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                if depth < 3 && !SKIP.contains(&name.as_str()) && (!name.starts_with('.') || name == ".idea" || name == ".github") {
                    dirs.push((e.path(), depth + 1));
                }
            } else if kind.is_file() {
                let ext = name.rsplit('.').next().unwrap_or("");
                let iconish = ["icon", "logo", "favicon", "brand", "mark", "emblem", "app"].iter().any(|w| name.contains(w));
                if EXTS.contains(&ext) && iconish && e.metadata().is_ok_and(|m| m.len() <= MAX_BYTES) {
                    found.push((e.path(), depth));
                }
            }
        }
    }
    found.sort_by_key(|(p, depth)| (!p.extension().is_some_and(|x| x.eq_ignore_ascii_case("svg")), *depth, p.clone()));
    found.into_iter().map(|(p, _)| p).collect()
}

/// Le choix enregistré pour un projet : un chemin, ou "" pour « pas d'icône » (le dossier).
/// Absent : détectée.
pub fn resolve(choice: Option<&String>, root: &Path) -> Option<PathBuf> {
    match choice {
        Some(c) if c.is_empty() => None,
        Some(c) => Some(PathBuf::from(c)).filter(|p| p.is_file()),
        None => detect(root),
    }
}

/// Image décodée et mise à la taille `px` (carrée, proportions gardées, centrée).
fn rasterize(path: &Path, px: u32) -> Option<ColorImage> {
    if std::fs::metadata(path).ok()?.len() > MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let svg = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) || bytes.trim_ascii_start().starts_with(b"<");
    if svg {
        let hint = egui::SizeHint::Size { width: px, height: px, maintain_aspect_ratio: true };
        return egui_extras::image::load_svg_bytes_with_size(&bytes, hint, &Default::default()).ok();
    }
    let img = image::load_from_memory(&bytes).ok()?;
    let img = img.resize(px, px, image::imageops::FilterType::Lanczos3).to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// Une icône : en cours de rastérisation (sur un autre fil), ou faite (None : illisible).
#[derive(Clone)]
enum Slot {
    Pending,
    Ready(Option<TextureHandle>),
}

/// Les icônes rastérisées, par (fichier, pixels, date) ; et la date de chaque fichier, relue
/// au plus toutes les deux secondes (une icône dessinée à chaque image ne coûte plus un appel
/// au système de fichiers par image).
#[derive(Default)]
struct Icons {
    slots: HashMap<(PathBuf, u32, i64), Slot>,
    dates: HashMap<PathBuf, (std::time::Instant, i64)>,
}

type Cache = Arc<Mutex<Icons>>;

/// Le délai entre deux lectures de la date d'une icône.
const DATE_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

fn mtime(path: &Path) -> i64 {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// Dessine l'icône dans `rect` ; false si elle ne se lit pas (dessiner autre chose à la
/// place). La lecture et la rastérisation (une dizaine de millisecondes pour un SVG) se font
/// sur un autre fil : en attendant, rien n'est dessiné à sa place (true), l'image suivante la
/// montre.
pub fn paint(ctx: &Context, painter: &egui::Painter, path: &Path, rect: Rect) -> bool {
    let px = (rect.width().max(rect.height()) * ctx.pixels_per_point()).ceil() as u32;
    let cache = ctx.data_mut(|d| d.get_temp_mut_or_default::<Cache>(Id::unique("project-icons")).clone());
    let tex = {
        let mut c = cache.lock().unwrap();
        let date = match c.dates.get(path) {
            Some((at, date)) if at.elapsed() < DATE_EVERY => *date,
            _ => {
                let date = mtime(path);
                c.dates.insert(path.to_path_buf(), (std::time::Instant::now(), date));
                date
            }
        };
        let key = (path.to_path_buf(), px, date);
        match c.slots.get(&key) {
            Some(Slot::Ready(t)) => t.clone(),
            Some(Slot::Pending) => return true,
            None => {
                c.slots.insert(key.clone(), Slot::Pending);
                let (ctx2, cache2, owned) = (ctx.clone(), cache.clone(), path.to_path_buf());
                let spawned = std::thread::Builder::new().name("icone-projet".into()).spawn(move || {
                    let tex = rasterize(&owned, px).map(|img| ctx2.load_texture(format!("project-icon-{}-{px}", owned.display()), img, TextureOptions::LINEAR));
                    cache2.lock().unwrap().slots.insert(key, Slot::Ready(tex));
                    ctx2.request_repaint();
                });
                if spawned.is_err() {
                    c.slots.remove(&(path.to_path_buf(), px, date));
                    return false;
                }
                return true;
            }
        }
    };
    let Some(tex) = tex else { return false };
    let [w, h] = tex.resolution();
    let scale = (rect.width() / w as f32).min(rect.height() / h as f32);
    let size = egui::vec2(w as f32 * scale, h as f32 * scale);
    painter.image(tex.id(), Rect::from_center_size(rect.center(), size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    true
}

/// L'icône pour la fenêtre (barre des tâches, Dock), 128 pixels.
pub fn window_icon(path: &Path) -> Option<egui::IconData> {
    let img = rasterize(path, 128)?;
    let [w, h] = img.resolution();
    let rgba = img.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    Some(egui::IconData { rgba, width: w as u32, height: h as u32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_and_lists() {
        let root = std::env::temp_dir().join(format!("tenet-projicon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("public")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        std::fs::write(root.join("public/favicon.svg"), svg).unwrap();
        std::fs::write(root.join("node_modules/x/logo.svg"), svg).unwrap();
        std::fs::write(root.join("public/brand.png"), b"not really").unwrap();
        assert_eq!(detect(&root), Some(root.join("public/favicon.svg")));
        assert_eq!(candidates(&root), [root.join("public/favicon.svg"), root.join("public/brand.png")]);
        assert_eq!(resolve(Some(&String::new()), &root), None);
        assert_eq!(resolve(None, &root), Some(root.join("public/favicon.svg")));
        let img = rasterize(&root.join("public/favicon.svg"), 32).unwrap();
        assert_eq!(img.resolution(), [32, 32]);
        assert!(rasterize(&root.join("public/brand.png"), 32).is_none());
        assert!(window_icon(&root.join("public/favicon.svg")).is_some_and(|i| i.width == 128));
        let _ = std::fs::remove_dir_all(&root);
    }
}
