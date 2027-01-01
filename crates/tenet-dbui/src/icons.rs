//! SVG icons, rasterized at the exact pixel size they are shown at and drawn 1:1 on the pixel
//! grid, so they stay crisp at any scale. The files are white: the colour tints them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Context, Id, Painter, Rect, Shape, SizeHint, TextureHandle, TextureId, TextureOptions, Vec2, pos2};

macro_rules! icons {
    ($($variant:ident = $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant),* }

        impl Icon {
            fn svg(self) -> &'static [u8] {
                match self { $(Icon::$variant => include_bytes!(concat!("../assets/icons/", $file, ".svg"))),* }
            }

            #[cfg(test)]
            const ALL: &[Icon] = &[$(Icon::$variant),*];
        }
    };
}

icons! {
    Bucket = "bucket",
    Charset = "charset",
    Check = "check",
    ChevronDown = "chevron-down",
    ChevronLeft = "chevron-left",
    ChevronRight = "chevron-right",
    ChevronUp = "chevron-up",
    Code = "code",
    Column = "column",
    Copy = "copy",
    Diff = "diff",
    Cross = "cross",
    Database = "database",
    Download = "download",
    Duplicate = "duplicate",
    Edit = "edit",
    Ellipsis = "ellipsis",
    Eraser = "eraser",
    EyeOff = "eye-off",
    File = "file",
    FileText = "file-text",
    Folder = "folder",
    FolderOpen = "folder-open",
    Function = "function",
    Funnel = "funnel",
    Gauge = "gauge",
    Globe = "globe",
    Hamburger = "hamburger",
    History = "history",
    Import = "import",
    Index = "index",
    InsertText = "insert-text",
    Info = "info",
    Key = "key",
    Layers = "layers",
    Link = "link",
    List = "list",
    Lock = "lock",
    Magnifier = "magnifier",
    Mariadb = "mariadb",
    Mysql = "mysql",
    Null = "null",
    Plan = "plan",
    Play = "play",
    PlayAll = "play-all",
    Plug = "plug",
    Plus = "plus",
    Power = "power",
    Quit = "quit",
    Reload = "reload",
    Rename = "rename",
    S3 = "s3",
    Save = "save",
    Shield = "shield",
    Sliders = "sliders",
    SortAsc = "sort-asc",
    SortDesc = "sort-desc",
    Sparkles = "sparkles",
    Star = "star",
    Stop = "stop",
    Table = "table",
    Terminal = "terminal",
    Trash = "trash",
    Undo = "undo",
    Upload = "upload",
    View = "view",
    Warning = "warning",
    Wrap = "wrap",
}

type Cache = Arc<Mutex<HashMap<(Icon, [u32; 2]), TextureHandle>>>;

fn rasterize(icon: Icon, pixels: [u32; 2]) -> Option<ColorImage> {
    let hint = SizeHint::Size {
        width: pixels[0],
        height: pixels[1],
        maintain_aspect_ratio: true,
    };
    egui_extras::image::load_svg_bytes_with_size(icon.svg(), hint, &Default::default()).ok()
}

fn texture(ctx: &Context, icon: Icon, pixels: [u32; 2]) -> Option<TextureHandle> {
    let id = Id::unique("tenet-db-icons");
    let cache: Cache = ctx.data_mut(|data| data.get_temp_mut_or_default::<Cache>(id).clone());
    let mut cache = cache.lock().ok()?;
    if let Some(handle) = cache.get(&(icon, pixels)) {
        return Some(handle.clone());
    }
    let load = |image: ColorImage, icon: Icon, pixels: [u32; 2]| ctx.load_texture(format!("icon-{icon:?}-{pixels:?}"), image, TextureOptions::NEAREST);
    let image = rasterize(icon, pixels)?;
    let handle = load(image, icon, pixels);
    cache.insert((icon, pixels), handle.clone());
    Some(handle)
}

fn shape(painter: &Painter, icon: Icon, rect: Rect, color: Color32, mirrored: bool) -> Option<Shape> {
    let scale = painter.pixels_per_point();
    let size = (rect.size() * scale).round();
    let pixels = [size.x as u32, size.y as u32];
    if pixels.contains(&0) {
        return None;
    }
    let handle = texture(painter.ctx(), icon, pixels)?;
    let shown = handle.resolution_vec2();
    // On whole pixels, so that each texel lands on exactly one pixel.
    let min = ((rect.center().to_vec2() * scale - shown / 2.0).round() / scale).to_pos2();
    let uv = if mirrored {
        Rect::from_min_max(pos2(1.0, 0.0), pos2(0.0, 1.0))
    } else {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    };
    Some(Shape::image(handle.id(), Rect::from_min_size(min, shown / scale), uv, color))
}

fn draw(painter: &Painter, icon: Icon, rect: Rect, color: Color32, mirrored: bool) {
    if let Some(shape) = shape(painter, icon, rect, color, mirrored) {
        painter.add(shape);
    }
}

/// The icons of a list, painted together once its rows are. Each icon is a texture of its own:
/// painted row by row, between a background and a text, each one cuts the frame into one more
/// mesh and one more draw call, three per row of a tree. Together, and sorted, they make one
/// per kind of icon. Nothing a row paints after its icon may cover it.
#[derive(Default)]
pub struct Batch(Vec<Shape>);

impl Batch {
    pub fn add(&mut self, painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
        self.0.extend(shape(painter, icon, rect, color, false));
    }

    pub fn paint(mut self, painter: &Painter) {
        self.0.sort_by_key(|shape| match shape.texture_id() {
            TextureId::Managed(id) | TextureId::User(id) => id,
        });
        painter.extend(self.0);
    }
}

pub fn paint(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    draw(painter, icon, rect, color, false);
}

/// Left-pointing variant of an icon drawn pointing right.
pub fn paint_mirrored(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    draw(painter, icon, rect, color, true);
}

/// The logo and colour of a database's kind (MySQL: the dolphin from Devicon, MIT, thickened; MariaDB:
/// Simple Icons, CC0); a storage's are `S3` and
/// `theme::ORANGE`.
pub fn engine(e: tenet_db::config::Engine) -> (Icon, Color32) {
    match e {
        tenet_db::config::Engine::Mysql => (Icon::Mysql, crate::theme::MYSQL),
        tenet_db::config::Engine::Mariadb => (Icon::Mariadb, crate::theme::TEAL),
    }
}

pub fn square(center: egui::Pos2, side: f32) -> Rect {
    Rect::from_center_size(center, Vec2::splat(side))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_rasterizes_at_the_requested_size() {
        for &icon in Icon::ALL {
            let image = rasterize(icon, [28, 28]).unwrap_or_else(|| panic!("{icon:?}"));
            assert_eq!(image.resolution(), [28, 28], "{icon:?}");
            assert!(image.pixels().iter().any(|p| p.a() > 0), "{icon:?} is empty");
        }
    }
}
