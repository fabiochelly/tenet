//! Les fichiers qui ne sont pas du texte : une image s'affiche (ajustée à l'onglet, molette pour
//! zoomer autour du pointeur, glisser pour déplacer, double-clic : ajusté ↔ 100 %) ; une archive
//! zip montre son contenu (noms, tailles, dates), sans rien extraire ; un autre binaire, son
//! type, sa taille et ses premiers octets. « Ouvrir comme texte » reste possible.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

use egui::{Align2, Color32, ColorImage, FontId, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2};

use crate::filemeta;
use crate::i18n::{t, tr};
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Zip,
    Binary,
}

const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"];
const ZIP_EXT: &[&str] = &["zip", "jar", "war", "ear", "apk", "aar", "whl", "nupkg", "vsix", "epub", "docx", "pptx", "odt", "odp", "xpi", "phar"];
/// Octets lus pour reconnaître un binaire : un NUL dans ce début suffit.
const SNIFF: usize = 8192;

/// Où s'ouvre `path` : `None` dans l'éditeur (du texte), sinon dans cette vue. Les tableaux
/// (xlsx, ods…) restent à la grille.
pub fn route(path: &Path) -> Option<Kind> {
    if crate::sheet::is_table(path) {
        return None;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if IMAGE_EXT.contains(&ext.as_str()) {
        return Some(Kind::Image);
    }
    if ZIP_EXT.contains(&ext.as_str()) {
        return Some(Kind::Zip);
    }
    let head = read_head(path, SNIFF)?;
    sniff(&head)
}

fn read_head(path: &Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(n);
    f.by_ref().take(n as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Le genre d'un fichier d'après ses premiers octets ; `None` : du texte.
fn sniff(head: &[u8]) -> Option<Kind> {
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Some(Kind::Zip);
    }
    if image::guess_format(head).is_ok_and(|f| matches!(f, image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::Gif | image::ImageFormat::WebP | image::ImageFormat::Bmp)) {
        return Some(Kind::Image);
    }
    // UTF-16 (avec BOM) : du texte, plein de NUL.
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return None;
    }
    head.contains(&0).then_some(Kind::Binary)
}

/// Le type d'un binaire, d'après sa signature.
fn describe(head: &[u8]) -> &'static str {
    const MAGIC: &[(&[u8], &str)] = &[
        (b"%PDF", "PDF"),
        (b"\x7fELF", "ELF (exécutable Linux)"),
        (b"MZ", "PE (exécutable Windows)"),
        (b"\xcf\xfa\xed\xfe", "Mach-O (exécutable macOS)"),
        (b"\xca\xfe\xba\xbe", "Mach-O universel ou classe Java"),
        (b"\x1f\x8b", "gzip"),
        (b"7z\xbc\xaf\x27\x1c", "7-Zip"),
        (b"Rar!", "RAR"),
        (b"\xfd7zXZ", "xz"),
        (b"BZh", "bzip2"),
        (b"\x28\xb5\x2f\xfd", "zstd"),
        (b"\0asm", "WebAssembly"),
        (b"SQLite format 3\0", "SQLite"),
        (b"wOFF", "WOFF"),
        (b"wOF2", "WOFF2"),
        (b"OTTO", "OpenType"),
        (b"\0\x01\0\0", "TrueType"),
        (b"ttcf", "Collection TrueType"),
        (b"ID3", "MP3"),
        (b"OggS", "Ogg"),
        (b"fLaC", "FLAC"),
        (b"\x1a\x45\xdf\xa3", "Matroska / WebM"),
        (b"\0\0\x01\0", "Icône Windows"),
    ];
    if head.len() > 262 && &head[257..262] == b"ustar" {
        return "tar";
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return "MP4 / QuickTime";
    }
    MAGIC.iter().find(|(m, _)| head.starts_with(m)).map_or("Binaire", |(_, d)| d)
}

struct ZipEntry {
    name: String,
    size: u64,
    compressed: u64,
    date: String,
    dir: bool,
}

struct ZipListing {
    entries: Vec<ZipEntry>,
    comment: String,
}

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

enum Content {
    Image { slot: Slot<(ColorImage, [u32; 2], &'static str)>, tex: Option<(TextureHandle, [u32; 2], &'static str)>, error: Option<String> },
    Zip { slot: Slot<ZipListing>, listing: Option<Result<ZipListing, String>>, filter: String },
    Binary { head: Vec<u8> },
}

pub struct MediaTab {
    pub path: PathBuf,
    pub kind: Kind,
    content: Content,
    size: u64,
    modified: i64,
    checked: Instant,
    /// Image : zoom (pixels d'écran par pixel), None : ajustée à l'onglet ; décalage du centre.
    zoom: Option<f32>,
    offset: egui::Vec2,
    /// Demandes à l'application : rouvrir dans l'éditeur.
    pub open_as_text: bool,
}

fn spawn<T: Send + 'static>(ctx: &egui::Context, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Slot<T> {
    let slot: Slot<T> = Default::default();
    let (s, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let r = work();
        *s.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    slot
}

fn stat(path: &Path) -> (u64, i64) {
    std::fs::metadata(path).map_or((0, 0), |m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)))
}

impl MediaTab {
    pub fn open(path: PathBuf, kind: Kind, ctx: &egui::Context) -> Self {
        let (size, modified) = stat(&path);
        let content = Self::load(&path, kind, ctx);
        Self { path, kind, content, size, modified, checked: Instant::now(), zoom: None, offset: egui::Vec2::ZERO, open_as_text: false }
    }

    fn load(path: &Path, kind: Kind, ctx: &egui::Context) -> Content {
        let path = path.to_path_buf();
        match kind {
            Kind::Image => {
                let max = ctx.input(|i| i.max_texture_side).max(2048) as u32;
                Content::Image { slot: spawn(ctx, move || load_image(&path, max)), tex: None, error: None }
            }
            Kind::Zip => Content::Zip { slot: spawn(ctx, move || list_zip(&path)), listing: None, filter: String::new() },
            Kind::Binary => Content::Binary { head: read_head(&path, SNIFF).unwrap_or_default() },
        }
    }

    pub fn title(&self) -> String {
        self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    /// Le fichier a changé sur le disque (vérifié au plus une fois par seconde) : relu.
    fn recheck(&mut self, ctx: &egui::Context) {
        if self.checked.elapsed().as_secs() < 1 {
            return;
        }
        self.checked = Instant::now();
        let now = stat(&self.path);
        if now != (self.size, self.modified) {
            (self.size, self.modified) = now;
            self.content = Self::load(&self.path, self.kind, ctx);
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.recheck(&ctx);
        let full = ui.available_rect_before_wrap();
        ui.painter().rect_filled(full, 0.0, theme::FIELD);
        let bar_h = 30.0;
        let body = Rect::from_min_max(full.min, pos2(full.max.x, full.max.y - bar_h));
        let bar = Rect::from_min_max(pos2(full.min.x, body.max.y), full.max);
        let mut info: Vec<String> = Vec::new();
        match &mut self.content {
            Content::Image { slot, tex, error } => {
                if let Some(r) = slot.lock().unwrap().take() {
                    match r {
                        Ok((img, dims, format)) => *tex = Some((ctx.load_texture(format!("media-{}", self.path.display()), img, TextureOptions { magnification: egui::TextureFilter::Nearest, minification: egui::TextureFilter::Linear, ..Default::default() }), dims, format)),
                        Err(e) => *error = Some(e),
                    }
                }
                match (tex.as_ref(), error.as_ref()) {
                    (Some((tex, dims, format)), _) => {
                        let zoom = image_view(ui, body, tex, *dims, &mut self.zoom, &mut self.offset);
                        info.push(format!("{} × {}", dims[0], dims[1]));
                        info.push(format.to_string());
                        info.push(format!("{:.0} %", zoom * 100.0));
                    }
                    (None, Some(e)) => centered(ui, body, &tr!("Image illisible : {}", e), theme::DANGER),
                    (None, None) => {
                        centered(ui, body, t("Chargement…"), theme::MUTED);
                    }
                }
            }
            Content::Zip { slot, listing, filter } => {
                if let Some(r) = slot.lock().unwrap().take() {
                    *listing = Some(r);
                }
                match listing {
                    Some(Ok(l)) => {
                        let files = l.entries.iter().filter(|e| !e.dir).count();
                        let total: u64 = l.entries.iter().map(|e| e.size).sum();
                        info.push(tr!("{} fichier(s)", files));
                        info.push(tr!("{} décompressé", filemeta::size(total)));
                        if total > 0 {
                            info.push(tr!("compression {} %", 100 - (self.size * 100 / total.max(1)).min(100)));
                        }
                        zip_view(ui, body, l, filter);
                    }
                    Some(Err(e)) => centered(ui, body, &tr!("Archive illisible : {}", e), theme::DANGER),
                    None => centered(ui, body, t("Lecture de l'archive…"), theme::MUTED),
                }
            }
            Content::Binary { head } => {
                info.push(t(describe(head)).to_string());
                binary_view(ui, body, head, self.size);
            }
        }
        // ---- barre du bas : infos, puis les actions à droite
        let painter = ui.painter();
        painter.rect_filled(bar, 0.0, theme::SOLID);
        painter.hline(bar.x_range(), bar.min.y, egui::Stroke::new(1.0, theme::BORDER));
        info.push(filemeta::size(self.size));
        if self.modified > 0 {
            info.push(filemeta::date(self.modified));
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(8.0, 3.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        let small = |s: &str| RichText::new(s).size(12.0);
        if child.button(small(t("Ouvrir avec l'application du système"))).clicked() {
            let _ = crate::platform::open_url(&self.path.to_string_lossy());
        }
        if self.kind != Kind::Image && child.button(small(t("Ouvrir comme texte"))).clicked() {
            self.open_as_text = true;
        }
        if self.kind == Kind::Image && self.zoom.is_some() && child.button(small(t("Ajuster"))).clicked() {
            self.zoom = None;
            self.offset = egui::Vec2::ZERO;
        }
        // Les infos, coupées avant les boutons.
        let left = Rect::from_min_max(bar.min, pos2(child.min_rect().min.x - 12.0, bar.max.y));
        ui.painter_at(left).text(pos2(bar.min.x + 12.0, bar.center().y), Align2::LEFT_CENTER, info.join("  ·  "), FontId::proportional(12.0), theme::MUTED);
    }
}

fn centered(ui: &Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), color);
}

fn load_image(path: &Path, max: u32) -> Result<(ColorImage, [u32; 2], &'static str), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let format = image::guess_format(&bytes).map_err(|e| e.to_string())?;
    let img = image::load_from_memory_with_format(&bytes, format).map_err(|e| e.to_string())?;
    let dims = [img.width(), img.height()];
    let img = if img.width() > max || img.height() > max { img.thumbnail(max, max) } else { img };
    let rgba = img.to_rgba8();
    let name = match format {
        image::ImageFormat::Png => "PNG",
        image::ImageFormat::Jpeg => "JPEG",
        image::ImageFormat::Gif => "GIF",
        image::ImageFormat::WebP => "WebP",
        image::ImageFormat::Bmp => "BMP",
        image::ImageFormat::Ico => "ICO",
        _ => "Image",
    };
    Ok((ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()), dims, name))
}

/// L'image dans `rect` : damier sous la transparence, molette pour zoomer autour du pointeur,
/// glisser pour déplacer, double-clic pour passer d'ajusté à 100 %. Rend le zoom affiché.
fn image_view(ui: &mut Ui, rect: Rect, tex: &TextureHandle, dims: [u32; 2], zoom: &mut Option<f32>, offset: &mut egui::Vec2) -> f32 {
    let ppp = ui.ctx().pixels_per_point();
    let size = vec2(dims[0] as f32, dims[1] as f32) / ppp;
    let area = rect.shrink(16.0);
    // Ajustée : jamais agrandie au-delà de 100 % (pixels physiques).
    let fit = (area.width() / size.x).min(area.height() / size.y).min(1.0);
    let resp = ui.interact(rect, ui.scope_id().with("media-image"), Sense::click_and_drag());
    let mut z = zoom.unwrap_or(fit);
    if resp.hovered() {
        // La molette (par crans) zoome ; le pavé tactile (en points) déplace, et son pincement
        // zoome, comme Ctrl-molette (qu'egui donne déjà en zoom).
        let (notches, pan, pinch) = ui.input(|i| {
            let (mut notches, mut pan) = (0.0, egui::Vec2::ZERO);
            for e in &i.events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e
                    && !modifiers.command
                {
                    match unit {
                        egui::MouseWheelUnit::Point => pan += *delta,
                        _ => notches += delta.y + delta.x,
                    }
                }
            }
            (notches, pan, i.zoom_delta())
        });
        if pan != egui::Vec2::ZERO {
            *offset += pan;
            zoom.get_or_insert(z);
        }
        let factor = if pinch != 1.0 { pinch } else { 1.15f32.powf(notches) };
        if factor != 1.0 {
            let new = (z * factor).clamp(0.02, 64.0);
            // Le point sous le pointeur reste en place.
            if let Some(p) = resp.hover_pos() {
                let from_center = p - rect.center() - *offset;
                *offset -= from_center * (new / z - 1.0);
            }
            z = new;
            *zoom = Some(z);
        }
    }
    if resp.dragged() {
        *offset += resp.drag_delta();
        zoom.get_or_insert(z);
    }
    if resp.double_clicked() {
        *zoom = if zoom.is_some() { None } else { Some(1.0) };
        *offset = egui::Vec2::ZERO;
        z = zoom.unwrap_or(fit);
    }
    let shown = Rect::from_center_size(rect.center() + *offset, size * z);
    let painter = ui.painter_at(rect);
    // Damier : la transparence se voit.
    let visible = shown.intersect(rect);
    if visible.is_positive() {
        let cell = 8.0;
        let (a, b) = (Color32::from_gray(58), Color32::from_gray(44));
        painter.rect_filled(visible, 0.0, a);
        // Seulement les cases visibles, alignées sur le coin de l'image.
        let first = ((visible.min - shown.min) / cell).floor();
        let last = ((visible.max - shown.min) / cell).ceil();
        for row in first.y as i64..last.y as i64 {
            for col in first.x as i64..last.x as i64 {
                if (row + col) % 2 == 0 {
                    let at = shown.min + vec2(col as f32, row as f32) * cell;
                    painter.rect_filled(Rect::from_min_size(at, vec2(cell, cell)).intersect(visible), 0.0, b);
                }
            }
        }
    }
    painter.image(tex.id(), shown, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    if resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    // Le zoom en pixels physiques : 100 % = un pixel de l'image par pixel de l'écran.
    z
}

fn list_zip(path: &Path) -> Result<ZipListing, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let comment = String::from_utf8_lossy(zip.comment()).into_owned();
    let mut entries = Vec::with_capacity(zip.len());
    for i in 0..zip.len() {
        let Ok(f) = zip.by_index_raw(i) else { continue };
        let name = f.name().map(|n| n.into_owned()).unwrap_or_else(|_| format!("#{i}"));
        let date = f.last_modified().map(|d| format!("{:04}-{:02}-{:02} {:02}:{:02}", d.year(), d.month(), d.day(), d.hour(), d.minute())).unwrap_or_default();
        entries.push(ZipEntry { name, size: f.size(), compressed: f.compressed_size(), date, dir: f.is_dir() });
    }
    Ok(ZipListing { entries, comment })
}

fn zip_view(ui: &mut Ui, rect: Rect, listing: &ZipListing, filter: &mut String) {
    let inner = rect.shrink(12.0);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
    let ui = &mut child;
    ui.add(egui::TextEdit::singleline(filter).hint_text(t("Filtrer les fichiers…")).desired_width(320.0).margin(vec2(8.0, 5.0)));
    if !listing.comment.trim().is_empty() {
        ui.label(RichText::new(listing.comment.trim()).size(12.0).color(theme::MUTED));
    }
    ui.add_space(6.0);
    let needle = filter.to_lowercase();
    let rows: Vec<&ZipEntry> = listing.entries.iter().filter(|e| !e.dir && (needle.is_empty() || e.name.to_lowercase().contains(&needle))).collect();
    let row_h = 22.0;
    // Étroit : la colonne « Compressé » s'efface.
    let packed_w = if ui.available_width() > 620.0 { 90.0 } else { 0.0 };
    let (size_w, date_w) = (80.0, 136.0);
    let font = FontId::proportional(13.0);
    let mono = FontId::monospace(12.0);
    // En-tête
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
    let p = ui.painter();
    let cols = |r: Rect| (r.max.x - date_w - packed_w - size_w, r.max.x - date_w - packed_w, r.max.x - date_w, r.max.x);
    let (_, c2, c3, _) = cols(head);
    let small = FontId::proportional(11.5);
    p.text(pos2(head.min.x + 6.0, head.center().y), Align2::LEFT_CENTER, t("Nom"), small.clone(), theme::FAINT);
    p.text(pos2(c2 - 10.0, head.center().y), Align2::RIGHT_CENTER, t("Taille"), small.clone(), theme::FAINT);
    if packed_w > 0.0 {
        p.text(pos2(c3 - 10.0, head.center().y), Align2::RIGHT_CENTER, t("Compressé"), small.clone(), theme::FAINT);
    }
    p.text(pos2(c3 + 10.0, head.center().y), Align2::LEFT_CENTER, t("Modifié"), small, theme::FAINT);
    p.hline(head.x_range(), head.max.y, egui::Stroke::new(1.0, theme::BORDER));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
        for i in range {
            let e = rows[i];
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(r, 3.0, theme::RAISE);
            } else if i % 2 == 1 {
                p.rect_filled(r, 0.0, Color32::from_white_alpha(4));
            }
            let (c1, c2, c3, _) = cols(r);
            let name_rect = Rect::from_min_max(r.min, pos2(c1 - 8.0, r.max.y));
            // Le nom du fichier d'abord, en clair ; son dossier ensuite, atténué (coupé s'il le faut).
            let (dir, file) = e.name.rsplit_once('/').map_or(("", e.name.as_str()), |(d, f)| (d, f));
            let mut job = egui::text::LayoutJob::default();
            job.append(file, 0.0, egui::TextFormat::simple(font.clone(), theme::TEXT));
            if !dir.is_empty() {
                job.append(dir, 10.0, egui::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
            }
            job.wrap = egui::text::TextWrapping::truncate_at_width(name_rect.width() - 6.0);
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            p.galley(pos2(r.min.x + 6.0, r.center().y - galley.size().y / 2.0), galley, theme::TEXT);
            p.text(pos2(c2 - 10.0, r.center().y), Align2::RIGHT_CENTER, filemeta::size(e.size), mono.clone(), theme::MUTED);
            if packed_w > 0.0 {
                p.text(pos2(c3 - 10.0, r.center().y), Align2::RIGHT_CENTER, filemeta::size(e.compressed), mono.clone(), theme::FAINT);
            }
            p.text(pos2(c3 + 10.0, r.center().y), Align2::LEFT_CENTER, &e.date, mono.clone(), theme::FAINT);
            if resp.hovered() {
                resp.on_hover_text(&e.name);
            }
        }
    });
}

fn binary_view(ui: &mut Ui, rect: Rect, head: &[u8], size: u64) {
    let inner = rect.shrink(16.0);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
    let ui = &mut child;
    ui.label(RichText::new(tr!("Fichier binaire : {}", t(describe(head)))).size(15.0).color(theme::TEXT));
    ui.label(RichText::new(t("Il ne s'ouvre pas dans l'éditeur. Voici ses premiers octets.")).size(12.5).color(theme::MUTED));
    ui.add_space(10.0);
    let shown = &head[..head.len().min(1024)];
    let mut text = String::new();
    for (n, chunk) in shown.chunks(16).enumerate() {
        let hex: Vec<String> = (0..16).map(|i| chunk.get(i).map_or_else(|| "  ".into(), |b| format!("{b:02x}"))).collect();
        let ascii: String = chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '·' }).collect();
        text.push_str(&format!("{:08x}  {}  {}  {}\n", n * 16, hex[..8].join(" "), hex[8..].join(" "), ascii));
    }
    if (shown.len() as u64) < size {
        text.push('…');
    }
    egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
        ui.label(RichText::new(text).font(FontId::monospace(12.5)).color(theme::MUTED));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_text_images_archives_and_binaries() {
        assert_eq!(sniff(b"fn main() {}\n"), None);
        assert_eq!(sniff(b"\xff\xfeh\0e\0l\0l\0o\0"), None);
        assert_eq!(sniff(b"PK\x03\x04rest"), Some(Kind::Zip));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some(Kind::Image));
        assert_eq!(sniff(b"\x7fELF\x02\x01\x01\0\0\0"), Some(Kind::Binary));
        assert_eq!(describe(b"\x7fELF\x02"), "ELF (exécutable Linux)");
        assert_eq!(describe(b"%PDF-1.7"), "PDF");
    }

    #[test]
    fn routes_by_extension_then_content() {
        let dir = std::env::temp_dir().join(format!("tenet-media-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("a.bin");
        std::fs::write(&text, "plain text").unwrap();
        let bin = dir.join("b.dat");
        std::fs::write(&bin, b"\x00\x01\x02").unwrap();
        assert_eq!(route(Path::new("x/photo.JPG")), Some(Kind::Image));
        assert_eq!(route(Path::new("x/lib.jar")), Some(Kind::Zip));
        assert_eq!(route(Path::new("x/t.xlsx")), None);
        assert_eq!(route(&text), None);
        assert_eq!(route(&bin), Some(Kind::Binary));
        std::fs::remove_dir_all(&dir).ok();
    }
}
