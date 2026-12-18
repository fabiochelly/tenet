//! Icônes SVG (`assets/icons`, reprises de csvfab et de Lucide), dessinées nettes et teintées.
//!
//! Chaque icône est rastérisée par resvg à la taille exacte en pixels où elle s'affiche, puis
//! dessinée pixel pour pixel : aucune mise à l'échelle de texture, donc aucun flou. Les fichiers
//! sont blancs ; la texture est multipliée par la couleur. Toutes les icônes, à toutes les
//! tailles, partagent quelques pages d'atlas : une image ne lie qu'une texture d'icônes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Context, Id, Painter, Rect, SizeHint, TextureHandle, TextureOptions, Vec2, pos2};

macro_rules! icons {
    ($($v:ident = $f:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[allow(dead_code)]
        pub enum Icon { $($v),* }

        impl Icon {
            /// Les icônes d'IntelliJ ont leurs couleurs : dessinées sans teinte.
            pub fn colored(self) -> bool {
                self.name().starts_with("ai/") || self.name().starts_with("ij/") && !matches!(self, Icon::IjProject | Icon::IjChanges | Icon::IjStructure | Icon::IjProblems | Icon::IjRefresh | Icon::IjCollapseAll | Icon::IjExpandAll | Icon::IjSearch | Icon::IjSettings | Icon::IjLocate | Icon::IjBookmarks | Icon::IjCommit | Icon::IjFind | Icon::IjGit)
            }

            pub fn name(self) -> &'static str {
                match self { $(Icon::$v => $f),* }
            }

            fn svg(self) -> &'static [u8] {
                match self { $(Icon::$v => include_bytes!(concat!("../assets/icons/", $f, ".svg"))),* }
            }
        }
    };
}

icons! {
    Check = "check", ChevronDown = "chevron-down", ChevronRight = "chevron-right", Code = "code", Command = "command",
    Copy = "copy", Cross = "cross", Cut = "cut", Edit = "edit", Eye = "eye", File = "file", FolderX = "folder-x", FileText = "file-text",
    FilePlus = "file-plus", Files = "files", Find = "find", Folder = "folder", FolderOpen = "folder-open", Fold = "fold",
    Unfold = "unfold", GitBranch = "git-branch", Push = "push", Pull = "pull", Stash = "stash", Goto = "goto", GotoLine = "goto-line", Hamburger = "hamburger",
    Help = "help", History = "history", Info = "info", Keyboard = "keyboard", Magnifier = "magnifier", Message = "message", SevError = "sev-error", SevWarning = "sev-warning", SevInfo = "sev-info",
    MenuCheck = "menu-check", Open = "open", Paste = "paste", Plus = "plus", Problems = "problems", Quit = "quit",
    Redo = "redo", Regex = "regex", Rows = "rows", Save = "save", Settings = "settings", Sidebar = "sidebar",
    Sparkle = "sparkle", Tag = "tag", Trash = "trash", Undo = "undo", Warning = "warning", Columns = "columns",
    Duplicates = "duplicates", Link = "link", Play = "play", Stop = "stop", Pause = "pause", RotateCw = "rotate-cw", Layers = "layers", ExternalLink = "external-link", Docker = "docker", Sliders = "sliders", Revert = "revert", Compare = "compare", Terminal = "terminal", Database = "database", Server = "server",
    // La grille de données.
    AccentE = "accent-e", AccentMark = "accent-mark", Anonymise = "anonymise", ArrowUp = "arrow-up", Bars = "bars", Bolt = "bolt", Calendar = "calendar", Checkbox = "checkbox", ChevronDownBold = "chevron-down-bold", ChevronDownWide = "chevron-down-wide", ChevronLeft = "chevron-left", ChevronUpBold = "chevron-up-bold", Clean = "clean", CombineFiles = "combine-files", Convert = "convert", ConvertColumn = "convert-column", DashedSquare = "dashed-square", Discard = "discard", DupDelete = "dup-delete", DupMerge = "dup-merge", Extract = "extract", EyeOff = "eye-off", FillBlanks = "fill-blanks", FillDown = "fill-down", Formula = "formula", Freeze = "freeze", FreezeColumn = "freeze-column", Funnel = "funnel", FunnelClear = "funnel-clear", FunnelFilled = "funnel-filled", FunnelX = "funnel-x", Fx = "fx", Hide = "hide", InsertAfter = "insert-after", InsertBefore = "insert-before", Kebab = "kebab", Keep = "keep", Merge = "merge", MergeColumns = "merge-columns", MergeDrop = "merge-drop", MergeKeep = "merge-keep", Noise = "noise", NotEqual = "not-equal", Radio = "radio", Row = "row", RowAbove = "row-above", RowBelow = "row-below", SelectChevron = "select-chevron", Sparkles = "sparkles", Split = "split", SplitColumn = "split-column", SplitFiles = "split-files", ToastDanger = "toast-danger", ToastInfo = "toast-info", ToastOk = "toast-ok", ToastWarn = "toast-warn",
    // IntelliJ (nouvelle interface, licence Apache 2.0), en couleurs : dessinées sans teinte.
    IjArchive = "ij/archive", IjBookmarks = "ij/bookmarks", IjChanges = "ij/changes", IjClass = "ij/class", IjClassAbstract = "ij/classAbstract", IjCollapseAll = "ij/collapseAll", IjCommit = "ij/commit", IjConfig = "ij/config", IjConstant = "ij/constant", IjCss = "ij/css", IjCsv = "ij/csv", IjDocker = "ij/docker", IjEditorConfig = "ij/editorConfig", IjEnum = "ij/enum", IjExcludeRoot = "ij/excludeRoot", IjExpandAll = "ij/expandAll", IjField = "ij/field", IjFind = "ij/find", IjGit = "ij/git", AiGemini = "ai/gemini", AiClaude = "ai/claude", AiTenet = "ai/tenet", IjFolder = "ij/folder", IjFolderOpen = "ij/folderOpen", IjFont = "ij/font", IjFunction = "ij/function", IjHtml = "ij/html", IjIgnored = "ij/ignored", IjImage = "ij/image", IjInterface = "ij/interface", IjJavaScript = "ij/javaScript", IjJson = "ij/json", IjLocate = "ij/locate", IjMarkdown = "ij/markdown", IjMethod = "ij/method", IjModule = "ij/module", IjPatch = "ij/patch", IjPhp = "ij/php", IjProblems = "ij/problems", IjProject = "ij/project", IjProperties = "ij/properties", IjProperty = "ij/property", IjPython = "ij/python", IjRefresh = "ij/refresh", IjResourcesRoot = "ij/resourcesRoot", IjSearch = "ij/search", IjSettings = "ij/settings", IjShell = "ij/shell", IjSourceRoot = "ij/sourceRoot", IjSql = "ij/sql", IjStructure = "ij/structure", IjTestRoot = "ij/testRoot", IjText = "ij/text", IjToml = "ij/toml", IjTypeScript = "ij/typeScript", IjUnknown = "ij/unknown", IjVariable = "ij/variable", IjVcsDiff = "ij/vcs-diff", IjVcsMerge = "ij/vcs-merge", IjXml = "ij/xml", IjYaml = "ij/yaml",
}

/// Dessine `icon` en `color`, ajustée à `rect` (centrée, proportions gardées).
pub fn paint(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    draw(painter, icon, rect, color, false);
}

/// `paint`, l'icône retournée d'un demi-tour (la flèche d'un tri décroissant).
pub fn paint_turned(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    draw(painter, icon, rect, color, true);
}

fn draw(painter: &Painter, icon: Icon, rect: Rect, color: Color32, turned: bool) {
    let ppp = painter.pixels_per_point();
    let px = pixels(rect.size(), ppp);
    if px[0] == 0 || px[1] == 0 {
        return;
    }
    let slot = texture(painter.ctx(), icon, px);
    let size = Vec2::new(slot.size[0] as f32, slot.size[1] as f32);
    // Sur des pixels entiers : chaque texel tombe sur un pixel.
    let min = ((rect.center().to_vec2() * ppp - size / 2.0).round() / ppp).to_pos2();
    let uv = if turned { Rect::from_min_max(slot.uv.max, slot.uv.min) } else { slot.uv };
    painter.image(slot.tex, Rect::from_min_size(min, size / ppp), uv, color);
}

/// Une icône en couleurs (celles d'IntelliJ), dessinée telle quelle.
pub fn paint_color(painter: &Painter, icon: Icon, rect: Rect) {
    paint(painter, icon, rect, Color32::WHITE);
}

/// L'icône IntelliJ d'un fichier, d'après son nom.
pub fn file_icon(name: &str) -> Icon {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    match (lower.as_str(), ext) {
        ("dockerfile", _) | (_, "dockerfile") => Icon::IjDocker,
        (".gitignore" | ".dockerignore" | ".ignore", _) => Icon::IjIgnored,
        (".editorconfig", _) => Icon::IjEditorConfig,
        (_, "php" | "phtml" | "inc") => Icon::IjPhp,
        (_, "py" | "pyi" | "pyw") => Icon::IjPython,
        (_, "js" | "mjs" | "cjs" | "jsx") => Icon::IjJavaScript,
        (_, "ts" | "tsx" | "mts") => Icon::IjTypeScript,
        (_, "css" | "scss" | "sass" | "less") => Icon::IjCss,
        (_, "html" | "htm" | "twig" | "tpl" | "vue") => Icon::IjHtml,
        (_, "json" | "jsonc" | "lock") => Icon::IjJson,
        (_, "md" | "markdown") => Icon::IjMarkdown,
        (_, "sh" | "bash" | "zsh" | "fish") => Icon::IjShell,
        (_, "sql") => Icon::IjSql,
        (_, "xml" | "svg" | "xsl") => Icon::IjXml,
        (_, "yml" | "yaml" | "neon") => Icon::IjYaml,
        (_, "toml") => Icon::IjToml,
        (_, "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif") => Icon::IjImage,
        (_, "zip" | "gz" | "tgz" | "xz" | "bz2" | "7z" | "rar" | "tar" | "jar") => Icon::IjArchive,
        (_, "ini" | "conf" | "cfg" | "env" | "htaccess") => Icon::IjConfig,
        (_, "csv" | "tsv") => Icon::IjCsv,
        (_, "ttf" | "otf" | "woff" | "woff2" | "eot") => Icon::IjFont,
        (_, "properties") => Icon::IjProperties,
        (_, "patch" | "diff") => Icon::IjPatch,
        (_, "txt" | "log" | "rst") => Icon::IjText,
        _ if lower.starts_with(".env") => Icon::IjConfig,
        _ => Icon::IjUnknown,
    }
}

fn pixels(size: Vec2, ppp: f32) -> [u32; 2] {
    let p = (size * ppp).round();
    [p.x.max(0.0) as u32, p.y.max(0.0) as u32]
}

#[derive(Clone, Copy)]
struct Slot {
    tex: egui::TextureId,
    uv: Rect,
    size: [u32; 2],
}

const PAGE: usize = 512;

struct Page {
    tex: TextureHandle,
    x: usize,
    y: usize,
    row_h: usize,
}

#[derive(Default)]
struct Atlas {
    pages: Vec<Page>,
    slots: HashMap<(Icon, [u32; 2]), Slot>,
}

#[derive(Clone, Default)]
struct Cache(Arc<Mutex<Atlas>>);

/// L'emplacement de `icon` dans une boîte de `px`, rastérisée à la première demande.
fn texture(ctx: &Context, icon: Icon, px: [u32; 2]) -> Slot {
    let id = Id::unique("tenet-icons");
    let cache = ctx.data_mut(|d| d.get_temp_mut_or_default::<Cache>(id).clone());
    let mut atlas = cache.0.lock().unwrap();
    if let Some(s) = atlas.slots.get(&(icon, px)) {
        return *s;
    }
    let image = rasterize(icon, px);
    let [w, h] = image.resolution();
    if w > PAGE || h > PAGE {
        let tex = ctx.load_texture(format!("icon-{}-{w}x{h}", icon.name()), image, TextureOptions::LINEAR);
        let slot = Slot { tex: tex.id(), uv: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), size: [w as u32, h as u32] };
        atlas.pages.push(Page { tex, x: PAGE, y: PAGE, row_h: 0 });
        atlas.slots.insert((icon, px), slot);
        return slot;
    }
    // Rangement en étagères, un texel transparent entre voisines.
    let fits = |p: &Page| (p.x + w < PAGE && p.y + h <= PAGE) || (p.y + p.row_h + 1 + h <= PAGE);
    if atlas.pages.last().is_none_or(|p| !fits(p)) {
        let n = atlas.pages.len();
        let tex = ctx.load_texture(format!("icons-{n}"), ColorImage::filled([PAGE, PAGE], Color32::TRANSPARENT), TextureOptions::LINEAR);
        atlas.pages.push(Page { tex, x: 0, y: 0, row_h: 0 });
    }
    let page = atlas.pages.last_mut().unwrap();
    if page.x + w + 1 > PAGE {
        page.x = 0;
        page.y += page.row_h + 1;
        page.row_h = 0;
    }
    let (x, y) = (page.x, page.y);
    page.tex.set_partial([x, y], image, TextureOptions::LINEAR);
    page.x += w + 1;
    page.row_h = page.row_h.max(h);
    let k = PAGE as f32;
    let slot = Slot { tex: page.tex.id(), uv: Rect::from_min_max(pos2(x as f32 / k, y as f32 / k), pos2((x + w) as f32 / k, (y + h) as f32 / k)), size: [w as u32, h as u32] };
    atlas.slots.insert((icon, px), slot);
    slot
}

fn rasterize(icon: Icon, px: [u32; 2]) -> ColorImage {
    let hint = SizeHint::Size { width: px[0], height: px[1], maintain_aspect_ratio: true };
    egui_extras::image::load_svg_bytes_with_size(icon.svg(), hint, &Default::default()).unwrap_or_else(|e| panic!("assets/icons/{}.svg : {e}", icon.name()))
}
