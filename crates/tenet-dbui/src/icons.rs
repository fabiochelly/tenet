//! SVG icons, rasterized at the exact pixel size they are shown at and drawn 1:1 on the pixel
//! grid, so they stay crisp at any scale. The files are white: the colour tints them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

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
    Check = "check",
    ChevronDown = "chevron-down",
    ChevronLeft = "chevron-left",
    ChevronRight = "chevron-right",
    ChevronUp = "chevron-up",
    Column = "column",
    Copy = "copy",
    Diff = "diff",
    Cross = "cross",
    Database = "database",
    Download = "download",
    Edit = "edit",
    Ellipsis = "ellipsis",
    File = "file",
    FileText = "file-text",
    Folder = "folder",
    FolderOpen = "folder-open",
    Function = "function",
    Funnel = "funnel",
    Hamburger = "hamburger",
    History = "history",
    Import = "import",
    Info = "info",
    Key = "key",
    Layers = "layers",
    List = "list",
    Lock = "lock",
    Logo = "logo",
    Magnifier = "magnifier",
    Plan = "plan",
    Play = "play",
    PlayAll = "play-all",
    Plug = "plug",
    Plus = "plus",
    Power = "power",
    Quit = "quit",
    Reload = "reload",
    Save = "save",
    Shield = "shield",
    Sliders = "sliders",
    Star = "star",
    Stop = "stop",
    Table = "table",
    Terminal = "terminal",
    Trash = "trash",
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

/// The logo's sizes on the toolbar and on the welcome page, in points.
const LOGO_SIDES: [u32; 2] = [24, 58];

type Ahead = Vec<((Icon, [u32; 2]), ColorImage)>;

/// The images asked for by [`prefetch`], until the first icon is drawn.
static AHEAD: Mutex<Option<JoinHandle<Ahead>>> = Mutex::new(None);

/// Starts rasterizing the logo on a thread, while the window and its GL context are created:
/// with its gradients and its shadow it takes longer than all the other icons together, and the
/// first frame waited for it. The scale of the screen is not known yet: both usual ones.
pub fn prefetch() {
    let work = || {
        let mut images = Ahead::new();
        for scale in [2, 1] {
            for side in LOGO_SIDES {
                let pixels = [side * scale; 2];
                if let Some(image) = rasterize(Icon::Logo, pixels) {
                    images.push(((Icon::Logo, pixels), image));
                }
            }
        }
        images
    };
    if let Ok(mut slot) = AHEAD.lock() {
        *slot = std::thread::Builder::new().name("tenet-db-icons".into()).spawn(work).ok();
    }
}

fn texture(ctx: &Context, icon: Icon, pixels: [u32; 2]) -> Option<TextureHandle> {
    let id = Id::unique("tenet-db-icons");
    let cache: Cache = ctx.data_mut(|data| data.get_temp_mut_or_default::<Cache>(id).clone());
    let mut cache = cache.lock().ok()?;
    if let Some(handle) = cache.get(&(icon, pixels)) {
        return Some(handle.clone());
    }
    let load = |image: ColorImage, icon: Icon, pixels: [u32; 2]| ctx.load_texture(format!("icon-{icon:?}-{pixels:?}"), image, TextureOptions::NEAREST);
    // What was rasterized ahead: the sizes of the screen's scale are kept, the others dropped.
    let ahead = AHEAD.lock().ok().and_then(|mut slot| slot.take()).and_then(|thread| thread.join().ok());
    for ((icon, size), image) in ahead.into_iter().flatten() {
        let scale = ctx.pixels_per_point();
        if LOGO_SIDES.iter().any(|side| (*side as f32 * scale).round() as u32 == size[0]) {
            cache.insert((icon, size), load(image, icon, size));
        }
    }
    if let Some(handle) = cache.get(&(icon, pixels)) {
        return Some(handle.clone());
    }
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
    let shown = handle.size_vec2();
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
            assert_eq!(image.size, [28, 28], "{icon:?}");
            assert!(image.pixels.iter().any(|p| p.a() > 0), "{icon:?} is empty");
        }
    }
}
