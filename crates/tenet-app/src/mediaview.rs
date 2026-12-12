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
pub(crate) fn describe(head: &[u8]) -> &'static str {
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
    /// Nombre de fichiers et taille décompressée totale, comptés une fois.
    files: usize,
    total: u64,
}

/// Les entrées affichées pour un filtre : (filtre, indices), recalculées quand il change.
type Shown = Option<(String, Vec<u32>)>;

type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

enum Content {
    Image { slot: Slot<(ColorImage, [u32; 2], &'static str)>, tex: Option<(TextureHandle, [u32; 2], &'static str)>, error: Option<String> },
    Zip { slot: Slot<ZipListing>, listing: Option<Result<ZipListing, String>>, filter: String, shown: Shown },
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
    /// Archive : l'entrée double-cliquée, à extraire et ouvrir.
    pub open_entry: Option<String>,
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
        Self { path, kind, content, size, modified, checked: Instant::now(), zoom: None, offset: egui::Vec2::ZERO, open_as_text: false, open_entry: None }
    }

    fn load(path: &Path, kind: Kind, ctx: &egui::Context) -> Content {
        let path = path.to_path_buf();
        match kind {
            Kind::Image => {
                let max = ctx.input(|i| i.max_texture_side).max(2048) as u32;
                Content::Image { slot: spawn(ctx, move || load_image(&path, max)), tex: None, error: None }
            }
            Kind::Zip => Content::Zip { slot: spawn(ctx, move || list_zip(&path)), listing: None, filter: String::new(), shown: None },
            Kind::Binary => Content::Binary { head: read_head(&path, SNIFF).unwrap_or_default() },
        }
    }

    /// Le filtre d'une archive (banc d'essai).
    #[cfg(test)]
    pub fn set_filter(&mut self, text: &str) {
        if let Content::Zip { filter, .. } = &mut self.content {
            *filter = text.to_string();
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
            Content::Zip { slot, listing, filter, shown } => {
                if let Some(r) = slot.lock().unwrap().take() {
                    *listing = Some(r);
                    *shown = None;
                }
                match listing {
                    Some(Ok(l)) => {
                        let total = l.total;
                        info.push(tr!("{} fichier(s)", l.files));
                        info.push(tr!("{} décompressé", filemeta::size(total)));
                        if total > 0 {
                            info.push(tr!("compression {} %", 100 - (self.size as u128 * 100 / total.max(1) as u128).min(100)));
                        }
                        zip_view(ui, body, l, filter, shown, &mut self.open_entry);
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

/// Côté maximal de la texture d'une image : au-delà, une réduction (l'envoi au processeur
/// graphique d'une texture de 36 mégapixels coûte une image entière à l'écran).
const TEXTURE_MAX: u32 = 4096;
/// Mémoire au plus pour décoder une image : une image qui annonce davantage (60 000 × 60 000,
/// une « bombe » de quelques Ko) est refusée avant toute allocation.
const DECODE_MAX: u64 = 512 << 20;

fn load_image(path: &Path, max: u32) -> Result<(ColorImage, [u32; 2], &'static str), String> {
    // Lue depuis le disque au fil du décodage : un fichier énorme n'est pas chargé en entier.
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    let format = reader.format().ok_or_else(|| t("format inconnu").to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(DECODE_MAX);
    reader.limits(limits);
    let dims = reader.into_dimensions().map_err(|e| e.to_string())?;
    if dims.0 as u64 * dims.1 as u64 * 4 > DECODE_MAX {
        return Err(tr!("{} × {} pixels : trop grande pour être affichée", dims.0, dims.1));
    }
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    reader.set_format(format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(DECODE_MAX);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    let dims = [img.width(), img.height()];
    let max = max.min(TEXTURE_MAX);
    let img = if img.width() > max || img.height() > max { img.thumbnail(max, max) } else { img };
    let rgba = img.into_rgba8();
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
    let files = entries.iter().filter(|e| !e.dir).count();
    // Des tailles annoncées démesurées ne débordent pas.
    let total = entries.iter().fold(0u64, |t, e| t.saturating_add(e.size));
    Ok(ZipListing { entries, comment, files, total })
}

/// Les indices des fichiers (pas des dossiers) dont le nom contient `filter` (sans casse).
fn zip_filter(listing: &ZipListing, filter: &str) -> Vec<u32> {
    let needle = filter.to_lowercase();
    listing.entries.iter().enumerate().filter(|(_, e)| !e.dir && (needle.is_empty() || e.name.to_lowercase().contains(&needle))).map(|(i, _)| i as u32).collect()
}

/// Un nom d'entrée affichable : coupé au-delà de `max` caractères, contrôles remplacés.
fn shown_name(name: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if name.len() <= max && !name.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(name);
    }
    let mut out: String = name.chars().take(max).map(|c| if c.is_control() { '�' } else { c }).collect();
    if name.chars().nth(max).is_some() {
        out.push('…');
    }
    std::borrow::Cow::Owned(out)
}

fn zip_view(ui: &mut Ui, rect: Rect, listing: &ZipListing, filter: &mut String, shown: &mut Shown, open: &mut Option<String>) {
    let inner = rect.shrink(12.0);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
    let ui = &mut child;
    ui.add(egui::TextEdit::singleline(filter).hint_text(t("Filtrer les fichiers…")).desired_width(320.0).margin(vec2(8.0, 5.0)));
    if !listing.comment.trim().is_empty() {
        ui.label(RichText::new(listing.comment.trim()).size(12.0).color(theme::MUTED));
    }
    ui.add_space(6.0);
    // Filtré une fois par texte de filtre, pas à chaque image (100 000 entrées : des ms).
    if shown.as_ref().is_none_or(|(f, _)| f != filter) {
        *shown = Some((filter.clone(), zip_filter(listing, filter)));
    }
    let rows: &[u32] = shown.as_ref().map_or(&[], |(_, r)| r);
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
            let e = &listing.entries[rows[i] as usize];
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            // Double-clic : le fichier extrait et ouvert (l'application s'en charge).
            if resp.double_clicked() && !e.dir {
                *open = Some(e.name.clone());
            }
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(r, 3.0, theme::RAISE);
            } else if i % 2 == 1 {
                p.rect_filled(r, 0.0, Color32::from_white_alpha(4));
            }
            let (c1, c2, c3, _) = cols(r);
            let name_rect = Rect::from_min_max(r.min, pos2(c1 - 8.0, r.max.y));
            // Le nom du fichier d'abord, en clair ; son dossier ensuite, atténué (coupé s'il le faut).
            // Un nom démesuré (60 000 caractères) n'est mis en page que sur ce qui peut se voir.
            let (dir, file) = e.name.rsplit_once('/').map_or(("", e.name.as_str()), |(d, f)| (d, f));
            let mut job = egui::text::LayoutJob::default();
            job.append(&shown_name(file, 400), 0.0, egui::TextFormat::simple(font.clone(), theme::TEXT));
            if !dir.is_empty() {
                job.append(&shown_name(dir, 400), 10.0, egui::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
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
                resp.on_hover_text(format!("{}\n{}", shown_name(&e.name, 2000), t("Double-clic : ouvrir (et remettre dans l'archive à l'enregistrement)")));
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

    /// Un PNG valide qui annonce 60 000 × 60 000 (14 Go une fois décodé) en quelques Ko : refusé
    /// d'emblée, sans allocation ; un PNG tronqué et un fichier vide : une erreur, pas de panique.
    #[test]
    fn image_bombs_are_refused() {
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            let crc = |d: &[u8]| {
                let mut c = 0xFFFF_FFFFu32;
                for &b in d {
                    c ^= b as u32;
                    for _ in 0..8 {
                        c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                    }
                }
                !c
            };
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc(&body).to_be_bytes());
        }
        let dir = std::env::temp_dir().join(format!("tenet-media-bomb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = 60_000u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&60_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
        chunk(&mut png, b"IEND", &[]);
        let bomb = dir.join("bomb.png");
        std::fs::write(&bomb, &png).unwrap();
        let t = Instant::now();
        assert!(load_image(&bomb, 4096).is_err());
        assert!(t.elapsed().as_millis() < 500);
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(load_image(&empty, 4096).is_err());
        // Une vraie image, coupée au milieu.
        let img = image::RgbaImage::from_pixel(300, 300, image::Rgba([1, 2, 3, 255]));
        let mut full = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut full), image::ImageFormat::Png).unwrap();
        let cut = dir.join("cut.png");
        std::fs::write(&cut, &full[..full.len() / 2]).unwrap();
        let _ = load_image(&cut, 4096);
        // Entière : décodée, réduite au plus à `max`.
        let ok = dir.join("ok.png");
        std::fs::write(&ok, &full).unwrap();
        let (ci, dims, fmt) = load_image(&ok, 128).unwrap();
        assert_eq!((dims, fmt), ([300, 300], "PNG"));
        assert!(ci.resolution()[0] <= 128 && ci.resolution()[1] <= 128);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Le filtre d'une archive : les fichiers seulement, sans casse ; des noms démesurés coupés.
    #[test]
    fn zip_filter_and_names() {
        let e = |name: &str, dir: bool| ZipEntry { name: name.into(), size: u64::MAX / 2, compressed: 1, date: String::new(), dir };
        let l = ZipListing { entries: vec![e("a/", true), e("a/Entry1.txt", false), e("b/other.txt", false)], comment: String::new(), files: 2, total: 0 };
        assert_eq!(zip_filter(&l, ""), vec![1, 2]);
        assert_eq!(zip_filter(&l, "ENTRY"), vec![1]);
        let long = "n".repeat(60_000);
        assert_eq!(shown_name(&long, 400).chars().count(), 401);
        assert_eq!(shown_name("a\nb", 400), "a�b");
        assert_eq!(shown_name("court", 400), "court");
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
