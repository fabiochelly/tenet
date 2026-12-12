//! Aperçu Markdown : à côté du code (défilement synchronisé, ligne source par ligne source) ou
//! à sa place. Le texte est analysé par pulldown-cmark en une liste plate de blocs (titres,
//! paragraphes, code, tableaux…), mise en page une fois par version du document : chaque bloc
//! garde sa mise en page tant que son contenu ne change pas, et seuls les blocs visibles sont
//! dessinés. Le code des blocs ``` est coloré par la coloration de tenet (Tree-sitter).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, ColorImage, Context, CornerRadius, FontFamily, FontId, Galley, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, UiBuilder, Vec2, pos2, vec2};
use pulldown_cmark as md;
use tenet_core::{Document, Language};

use crate::editor::{EditorView, Metrics, ViewOptions};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::theme;

// ======================================================================= modèle (sans interface)

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const STRIKE: u8 = 4;
pub const CODE: u8 = 8;
/// Appel de note de bas de page.
pub const NOTE: u8 = 16;

/// Un morceau de texte d'un même style. `image` : la source d'une image en ligne (le texte est
/// alors son texte de remplacement).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub text: String,
    pub style: u8,
    pub link: Option<String>,
    pub image: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
    Footnote(String),
}

/// Encadrés de GitHub : `> [!NOTE]`…
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Callout {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    Code { lang: String, text: String },
    Rule,
    Table { align: Vec<Align>, head: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Image { src: String, alt: String, link: Option<String>, center: bool },
    CalloutTitle(Callout),
}

/// Un bloc à afficher, avec son contexte : ligne source (0 = première), profondeur de liste et
/// de citation, puce éventuelle (premier bloc d'un élément de liste).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    pub line: usize,
    pub kind: Kind,
    pub depth: u8,
    pub quote: u8,
    pub callout: Option<Callout>,
    pub marker: Option<Marker>,
    /// Élément d'une liste serrée : peu d'espace avant.
    pub tight: bool,
    /// Cible des liens internes (`#titre`, `#fn-1`).
    pub anchor: Option<String>,
}

struct Parser {
    out: Vec<Block>,
    starts: Vec<usize>,
    quote: u32,
    callouts: Vec<Option<Callout>>,
    lists: Vec<Option<u64>>,
    footnote: u8,
    marker: Option<Marker>,
    anchor: Option<String>,
    /// Texte en cours : ligne, morceaux, et s'il vient d'un paragraphe explicite.
    inline: Option<(usize, Vec<Span>, bool)>,
    bold: u32,
    italic: u32,
    strike: u32,
    code_tag: u32,
    links: Vec<String>,
    image: Option<(String, String)>,
    heading: Option<(u8, Option<String>)>,
    code: Option<(usize, String, String)>,
    html: Option<(usize, String)>,
    table: Option<(Vec<Align>, Vec<Vec<Span>>, Vec<Vec<Vec<Span>>>, bool)>,
    slugs: HashMap<String, usize>,
}

/// Au plus, par bloc de l'aperçu (sa mise en page tient alors dans une image) : cellules d'un
/// tableau (et au moins `MIN_TABLE_ROWS` lignes), lignes d'un bloc de code, octets d'un
/// paragraphe ou d'un titre.
const MAX_TABLE_CELLS: usize = 240;
const MIN_TABLE_ROWS: usize = 8;
const MAX_CODE_LINES: usize = 150;
const MAX_TEXT_CHARS: usize = 2000;

/// Le bloc borné (voir `Parser::push`), et la note qui dit ce qui manque.
fn bound(kind: Kind) -> (Kind, Option<String>) {
    match kind {
        Kind::Table { align, head, mut rows } if rows.len() > MIN_TABLE_ROWS.max(MAX_TABLE_CELLS / head.len().max(1)) => {
            let keep = MIN_TABLE_ROWS.max(MAX_TABLE_CELLS / head.len().max(1));
            let more = rows.len() - keep;
            rows.truncate(keep);
            (Kind::Table { align, head, rows }, Some(tr!("… {} ligne(s) de plus, dans le code", more)))
        }
        Kind::Code { lang, text } if text.len() > MAX_CODE_LINES * 8 && text.split('\n').nth(MAX_CODE_LINES).is_some() => {
            let total = text.split('\n').count();
            let end = text.match_indices('\n').nth(MAX_CODE_LINES - 1).map_or(text.len(), |(i, _)| i);
            (Kind::Code { lang, text: text[..end].to_string() }, Some(tr!("… {} ligne(s) de plus, dans le code", total - MAX_CODE_LINES)))
        }
        Kind::Para(spans) if spans.iter().map(|s| s.text.len()).sum::<usize>() > MAX_TEXT_CHARS => (Kind::Para(cut_spans(spans)), Some(t("… (paragraphe coupé, la suite est dans le code)").to_string())),
        Kind::Heading(l, spans) if spans.iter().map(|s| s.text.len()).sum::<usize>() > MAX_TEXT_CHARS => (Kind::Heading(l, cut_spans(spans)), None),
        k => (k, None),
    }
}

/// Les premiers `MAX_TEXT_CHARS` octets (environ) d'un texte en morceaux, puis « … ».
fn cut_spans(spans: Vec<Span>) -> Vec<Span> {
    let mut left = MAX_TEXT_CHARS;
    let mut out = Vec::new();
    for mut s in spans {
        if left == 0 {
            break;
        }
        if s.text.len() > left {
            let mut end = left;
            while !s.text.is_char_boundary(end) {
                end -= 1;
            }
            s.text.truncate(end);
            s.text.push('…');
            // Une image en ligne coupée : son texte seulement.
            s.image = None;
            left = 0;
        } else {
            left -= s.text.len();
        }
        out.push(s);
    }
    out
}

/// Analyse un texte Markdown en blocs.
pub fn parse(src: &str) -> Vec<Block> {
    let mut opts = md::Options::empty();
    opts.insert(md::Options::ENABLE_TABLES);
    opts.insert(md::Options::ENABLE_STRIKETHROUGH);
    opts.insert(md::Options::ENABLE_TASKLISTS);
    opts.insert(md::Options::ENABLE_FOOTNOTES);
    opts.insert(md::Options::ENABLE_HEADING_ATTRIBUTES);
    opts.insert(md::Options::ENABLE_GFM);
    opts.insert(md::Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);
    let starts = std::iter::once(0).chain(src.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let mut p = Parser {
        out: Vec::new(),
        starts,
        quote: 0,
        callouts: Vec::new(),
        lists: Vec::new(),
        footnote: 0,
        marker: None,
        anchor: None,
        inline: None,
        bold: 0,
        italic: 0,
        strike: 0,
        code_tag: 0,
        links: Vec::new(),
        image: None,
        heading: None,
        code: None,
        html: None,
        table: None,
        slugs: HashMap::new(),
    };
    for (ev, range) in md::Parser::new_ext(src, opts).into_offset_iter() {
        p.event(ev, range);
    }
    p.flush();
    p.out
}

impl Parser {
    fn line(&self, byte: usize) -> usize {
        self.starts.partition_point(|&s| s <= byte).saturating_sub(1)
    }

    fn style(&self) -> u8 {
        let mut s = 0;
        if self.bold > 0 {
            s |= BOLD;
        }
        if self.italic > 0 {
            s |= ITALIC;
        }
        if self.strike > 0 {
            s |= STRIKE;
        }
        if self.code_tag > 0 {
            s |= CODE;
        }
        s
    }

    fn push(&mut self, line: usize, kind: Kind, tight: bool) {
        // Un bloc démesuré (tableau de 20 000 lignes, bloc de code de 60 000, paragraphe d'un
        // mégaoctet) est coupé : sa mise en page prendrait des secondes ; la suite reste dans
        // le code. Une note le dit.
        let (kind, cut) = bound(kind);
        let block = Block {
            line,
            kind,
            // Bornés : 5 000 niveaux d'imbrication ne poussent pas le texte hors de l'écran.
            depth: (self.lists.len() + self.footnote as usize).min(MAX_NEST) as u8,
            quote: (self.quote as usize).min(MAX_NEST) as u8,
            callout: self.callouts.iter().rev().find_map(|c| *c),
            marker: self.marker.take(),
            tight,
            anchor: self.anchor.take(),
        };
        self.out.push(block);
        if let Some(note) = cut {
            let spans = vec![Span { text: note, style: ITALIC, ..Default::default() }];
            self.out.push(Block { line, kind: Kind::Para(spans), depth: 0, quote: 0, callout: None, marker: None, tight: true, anchor: None });
        }
    }

    fn begin_inline(&mut self, line: usize, explicit: bool) {
        if self.inline.is_none() {
            self.inline = Some((line, Vec::new(), explicit));
        }
    }

    fn span(&mut self, byte: usize, text: &str, style: u8, image: Option<String>) {
        if self.inline.is_none() {
            let line = self.line(byte);
            self.begin_inline(line, false);
        }
        let link = self.links.last().cloned();
        let Some((_, spans, _)) = &mut self.inline else { return };
        if image.is_none()
            && let Some(last) = spans.last_mut()
            && last.style == style
            && last.link == link
            && last.image.is_none()
        {
            last.text.push_str(text);
            return;
        }
        spans.push(Span { text: text.to_string(), style, link, image });
    }

    /// Le texte en cours devient un paragraphe (ou des images, s'il n'a que des images locales).
    fn flush(&mut self) {
        let Some((line, mut spans, explicit)) = self.inline.take() else { return };
        if let Some(last) = spans.last_mut() {
            let trimmed = last.text.trim_end().len();
            last.text.truncate(trimmed);
        }
        let only_images = spans.iter().all(|s| s.image.as_deref().is_some_and(is_local) || (s.image.is_none() && s.text.trim().is_empty()));
        if only_images && spans.iter().any(|s| s.image.is_some()) {
            for s in spans.into_iter().filter(|s| s.image.is_some()) {
                self.push(line, Kind::Image { src: s.image.unwrap_or_default(), alt: s.text, link: s.link, center: false }, !explicit);
            }
            return;
        }
        if spans.iter().all(|s| s.text.trim().is_empty()) && self.marker.is_none() {
            return;
        }
        self.push(line, Kind::Para(spans), !explicit);
    }

    fn slug(&mut self, text: &str) -> String {
        let base = slug(text);
        let n = self.slugs.entry(base.clone()).or_insert(0);
        let s = if *n == 0 { base.clone() } else { format!("{base}-{n}") };
        *n += 1;
        s
    }

    fn event(&mut self, ev: md::Event, range: Range<usize>) {
        use md::{Event as E, Tag, TagEnd};
        let line = self.line(range.start);
        // Contenu brut : code, métadonnées, HTML.
        if let Some((_, _, text)) = &mut self.code {
            match ev {
                E::Text(t) => {
                    text.push_str(&t);
                    return;
                }
                E::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => {
                    let (l, lang, mut text) = self.code.take().unwrap();
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push(l, Kind::Code { lang, text }, false);
                    return;
                }
                _ => return,
            }
        }
        if let Some((_, text)) = &mut self.html {
            match ev {
                E::Html(t) | E::Text(t) => {
                    text.push_str(&t);
                    return;
                }
                E::End(TagEnd::HtmlBlock) => {
                    let (l, text) = self.html.take().unwrap();
                    self.html_block(l, &text);
                    return;
                }
                _ => return,
            }
        }
        if let Some((_, alt)) = &mut self.image {
            match ev {
                E::Text(t) | E::Code(t) => alt.push_str(&t),
                E::End(TagEnd::Image) => {
                    let (src, alt) = self.image.take().unwrap();
                    let style = self.style();
                    self.span(range.start, &alt, style, Some(src));
                }
                _ => {}
            }
            return;
        }
        match ev {
            E::Start(tag) => match tag {
                Tag::Paragraph => {
                    self.flush();
                    self.begin_inline(line, true);
                }
                Tag::Heading { level, id, .. } => {
                    self.flush();
                    self.heading = Some((level as u8, id.map(|s| s.to_string())));
                    self.begin_inline(line, true);
                }
                Tag::BlockQuote(kind) => {
                    self.flush();
                    // Saturé : 256 citations imbriquées ne doivent pas faire paniquer.
                    self.quote = self.quote.saturating_add(1);
                    let c = kind.map(|k| match k {
                        md::BlockQuoteKind::Note => Callout::Note,
                        md::BlockQuoteKind::Tip => Callout::Tip,
                        md::BlockQuoteKind::Important => Callout::Important,
                        md::BlockQuoteKind::Warning => Callout::Warning,
                        md::BlockQuoteKind::Caution => Callout::Caution,
                    });
                    self.callouts.push(c);
                    if let Some(c) = c {
                        self.push(line, Kind::CalloutTitle(c), false);
                    }
                }
                Tag::CodeBlock(kind) => {
                    self.flush();
                    let lang = match kind {
                        md::CodeBlockKind::Fenced(info) => info.split([' ', ',', '{']).next().unwrap_or("").trim_start_matches('.').to_string(),
                        md::CodeBlockKind::Indented => String::new(),
                    };
                    self.code = Some((line, lang, String::new()));
                }
                Tag::MetadataBlock(_) => {
                    self.flush();
                    self.code = Some((line, "yaml".into(), String::new()));
                }
                Tag::HtmlBlock => {
                    self.flush();
                    self.html = Some((line, String::new()));
                }
                Tag::List(first) => {
                    self.flush();
                    self.lists.push(first);
                }
                Tag::Item => {
                    self.flush();
                    let m = match self.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            Marker::Number(*n - 1)
                        }
                        _ => Marker::Bullet,
                    };
                    self.marker = Some(m);
                }
                Tag::FootnoteDefinition(label) => {
                    self.flush();
                    self.footnote = self.footnote.saturating_add(1);
                    self.anchor = Some(format!("fn-{label}"));
                    self.marker = Some(Marker::Footnote(label.to_string()));
                }
                Tag::Table(align) => {
                    self.flush();
                    let align = align
                        .iter()
                        .map(|a| match a {
                            md::Alignment::Center => Align::Center,
                            md::Alignment::Right => Align::Right,
                            _ => Align::Left,
                        })
                        .collect();
                    self.table = Some((align, Vec::new(), Vec::new(), false));
                }
                Tag::TableHead => {
                    if let Some(tb) = &mut self.table {
                        tb.3 = true;
                    }
                }
                Tag::TableRow => {
                    if let Some(tb) = &mut self.table {
                        tb.2.push(Vec::new());
                    }
                }
                Tag::TableCell => self.inline = Some((line, Vec::new(), true)),
                Tag::Emphasis => self.italic += 1,
                Tag::Strong => self.bold += 1,
                Tag::Strikethrough => self.strike += 1,
                Tag::Link { dest_url, .. } => self.links.push(dest_url.to_string()),
                Tag::Image { dest_url, .. } => self.image = Some((dest_url.to_string(), String::new())),
                _ => {}
            },
            E::End(tag) => match tag {
                TagEnd::Paragraph => self.flush(),
                TagEnd::Heading(_) => {
                    let (level, id) = self.heading.take().unwrap_or((1, None));
                    let (_, spans, _) = self.inline.take().unwrap_or_default();
                    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
                    let anchor = match id {
                        Some(id) => id,
                        None => self.slug(&text),
                    };
                    self.anchor = Some(anchor);
                    self.push(line, Kind::Heading(level, spans), false);
                }
                TagEnd::BlockQuote(_) => {
                    self.flush();
                    self.quote = self.quote.saturating_sub(1);
                    self.callouts.pop();
                }
                TagEnd::List(_) => {
                    self.flush();
                    self.lists.pop();
                }
                TagEnd::Item => {
                    self.flush();
                    if self.marker.is_some() {
                        self.push(line, Kind::Para(Vec::new()), true);
                    }
                }
                TagEnd::FootnoteDefinition => {
                    self.flush();
                    self.footnote = self.footnote.saturating_sub(1);
                    self.marker = None;
                }
                TagEnd::TableCell => {
                    let (_, spans, _) = self.inline.take().unwrap_or_default();
                    if let Some(tb) = &mut self.table {
                        match tb.2.last_mut() {
                            Some(row) if !tb.3 => row.push(spans),
                            _ => tb.1.push(spans),
                        }
                    }
                }
                TagEnd::TableHead => {
                    if let Some(tb) = &mut self.table {
                        tb.3 = false;
                    }
                }
                TagEnd::Table => {
                    if let Some((align, head, rows, _)) = self.table.take() {
                        let l = self.line(range.start);
                        self.push(l, Kind::Table { align, head, rows }, false);
                    }
                }
                TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
                TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
                TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
                TagEnd::Link => {
                    self.links.pop();
                }
                _ => {}
            },
            E::Text(t) => {
                let s = self.style();
                self.span(range.start, &t, s, None);
            }
            E::Code(t) => {
                let s = self.style() | CODE;
                self.span(range.start, &t, s, None);
            }
            E::SoftBreak => {
                let s = self.style();
                self.span(range.start, " ", s, None);
            }
            E::HardBreak => {
                let s = self.style();
                self.span(range.start, "\n", s, None);
            }
            E::Rule => {
                self.flush();
                self.push(line, Kind::Rule, false);
            }
            E::TaskListMarker(done) => self.marker = Some(Marker::Task(done)),
            E::FootnoteReference(label) => {
                self.links.push(format!("#fn-{label}"));
                self.span(range.start, &label, NOTE, None);
                self.links.pop();
            }
            E::InlineHtml(h) => self.inline_html(range.start, &h),
            E::Html(h) => {
                // HTML hors bloc (rare) : traité comme du HTML en ligne.
                self.inline_html(range.start, &h);
            }
            _ => {}
        }
    }

    fn inline_html(&mut self, byte: usize, tag: &str) {
        let lower = tag.trim().to_ascii_lowercase();
        let close = lower.starts_with("</");
        let name: String = lower.trim_start_matches(['<', '/']).chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        let delta = |n: &mut u32| {
            if close {
                *n = n.saturating_sub(1);
            } else {
                *n += 1;
            }
        };
        match name.as_str() {
            "br" => {
                let s = self.style();
                self.span(byte, "\n", s, None);
            }
            "b" | "strong" => delta(&mut self.bold),
            "i" | "em" => delta(&mut self.italic),
            "s" | "del" | "strike" => delta(&mut self.strike),
            "code" | "kbd" => delta(&mut self.code_tag),
            "img" => {
                let attrs = html_attrs(tag);
                if let Some(src) = attrs.get("src") {
                    let s = self.style();
                    self.span(byte, attrs.get("alt").map_or("", |a| a.as_str()), s, Some(src.clone()));
                }
            }
            "a" if close => {
                self.links.pop();
            }
            "a" => self.links.push(html_attrs(tag).get("href").cloned().unwrap_or_default()),
            _ => {}
        }
    }

    /// Un bloc HTML : ses images, puis son texte (sans balises), en titre s'il commence par
    /// `<h1>`…`<h6>`.
    fn html_block(&mut self, line: usize, html: &str) {
        static IMG: OnceLock<regex::Regex> = OnceLock::new();
        static HEAD: OnceLock<regex::Regex> = OnceLock::new();
        static HREF: OnceLock<regex::Regex> = OnceLock::new();
        let img = IMG.get_or_init(|| regex::Regex::new(r"(?is)<img\b[^>]*>").unwrap());
        let head = HEAD.get_or_init(|| regex::Regex::new(r"(?i)^\s*<h([1-6])\b").unwrap());
        let href = HREF.get_or_init(|| regex::Regex::new(r"(?is)<a\b[^>]*>").unwrap());
        let center = html.to_ascii_lowercase().contains("center");
        let link = href.find(html).and_then(|m| html_attrs(m.as_str()).get("href").cloned());
        for m in img.find_iter(html) {
            let attrs = html_attrs(m.as_str());
            if let Some(src) = attrs.get("src") {
                let alt = attrs.get("alt").cloned().unwrap_or_default();
                if is_local(src) {
                    self.push(line, Kind::Image { src: src.clone(), alt, link: link.clone(), center }, false);
                } else {
                    let span = Span { text: alt, style: 0, link: link.clone(), image: Some(src.clone()) };
                    self.push(line, Kind::Para(vec![span]), false);
                }
            }
        }
        let text = strip_tags(html);
        if text.is_empty() {
            return;
        }
        let spans = vec![Span { text: text.clone(), ..Default::default() }];
        match head.captures(html).and_then(|c| c[1].parse::<u8>().ok()) {
            Some(level) => {
                self.anchor = Some(self.slug(&text));
                self.push(line, Kind::Heading(level, spans), false);
            }
            None => self.push(line, Kind::Para(spans), false),
        }
    }
}

/// Les attributs d'une balise HTML (noms en minuscules).
fn html_attrs(tag: &str) -> HashMap<String, String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r#"(?s)([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap());
    re.captures_iter(tag).map(|c| (c[1].to_ascii_lowercase(), decode_entities(c.get(2).or(c.get(3)).or(c.get(4)).map_or("", |m| m.as_str())))).collect()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&copy;", "©").replace("&mdash;", "—").replace("&ndash;", "–").replace("&amp;", "&")
}

/// Le texte d'un morceau de HTML : sans balises ni commentaires, espaces resserrés.
pub fn strip_tags(html: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?s)<!--.*?-->|<[^>]*>").unwrap());
    let text = decode_entities(&re.replace_all(html, " "));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// L'ancre d'un titre, comme GitHub : minuscules, ponctuation retirée, espaces en tirets.
pub fn slug(text: &str) -> String {
    text.trim().to_lowercase().chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).map(|c| if c == ' ' { '-' } else { c }).collect()
}

/// Une adresse sans schéma (`docs/a.png`, `../x.md`) : un fichier à côté du document.
fn is_local(src: &str) -> bool {
    !src.contains("://") && !src.starts_with("data:") && !src.starts_with("mailto:") && !src.starts_with("//")
}

/// Le langage d'un bloc de code d'après son étiquette (```php, ```js, ```console…).
pub fn fence_language(info: &str) -> Language {
    let w = info.trim().to_ascii_lowercase();
    let ext = match w.as_str() {
        "" | "text" | "txt" | "plain" | "plaintext" | "output" => return Language::Plain,
        "javascript" | "node" => "js",
        "typescript" => "ts",
        "python" | "python3" | "py3" => "py",
        "shell" | "console" | "shellsession" | "sh-session" | "terminal" | "fish" => "sh",
        "rust" => "rs",
        "markdown" | "md" => "md",
        "yml" => "yaml",
        "docker" | "dockerfile" | "containerfile" => return Language::Dockerfile,
        "nginx" => return Language::Nginx,
        "jsonc" | "json5" => "json",
        "postgres" | "postgresql" | "mysql" | "sqlite" | "plsql" => "sql",
        "htm" | "vue" | "svelte" => "html",
        "scss" | "less" => "css",
        "dosini" => "ini",
        "delphi" | "objectpascal" => "pas",
        other => other,
    };
    Language::from_path(Path::new(&format!("x.{ext}")))
}

/// Coloration d'un bloc de code : pour chaque ligne, (début, fin en caractères, catégorie).
pub fn code_highlights(lang: Language, text: &str) -> Vec<Vec<(usize, usize, tenet_core::Highlight)>> {
    if matches!(lang, Language::Plain) || text.len() > 400_000 {
        return Vec::new();
    }
    let n = text.split('\n').count();
    // PHP : un extrait sans `<?php` serait lu comme du HTML.
    if lang == Language::Php && !text.trim_start().starts_with("<?") {
        let doc = Document::new(&format!("<?php\n{text}"), lang);
        return doc.highlight_lines(1..n + 1);
    }
    Document::new(text, lang).highlight_lines(0..n)
}

/// Où mène un lien de l'aperçu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Web(String),
    Anchor(String),
    /// Un fichier (relatif au document), et la ligne (`#L12`, 0 = première).
    File(PathBuf, Option<usize>),
    None,
}

pub fn classify(link: &str, base: Option<&Path>) -> Target {
    let link = link.trim();
    if link.is_empty() {
        return Target::None;
    }
    if let Some(a) = link.strip_prefix('#') {
        return Target::Anchor(percent_decode(a).to_lowercase());
    }
    let lower = link.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") {
        return Target::Web(link.to_string());
    }
    if link.contains("://") || lower.starts_with("javascript:") || lower.starts_with("data:") {
        return Target::None;
    }
    let (path, frag) = link.split_once('#').unwrap_or((link, ""));
    let path = path.split('?').next().unwrap_or(path);
    let line = frag.strip_prefix('L').and_then(|l| l.split('-').next()).and_then(|l| l.parse::<usize>().ok()).map(|l| l.saturating_sub(1));
    let rel = PathBuf::from(percent_decode(path));
    let full = match base {
        Some(b) if rel.is_relative() => b.join(rel),
        _ => rel,
    };
    Target::File(full, line)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && s.is_char_boundary(i + 3)
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Interpolation linéaire par morceaux dans une suite de points (x croissants).
pub fn interpolate(points: &[(f32, f32)], x: f32) -> f32 {
    let Some(&(x0, y0)) = points.first() else { return 0.0 };
    if x <= x0 {
        return y0;
    }
    let i = points.partition_point(|p| p.0 <= x);
    if i >= points.len() {
        return points[points.len() - 1].1;
    }
    let (a, b) = (points[i - 1], points[i]);
    if b.0 - a.0 <= f32::EPSILON { a.1 } else { a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0) }
}

// ======================================================================= interface

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Editor,
    Split,
    Preview,
}

/// Mise en page d'un bloc, gardée tant que son contenu et la largeur ne changent pas.
enum Body {
    Text { galley: Arc<Galley>, links: Vec<(Range<usize>, String)>, icon: Option<(Icon, Color32)> },
    Heading { galley: Arc<Galley>, links: Vec<(Range<usize>, String)>, rule: bool },
    Code { galley: Arc<Galley>, label: Option<Arc<Galley>>, text: String },
    Rule,
    Table { cols: Vec<f32>, align: Vec<Align>, rows: Vec<(f32, Vec<(Arc<Galley>, Vec<(Range<usize>, String)>)>)> },
    Image { tex: Option<TextureHandle>, size: Vec2, alt: Arc<Galley>, link: Option<String>, center: bool },
    /// Pas encore mis en page (voir `relayout`) : sa hauteur estimée est celle de `Laid`.
    Pending,
}

impl Body {
    fn height(&self, bs: f32) -> f32 {
        match self {
            Body::Text { galley, .. } => galley.size().y,
            Body::Heading { galley, rule, .. } => galley.size().y + if *rule { bs * 0.45 } else { 0.0 },
            Body::Code { galley, .. } => galley.size().y + CODE_PAD * 2.0,
            Body::Rule => 2.0,
            Body::Table { rows, .. } => rows.iter().map(|r| r.0).sum::<f32>() + 1.0,
            Body::Image { size, .. } => size.y,
            Body::Pending => 0.0,
        }
    }
}

struct Laid {
    y: f32,
    h: f32,
    x: f32,
    /// Haut des barres de citation (prolongées dans l'espace qui précède si la citation continue).
    bar_top: f32,
    body: Arc<Body>,
}

enum Img {
    Loading(Arc<Mutex<Option<Result<(ColorImage, f32), String>>>>),
    Ready(TextureHandle, Vec2),
    Failed,
}

enum Action {
    Link(String),
    Toggle(usize),
    Copy(String),
}

const MAX_W: f32 = 820.0;
const PAD: f32 = 32.0;
const QUOTE_W: f32 = 20.0;
/// Niveaux d'imbrication (listes, citations) au plus affichés ; au-delà, au même retrait.
const MAX_NEST: usize = 16;
const LIST_W: f32 = 28.0;
const CODE_PAD: f32 = 14.0;
/// Temps de mise en page de l'aperçu au plus par image (voir `relayout`).
const LAYOUT_BUDGET: std::time::Duration = std::time::Duration::from_millis(6);

pub struct Preview {
    pub mode: Mode,
    version: u64,
    blocks: Vec<Block>,
    anchors: HashMap<String, usize>,
    key: Option<(u64, u32, u32, u64)>,
    items: Vec<Laid>,
    total_h: f32,
    cache: HashMap<u64, Arc<Body>, IdBuild>,
    images: HashMap<PathBuf, Img>,
    img_gen: u64,
    /// Part de la largeur donnée au code, en mode partagé.
    split: f32,
    /// Défilement de l'aperçu à la dernière image, et défilement à imposer (ancre).
    offset: f32,
    jump: Option<f32>,
    /// Défilement de l'éditeur et version à la dernière synchronisation.
    editor_y: f32,
    synced_version: u64,
    copied: Option<usize>,
    /// Analyse d'un gros document en cours sur un autre fil : (version, résultat).
    parsing: Option<(u64, Arc<Mutex<Option<(Vec<Block>, Vec<u64>)>>>)>,
    /// Empreinte du contenu de chaque bloc (pour retrouver sa mise en page).
    hashes: Vec<u64>,
    /// Tous les blocs sont mis en page (sinon : à poursuivre aux images suivantes, à partir de
    /// `cursor`).
    complete: bool,
    cursor: usize,
    /// La clé de la mise en page de chaque bloc.
    keys: Vec<u64>,
    /// Les points de synchronisation (voir `sync_points`), avec le nombre de lignes du code.
    sync: Option<(usize, Arc<Vec<(f32, f32)>>)>,
}

/// Au-delà de cette taille, le document s'analyse sur un autre fil (l'aperçu garde l'analyse
/// précédente en attendant) : 100 000 lignes, c'est un dixième de seconde à chaque frappe.
const PARSE_ASYNC_BYTES: usize = 256 * 1024;

impl Default for Preview {
    fn default() -> Self {
        // Diagnostic : TENET_TEST_MD=split|preview ouvre les Markdown dans ce mode.
        let mode = match std::env::var("TENET_TEST_MD").as_deref() {
            Ok("split") => Mode::Split,
            Ok("preview") => Mode::Preview,
            _ => Mode::Editor,
        };
        Self {
            mode,
            version: u64::MAX,
            blocks: Vec::new(),
            anchors: HashMap::new(),
            key: None,
            items: Vec::new(),
            total_h: 0.0,
            cache: HashMap::default(),
            images: HashMap::new(),
            img_gen: 0,
            split: 0.5,
            offset: 0.0,
            jump: None,
            editor_y: f32::NAN,
            synced_version: u64::MAX,
            copied: None,
            parsing: None,
            hashes: Vec::new(),
            complete: true,
            cursor: 0,
            keys: Vec::new(),
            sync: None,
        }
    }
}

fn is_markdown(doc: &Document) -> bool {
    doc.language == Language::Markdown
}

/// Aperçu Markdown (Ctrl-Maj-V) : code seul, code et aperçu, aperçu seul.
pub fn cycle(view: &mut EditorView, doc: &Document) {
    if !is_markdown(doc) {
        return;
    }
    let p = &mut view.md;
    p.mode = match p.mode {
        Mode::Editor => Mode::Split,
        Mode::Split => Mode::Preview,
        Mode::Preview => Mode::Editor,
    };
    if p.mode != Mode::Preview {
        view.focus();
    }
}

/// Fichier du projet à ouvrir (lien relatif cliqué dans l'aperçu) : (chemin, ligne).
pub fn take_open_request(ctx: &Context) -> Option<(PathBuf, Option<usize>)> {
    ctx.data_mut(|d| d.remove_temp::<(PathBuf, Option<usize>)>(Id::unique("mdview-open")))
}

/// L'éditeur d'un onglet, avec l'aperçu à côté ou à sa place pour un fichier Markdown.
pub fn show(ui: &mut Ui, view: &mut EditorView, doc: &mut Document, m: &Metrics, opts: &ViewOptions) {
    if !is_markdown(doc) {
        view.show(ui, doc, m, opts);
        return;
    }
    let mut p = std::mem::take(&mut view.md);
    let full = ui.available_rect_before_wrap();
    let split_x = (full.left() + full.width() * p.split).round();
    let (code, preview) = match p.mode {
        Mode::Editor => (Some(full), None),
        Mode::Preview => (None, Some(full)),
        Mode::Split => (Some(Rect::from_min_max(full.min, pos2(split_x - 1.0, full.bottom()))), Some(Rect::from_min_max(pos2(split_x, full.top()), full.max))),
    };
    if let Some(r) = code {
        let mut child = ui.new_child(UiBuilder::new().id_salt("md-code").max_rect(r));
        view.show(&mut child, doc, m, opts);
    }
    if let Some(r) = preview {
        p.preview(ui, r, view, doc, m, opts);
    }
    if p.mode == Mode::Split {
        let zone = Rect::from_x_y_ranges(split_x - 4.0..=split_x + 3.0, full.y_range());
        let resp = ui.interact(zone, ui.scope_id().with("md-splitter"), Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.dragged()
            && let Some(pt) = resp.interact_pointer_pos()
        {
            p.split = ((pt.x - full.left()) / full.width().max(1.0)).clamp(0.2, 0.8);
        }
        let c = if resp.hovered() || resp.dragged() { theme::ACCENT } else { theme::BORDER };
        ui.painter().line_segment([pos2(split_x - 0.5, full.top()), pos2(split_x - 0.5, full.bottom())], Stroke::new(1.0, c));
    }
    p.toggle_ui(ui, full, view, opts.blocked);
    ui.advance_cursor_after_rect(full);
    view.md = p;
}

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn callout_style(c: Callout) -> (&'static str, Icon, Color32) {
    match c {
        Callout::Note => (t("Remarque"), Icon::Info, rgb(0x7aa2f7)),
        Callout::Tip => (t("Astuce"), Icon::Sparkle, theme::SUCCESS),
        Callout::Important => (t("Important"), Icon::Info, rgb(0xbb9af7)),
        Callout::Warning => (t("Attention"), Icon::Warning, theme::WARNING),
        Callout::Caution => (t("Danger"), Icon::Warning, theme::DANGER),
    }
}

/// Polices et couleurs de l'aperçu.
struct Style {
    bs: f32,
    mono: f32,
    text: Color32,
}

impl Style {
    fn format(&self, style: u8, size: f32, color: Color32, family: FontFamily) -> TextFormat {
        let code = style & CODE != 0;
        let family = if code {
            FontFamily::Monospace
        } else if style & BOLD != 0 {
            FontFamily::Name(crate::fonts::UI_BOLD.into())
        } else {
            family
        };
        let size = if code { (size * 0.86).round() } else if style & NOTE != 0 { size * 0.75 } else { size };
        let mut f = TextFormat { font_id: FontId::new(size, family), color, line_height: Some((self.bs * 1.6).max(size * 1.3).round()), ..Default::default() };
        f.italics = style & ITALIC != 0;
        if style & STRIKE != 0 {
            f.strikethrough = Stroke::new(1.0, theme::MUTED);
        }
        if code {
            f.background = theme::RAISE_2;
            f.color = theme::mix(theme::CODE_TEXT, theme::TEXT, 0.3);
        }
        if style & NOTE != 0 {
            f.valign = egui::Align::TOP;
        }
        f
    }

    /// Un texte riche : la mise en page et les plages (caractères) des liens.
    fn job(&self, spans: &[Span], size: f32, color: Color32, family: FontFamily, width: f32, line_h: Option<f32>) -> (LayoutJob, Vec<(Range<usize>, String)>) {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        let mut links = Vec::new();
        let mut chars = 0;
        for s in spans {
            let (text, mut f) = match &s.image {
                Some(src) => {
                    let alt = if s.text.trim().is_empty() { file_name(src) } else { s.text.trim().to_string() };
                    let mut f = self.format(0, size * 0.85, theme::MUTED, FontFamily::Proportional);
                    f.background = theme::RAISE;
                    (format!(" {alt} "), f)
                }
                None if s.style & NOTE != 0 => (format!("[{}]", s.text), self.format(s.style, size, theme::ACCENT_TEXT, family.clone())),
                None => (s.text.clone(), self.format(s.style, size, if s.link.is_some() { theme::ACCENT_TEXT } else { color }, family.clone())),
            };
            if let Some(h) = line_h {
                f.line_height = Some(h);
            }
            let n = text.chars().count();
            if let Some(l) = s.link.clone().or_else(|| s.image.clone()) {
                links.push((chars..chars + n, l));
            }
            chars += n;
            job.append(&text, 0.0, f);
        }
        (job, links)
    }
}

fn file_name(src: &str) -> String {
    src.rsplit('/').next().unwrap_or(src).to_string()
}

/// L'empreinte du contenu d'un bloc, calculée une fois par analyse.
fn content_hash(block: &Block) -> u64 {
    let mut h = DefaultHasher::new();
    block.kind.hash(&mut h);
    block.quote.hash(&mut h);
    h.finish()
}

/// Une hauteur probable d'un bloc pas encore mis en page.
fn estimate(b: &Block, w: f32, st: &Style) -> f32 {
    let bs = st.bs;
    let lh = (bs * 1.6).round();
    let chars = |spans: &[Span]| spans.iter().map(|s| s.text.len()).sum::<usize>() as f32;
    let per_line = (w / (bs * 0.5)).max(10.0);
    match &b.kind {
        Kind::Heading(level, spans) => {
            let scale = match level {
                1 => 2.0,
                2 => 1.5,
                3 => 1.25,
                _ => 1.0,
            };
            (chars(spans) * scale / per_line).ceil().max(1.0) * bs * scale * 1.3
        }
        Kind::Para(spans) => (chars(spans) / per_line).ceil().max(1.0) * lh,
        Kind::Code { text, .. } => text.split('\n').count() as f32 * (st.mono * 1.5).round() + CODE_PAD * 2.0,
        Kind::Rule => 2.0,
        Kind::Table { rows, .. } => (rows.len() + 1) as f32 * (lh + 16.0),
        Kind::Image { .. } => bs * 6.0,
        Kind::CalloutTitle(_) => lh,
    }
}

/// La clé de la mise en page d'un bloc : son contenu, sa largeur, la taille du texte (et la
/// génération des images pour une image). Un simple mélange : elle est calculée pour chaque
/// bloc à chaque changement.
fn key_of(content: u64, width: f32, bs: f32, img_gen: Option<u64>) -> u64 {
    let mut k = content ^ 0x9E37_79B9_7F4A_7C15;
    for v in [width.to_bits() as u64, bs.to_bits() as u64, img_gen.map_or(0, |g| g ^ 0xA5A5)] {
        k = (k ^ v).wrapping_mul(0x0000_0100_0000_01B3).rotate_left(29);
    }
    k
}

/// Un « hacheur » qui garde la clé telle quelle : les clés du cache sont déjà des empreintes.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ b as u64;
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

type IdBuild = std::hash::BuildHasherDefault<IdHasher>;

/// Décode une image dans un fil (SVG rastérisé à la densité de l'écran).
fn load_image(ctx: &Context, path: PathBuf, ppp: f32) -> Img {
    let slot: Arc<Mutex<Option<Result<(ColorImage, f32), String>>>> = Default::default();
    let (s, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let res = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
            let svg = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"));
            if svg {
                egui_extras::image::load_svg_bytes_with_size(&bytes, egui::SizeHint::Scale(ppp.into()), &Default::default()).map(|img| (img, 1.0 / ppp))
            } else {
                let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
                let img = if img.width() > 4096 || img.height() > 4096 { img.thumbnail(4096, 4096) } else { img };
                let rgba = img.to_rgba8();
                Ok((ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()), 1.0))
            }
        });
        *s.lock().unwrap() = Some(res);
        ctx.request_repaint();
    });
    Img::Loading(slot)
}

impl Preview {
    fn base_dir(doc: &Document) -> Option<PathBuf> {
        doc.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf)
    }

    fn image_path(doc: &Document, src: &str) -> Option<PathBuf> {
        if !is_local(src) {
            return None;
        }
        let base = Self::base_dir(doc)?;
        let clean = percent_decode(src.split(['?', '#']).next().unwrap_or(src));
        if let Some(abs) = clean.strip_prefix('/') {
            // Chemin absolu : depuis la racine du dépôt (comme GitHub).
            let root = base.ancestors().find(|d| d.join(".git").exists()).unwrap_or(&base);
            return Some(root.join(abs));
        }
        Some(base.join(clean))
    }

    fn poll_images(&mut self, ctx: &Context) {
        let mut changed = false;
        for (path, img) in &mut self.images {
            if let Img::Loading(slot) = img {
                let Some(res) = slot.lock().unwrap().take() else { continue };
                *img = match res {
                    Ok((ci, scale)) => {
                        let size = vec2(ci.resolution()[0] as f32, ci.resolution()[1] as f32) * scale;
                        Img::Ready(ctx.load_texture(format!("md:{}", path.display()), ci, TextureOptions::LINEAR), size)
                    }
                    Err(_) => Img::Failed,
                };
                changed = true;
            }
        }
        if changed {
            self.img_gen += 1;
        }
    }

    /// Met en page les blocs ; ceux qui n'ont pas changé reprennent leur mise en page (`fresh` :
    /// le texte, la largeur ou les images ont changé). Au plus `LAYOUT_BUDGET` par image, plus
    /// ceux qui tombent dans `near` (la vue, en coordonnées du contenu) : les autres gardent une
    /// hauteur estimée et suivent aux images suivantes (un document de 100 000 blocs ne fige pas
    /// l'écran). Rend vrai si tout est mis en page.
    fn relayout(&mut self, ui: &Ui, doc: &Document, width: f32, st: &Style, near: Range<f32>, fresh: bool) -> bool {
        let started = std::time::Instant::now();
        let bs = st.bs;
        // Où en est la vue : le bloc en haut, et son décalage, pour l'y laisser si des blocs
        // au-dessus passent de leur hauteur estimée à leur vraie hauteur.
        let anchor = (!self.complete && !fresh).then(|| {
            let i = self.items.partition_point(|it| it.y + it.h <= self.offset);
            self.items.get(i).map(|it| (i, it.y, self.offset - it.y))
        });
        if fresh {
            let pending = Arc::new(Body::Pending);
            let mut cache: HashMap<u64, Arc<Body>, IdBuild> = HashMap::with_capacity_and_hasher(self.blocks.len(), IdBuild::default());
            let mut items = Vec::with_capacity(self.blocks.len());
            self.keys.clear();
            for (bi, b) in self.blocks.iter().enumerate() {
                let x = b.quote as f32 * QUOTE_W + b.depth as f32 * LIST_W;
                let w = (width - x).max(80.0);
                let image = matches!(b.kind, Kind::Image { .. });
                if let Kind::Image { src, .. } = &b.kind
                    && let Some(path) = Self::image_path(doc, src)
                    && !self.images.contains_key(&path)
                {
                    let img = if path.is_file() { load_image(ui.ctx(), path.clone(), ui.ctx().pixels_per_point()) } else { Img::Failed };
                    self.images.insert(path, img);
                }
                let key = key_of(self.hashes.get(bi).copied().unwrap_or_default(), w, bs, image.then_some(self.img_gen));
                let found = self.cache.remove(&key).or_else(|| cache.get(&key).cloned());
                let (body, h) = match found {
                    Some(body) => {
                        cache.insert(key, body.clone());
                        let h = body.height(bs);
                        (body, h)
                    }
                    None => (pending.clone(), estimate(b, w, st)),
                };
                items.push(Laid { y: 0.0, h, x, bar_top: 0.0, body });
                self.keys.push(key);
            }
            self.cache = cache;
            self.items = items;
            self.cursor = 0;
            self.place(bs);
        }
        let is_pending = |it: &Laid| matches!(*it.body, Body::Pending);
        // Ce qui est à l'écran d'abord, puis la suite dans l'ordre, tant qu'il reste du temps.
        let from = self.items.partition_point(|it| it.y + it.h < near.start);
        let todo: Vec<usize> = (from..self.items.len()).take_while(|&i| self.items[i].y <= near.end).filter(|&i| is_pending(&self.items[i])).collect();
        let mut changed = !todo.is_empty();
        // Ce qui est à l'écran (au moins un bloc par image), puis la suite, une à une : le temps
        // est vérifié entre deux mises en page.
        let near_done = self.layout_items(ui, doc, width, st, &todo, started);
        while near_done && self.cursor < self.items.len() && started.elapsed() < LAYOUT_BUDGET {
            if is_pending(&self.items[self.cursor]) {
                changed = true;
                self.layout_items(ui, doc, width, st, &[self.cursor], started);
            }
            self.cursor += 1;
        }
        if changed {
            self.place(bs);
        }
        if let Some(Some((i, old_y, delta))) = anchor
            && let Some(it) = self.items.get(i)
            && (old_y - it.y).abs() > 0.5
        {
            self.jump = Some(it.y + delta);
        }
        self.complete = near_done && self.cursor >= self.items.len();
        self.complete
    }

    /// Met en page les blocs `todo` (encore en attente) : le premier toujours, les suivants tant
    /// que l'image a du temps (`LAYOUT_BUDGET` depuis `started`). Rend vrai si tous l'ont été.
    fn layout_items(&mut self, ui: &Ui, doc: &Document, width: f32, st: &Style, todo: &[usize], started: std::time::Instant) -> bool {
        for (n, &i) in todo.iter().enumerate() {
            if n > 0 && started.elapsed() >= LAYOUT_BUDGET {
                return false;
            }
            if !matches!(*self.items[i].body, Body::Pending) {
                continue;
            }
            let w = (width - self.items[i].x).max(80.0);
            let body = Arc::new(self.layout_block(ui, doc, &self.blocks[i], w, st));
            self.cache.insert(self.keys[i], body.clone());
            self.items[i].h = body.height(st.bs);
            self.items[i].body = body;
        }
        true
    }

    /// Les positions des blocs, d'après leurs hauteurs (vraies ou estimées).
    fn place(&mut self, bs: f32) {
        self.sync = None;
        let mut y = 0.0;
        let mut prev: Option<&Block> = None;
        for (b, it) in self.blocks.iter().zip(self.items.iter_mut()) {
            let gap = prev.map_or(0.0, |p| gap_between(p, b) * bs);
            y += gap;
            it.bar_top = if prev.is_some_and(|p| p.quote >= b.quote && b.quote > 0) && !matches!(b.kind, Kind::CalloutTitle(_)) { y - gap } else { y };
            it.y = y;
            y += it.h;
            prev = Some(b);
        }
        self.total_h = y;
    }

    fn layout_block(&self, ui: &Ui, doc: &Document, b: &Block, w: f32, st: &Style) -> Body {
        let bs = st.bs;
        let color = if b.quote > 0 { theme::MUTED } else { st.text };
        let fonts = |job: LayoutJob| ui.fonts_mut(|f| f.layout_job(job));
        match &b.kind {
            Kind::Heading(level, spans) => {
                let (scale, c) = match level {
                    1 => (2.0, theme::TEXT),
                    2 => (1.5, theme::TEXT),
                    3 => (1.25, theme::TEXT),
                    4 => (1.1, theme::TEXT),
                    5 => (1.0, theme::TEXT),
                    _ => (0.92, theme::MUTED),
                };
                let size = (bs * scale).round();
                let (job, links) = st.job(spans, size, c, FontFamily::Name(crate::fonts::UI_SEMIBOLD.into()), w, Some((size * 1.3).round()));
                Body::Heading { galley: fonts(job), links, rule: *level <= 2 }
            }
            Kind::Para(spans) => {
                let (job, links) = st.job(spans, bs, color, FontFamily::Proportional, w, None);
                Body::Text { galley: fonts(job), links, icon: None }
            }
            Kind::CalloutTitle(c) => {
                let (label, icon, c) = callout_style(*c);
                let spans = [Span { text: label.to_string(), style: BOLD, ..Default::default() }];
                let (job, _) = st.job(&spans, bs, c, FontFamily::Proportional, w - 24.0, None);
                Body::Text { galley: fonts(job), links: Vec::new(), icon: Some((icon, c)) }
            }
            Kind::Code { lang, text } => {
                let language = fence_language(lang);
                let hl = code_highlights(language, text);
                let font = FontId::monospace(st.mono);
                let italic = FontId::new(st.mono, FontFamily::Name(crate::fonts::CODE_ITALIC.into()));
                let line_h = (st.mono * 1.5).round();
                let mut job = LayoutJob::default();
                job.wrap.max_width = (w - CODE_PAD * 2.0).max(40.0);
                let plain = TextFormat { font_id: font.clone(), color: theme::CODE_TEXT, line_height: Some(line_h), ..Default::default() };
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        job.append("\n", 0.0, plain.clone());
                    }
                    let spans = hl.get(i).map_or(&[][..], |v| v.as_slice());
                    let chars: Vec<(usize, char)> = line.char_indices().collect();
                    let byte = |c: usize| chars.get(c).map_or(line.len(), |x| x.0);
                    let mut at = 0;
                    for &(s, e, h) in spans {
                        let (s, e) = (byte(s), byte(e));
                        if s < at || e <= s {
                            continue;
                        }
                        if s > at {
                            job.append(&line[at..s], 0.0, plain.clone());
                        }
                        let (c, it) = theme::syntax(h);
                        job.append(&line[s..e], 0.0, TextFormat { font_id: if it { italic.clone() } else { font.clone() }, color: c, line_height: Some(line_h), ..Default::default() });
                        at = e;
                    }
                    if at < line.len() {
                        job.append(&line[at..], 0.0, plain.clone());
                    }
                }
                let label = (!lang.is_empty()).then(|| ui.fonts_mut(|f| f.layout_no_wrap(lang.to_lowercase(), FontId::proportional((bs * 0.75).round()), theme::FAINT)));
                Body::Code { galley: fonts(job), label, text: text.clone() }
            }
            Kind::Rule => Body::Rule,
            Kind::Table { align, head, rows } => {
                let ncols = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0)).max(1);
                let cell_pad = 12.0;
                let all: Vec<(bool, &Vec<Vec<Span>>)> = std::iter::once((true, head)).chain(rows.iter().map(|r| (false, r))).collect();
                // Largeurs naturelles, réduites en proportion si le tableau déborde.
                let mut natural = vec![40.0f32; ncols];
                for (is_head, row) in &all {
                    for (c, cell) in row.iter().enumerate().take(ncols) {
                        let style = if *is_head { BOLD } else { 0 };
                        let spans: Vec<Span> = cell.iter().map(|s| Span { style: s.style | style, ..s.clone() }).collect();
                        let (job, _) = st.job(&spans, bs * 0.95, color, FontFamily::Proportional, f32::INFINITY, None);
                        natural[c] = natural[c].max(fonts(job).size().x.ceil() + cell_pad * 2.0);
                    }
                }
                let total: f32 = natural.iter().sum();
                let cols: Vec<f32> = if total <= w {
                    natural
                } else {
                    let even = w / ncols as f32;
                    // Les colonnes étroites gardent leur largeur, les autres se partagent le reste.
                    let narrow: f32 = natural.iter().filter(|&&n| n <= even).sum();
                    let wide: f32 = natural.iter().filter(|&&n| n > even).sum();
                    natural.iter().map(|&n| if n <= even { n } else { ((w - narrow) * n / wide.max(1.0)).max(48.0).floor() }).collect()
                };
                let mut out_rows = Vec::new();
                for (is_head, row) in &all {
                    let mut cells = Vec::new();
                    let mut h: f32 = 0.0;
                    for (c, &cw) in cols.iter().enumerate() {
                        let cell = row.get(c).cloned().unwrap_or_default();
                        let style = if *is_head { BOLD } else { 0 };
                        let spans: Vec<Span> = cell.iter().map(|s| Span { style: s.style | style, ..s.clone() }).collect();
                        let (job, links) = st.job(&spans, bs * 0.95, if *is_head { theme::TEXT } else { color }, FontFamily::Proportional, (cw - cell_pad * 2.0).max(10.0), None);
                        let g = fonts(job);
                        h = h.max(g.size().y);
                        cells.push((g, links));
                    }
                    out_rows.push(((h + 16.0).round(), cells));
                }
                let mut align = align.clone();
                align.resize(ncols, Align::Left);
                Body::Table { cols, align, rows: out_rows }
            }
            Kind::Image { src, alt, link, center } => {
                let alt_text = if alt.is_empty() { file_name(src) } else { alt.clone() };
                let alt_g = ui.fonts_mut(|f| f.layout(alt_text, FontId::proportional(bs * 0.9), theme::MUTED, (w - 40.0).max(40.0)));
                let path = Self::image_path(doc, src);
                let state = path.as_ref().and_then(|p| self.images.get(p));
                match state {
                    Some(Img::Ready(tex, size)) => {
                        let scale = (w / size.x.max(1.0)).min(1.0);
                        Body::Image { tex: Some(tex.clone()), size: *size * scale, alt: alt_g, link: link.clone(), center: *center }
                    }
                    Some(Img::Loading(_)) => Body::Image { tex: None, size: vec2(w.min(240.0), bs * 6.0), alt: alt_g, link: link.clone(), center: *center },
                    _ => {
                        let h = alt_g.size().y + 16.0;
                        Body::Image { tex: None, size: vec2((alt_g.size().x + 44.0).min(w), h), alt: alt_g, link: link.clone().or_else(|| (!is_local(src)).then(|| src.clone())), center: *center }
                    }
                }
            }
        }
    }

    /// Les points (ligne source, ordonnée) qui servent à synchroniser les défilements.
    fn set_blocks(&mut self, blocks: Vec<Block>, hashes: Vec<u64>, version: u64) {
        self.hashes = hashes;
        // Les anciens blocs sont libérés sur un autre fil (80 000 blocs : quelques millisecondes).
        let old = std::mem::replace(&mut self.blocks, blocks);
        if old.len() > 10_000 {
            std::thread::spawn(move || drop(old));
        }
        self.sync = None;
        self.anchors = self.blocks.iter().enumerate().filter_map(|(i, b)| b.anchor.clone().map(|a| (a.to_lowercase(), i))).collect();
        self.version = version;
    }

    /// Les points (ligne du code, hauteur dans l'aperçu), gardés tant que la mise en page et le
    /// nombre de lignes ne changent pas (80 000 blocs : quelques millisecondes à chaque image).
    fn sync_points(&mut self, doc: &Document) -> Arc<Vec<(f32, f32)>> {
        let lines = doc.len_lines();
        if let Some((n, pts)) = &self.sync
            && *n == lines
        {
            return pts.clone();
        }
        let pts = Arc::new(self.compute_sync_points(lines));
        self.sync = Some((lines, pts.clone()));
        pts
    }

    fn compute_sync_points(&self, lines: usize) -> Vec<(f32, f32)> {
        let mut pts: Vec<(f32, f32)> = Vec::with_capacity(self.items.len() + 2);
        pts.push((0.0, 0.0));
        for (b, it) in self.blocks.iter().zip(&self.items) {
            let l = b.line as f32;
            if pts.last().is_some_and(|p| p.0 >= l) {
                continue;
            }
            pts.push((l, it.y + PAD));
        }
        let end = lines as f32;
        if pts.last().is_some_and(|p| p.0 < end) {
            pts.push((end, self.total_h + PAD * 2.0));
        }
        pts
    }

    fn preview(&mut self, ui: &mut Ui, rect: Rect, view: &mut EditorView, doc: &mut Document, m: &Metrics, opts: &ViewOptions) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(rect, CornerRadius::ZERO, theme::EDITOR_BG);
        self.poll_images(&ctx);
        let body_size = ui.style().text_styles.get(&egui::TextStyle::Body).map_or(14.0, |f| f.size);
        let st = Style { bs: (body_size + 1.0).round(), mono: (m.font.size - 1.5).max(9.0), text: theme::mix(theme::MUTED, theme::TEXT, 0.82) };
        // Une analyse finie sur l'autre fil : adoptée.
        if let Some((v, slot)) = &self.parsing
            && let Some((blocks, hashes)) = slot.lock().ok().and_then(|mut s| s.take())
        {
            let v = *v;
            self.parsing = None;
            self.set_blocks(blocks, hashes, v);
        }
        if self.version != doc.version() {
            if doc.rope.len_bytes() <= PARSE_ASYNC_BYTES {
                let blocks = parse(&doc.rope.to_string());
                let hashes = blocks.iter().map(content_hash).collect();
                self.set_blocks(blocks, hashes, doc.version());
            } else if self.parsing.is_none() {
                // Une à la fois : la suivante partira de la version du moment.
                // Le texte est copié sur l'autre fil (25 Mo : 40 ms) ; la corde se clone sans frais.
                let (rope, v) = (doc.rope.clone(), doc.version());
                let slot: Arc<Mutex<Option<(Vec<Block>, Vec<u64>)>>> = Default::default();
                let out = slot.clone();
                std::thread::spawn(move || {
                    let blocks = parse(&rope.to_string());
                    let hashes = blocks.iter().map(content_hash).collect();
                    if let Ok(mut s) = out.lock() {
                        *s = Some((blocks, hashes));
                    }
                });
                self.parsing = Some((v, slot));
            }
        }
        if self.parsing.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        let col_w = ((rect.width() - PAD * 2.0).min(MAX_W).max(160.0) / 4.0).floor() * 4.0;
        let key = (self.version, col_w.to_bits(), st.bs.to_bits() ^ st.mono.to_bits(), self.img_gen);
        if self.key != Some(key) || !self.complete {
            // Ce qui est à l'écran (et un écran de part et d'autre) est mis en page d'abord.
            let near = (self.offset - rect.height()).max(0.0)..self.offset + rect.height() * 2.0;
            if !self.relayout(ui, doc, col_w, &st, near, self.key != Some(key)) {
                ctx.request_repaint();
            }
            self.key = Some(key);
        }
        let pts = self.sync_points(doc);
        let rows = view.scroll.y / m.line_h;
        // Rangées affichées (retour à la ligne compris) → ligne et fraction de ligne.
        let (vl, sub) = doc.vrow_to_line(rows.floor() as usize);
        let editor_line = vl as f32 + (sub as f32 + rows.fract()) / doc.line_rows(vl) as f32;
        let mut set = self.jump.take();
        let jumped = set.is_some();
        // Le côté qui a bougé mène : l'éditeur (défilement, saisie) ou l'aperçu (molette).
        let editor_moved = (view.scroll.y - self.editor_y).abs() > 0.5 || self.synced_version != self.version;
        self.synced_version = self.version;
        if set.is_none() && self.mode == Mode::Split && editor_moved {
            let y = interpolate(&pts, editor_line);
            if (y - self.offset).abs() > 0.5 {
                set = Some(y);
            }
        }
        // Aperçu seul : les touches de défilement.
        if self.mode == Mode::Preview && !opts.blocked {
            let page = (rect.height() - 60.0).max(40.0);
            let step = ui.input_mut(|i| {
                let mut d = 0.0;
                if i.consume_key(Modifiers::NONE, Key::PageDown) || i.consume_key(Modifiers::NONE, Key::Space) {
                    d += page;
                }
                if i.consume_key(Modifiers::NONE, Key::PageUp) {
                    d -= page;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    d += 48.0;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    d -= 48.0;
                }
                if i.consume_key(Modifiers::COMMAND, Key::Home) || i.consume_key(Modifiers::NONE, Key::Home) {
                    d = -1e9;
                }
                if i.consume_key(Modifiers::COMMAND, Key::End) || i.consume_key(Modifiers::NONE, Key::End) {
                    d = 1e9;
                }
                d
            });
            if step != 0.0 {
                set = Some((self.offset + step).clamp(0.0, (self.total_h + PAD * 2.0 - rect.height()).max(0.0)));
            }
        }
        let col_x = ((rect.width() - col_w) / 2.0).floor();
        let mut child = ui.new_child(UiBuilder::new().id_salt("md-preview").max_rect(rect));
        child.set_clip_rect(rect);
        let mut area = egui::ScrollArea::vertical().id_salt("md-scroll").auto_shrink(false).animated(false);
        if let Some(y) = set {
            area = area.vertical_scroll_offset(y.max(0.0));
        }
        let base = Self::base_dir(doc);
        let mut action = None;
        let mut status = None;
        let out = area.show_viewport(&mut child, |ui, vp| {
            ui.set_min_size(vec2(ui.available_width(), self.total_h + PAD * 2.0));
            let origin = ui.max_rect().min + vec2(col_x, PAD);
            let clip = ui.clip_rect();
            let resp = ui.interact(clip, ui.scope_id().with("md-click"), Sense::click());
            let pointer = if opts.blocked { None } else { resp.hover_pos() };
            let (a, s) = self.paint(ui, origin, vp, pointer, &st);
            if resp.clicked() {
                action = a;
            }
            status = s;
        });
        let off = out.state.clamped_offset().y;
        if (off - self.offset).abs() > 0.5 && (jumped || set.is_none()) {
            let line = interpolate(&pts.iter().map(|&(l, y)| (y, l)).collect::<Vec<_>>(), off);
            let l = line.floor().max(0.0);
            let li = (l as usize).min(doc.len_lines().saturating_sub(1));
            let row = doc.line_to_vrow(li);
            view.restore_scroll((row as f32 + (line - l) * doc.line_rows(li) as f32) * m.line_h);
        }
        self.offset = off;
        self.editor_y = view.scroll.y;
        // Adresse du lien survolé, en bas à gauche (comme un navigateur).
        if let Some(url) = status {
            let g = ui.fonts_mut(|f| f.layout_no_wrap(url, FontId::proportional((st.bs * 0.8).round()), theme::MUTED));
            let r = Rect::from_min_size(pos2(rect.left() + 8.0, rect.bottom() - g.size().y - 14.0), g.size() + vec2(16.0, 8.0));
            let painter = ui.painter().with_clip_rect(rect);
            painter.rect(r, CornerRadius::same(theme::RADIUS_SM), theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
            painter.galley(r.min + vec2(8.0, 4.0), g, theme::MUTED);
        }
        match action {
            Some(Action::Copy(text)) => ctx.copy_text(text),
            Some(Action::Toggle(i)) => toggle_task(doc, self.blocks.get(i).map_or(0, |b| b.line)),
            Some(Action::Link(url)) => match classify(&url, base.as_deref()) {
                Target::Web(u) => {
                    let _ = crate::platform::open_url(&u);
                }
                Target::Anchor(a) => {
                    if let Some(&i) = self.anchors.get(&a) {
                        self.jump = Some((self.items[i].y + PAD - 12.0).max(0.0));
                        ctx.request_repaint();
                    }
                }
                Target::File(path, line) => {
                    if path.is_file() {
                        ctx.data_mut(|d| d.insert_temp(Id::unique("mdview-open"), (path, line)));
                        ctx.request_repaint();
                    }
                }
                Target::None => {}
            },
            None => {}
        }
    }

    /// Dessine les blocs visibles ; renvoie l'action sous le pointeur et l'adresse survolée.
    fn paint(&mut self, ui: &Ui, origin: Pos2, vp: Rect, pointer: Option<Pos2>, st: &Style) -> (Option<Action>, Option<String>) {
        let painter = ui.painter();
        let bs = st.bs;
        let lh = (bs * 1.6).round();
        let top = vp.min.y - PAD;
        let first = self.items.partition_point(|it| it.y + it.h < top - bs * 2.0);
        let mut action = None;
        let mut status = None;
        let mut hand = false;
        let mut copied_seen = false;
        for i in first..self.items.len() {
            let it = &self.items[i];
            if it.y > vp.max.y {
                break;
            }
            let b = &self.blocks[i];
            let pos = origin + vec2(it.x, it.y);
            // Barres de citation.
            for q in 0..b.quote {
                let x = origin.x + q as f32 * QUOTE_W + 1.5;
                let c = match b.callout {
                    Some(c) if q + 1 == b.quote => callout_style(c).2,
                    _ => theme::BORDER_STRONG,
                };
                painter.line_segment([pos2(x, origin.y + it.bar_top), pos2(x, origin.y + it.y + it.h)], Stroke::new(3.0, c));
            }
            // Puce.
            if let Some(mk) = &b.marker {
                let cy = pos.y + lh / 2.0;
                let right = pos.x - 8.0;
                match mk {
                    Marker::Bullet => {
                        let c = pos2(pos.x - 14.0, cy);
                        match b.depth % 3 {
                            1 => {
                                painter.circle_filled(c, 2.8, theme::MUTED);
                            }
                            2 => {
                                painter.circle_stroke(c, 2.6, Stroke::new(1.2, theme::MUTED));
                            }
                            _ => {
                                painter.rect_filled(Rect::from_center_size(c, vec2(4.5, 4.5)), CornerRadius::same(1), theme::MUTED);
                            }
                        }
                    }
                    Marker::Number(n) => {
                        let g = ui.fonts_mut(|f| f.layout_no_wrap(format!("{n}."), FontId::proportional(bs), theme::MUTED));
                        painter.galley(pos2(right - g.size().x, cy - g.size().y / 2.0), g, theme::MUTED);
                    }
                    Marker::Footnote(label) => {
                        let g = ui.fonts_mut(|f| f.layout_no_wrap(format!("{label}."), FontId::proportional((bs * 0.85).round()), theme::ACCENT_TEXT));
                        painter.galley(pos2(right - g.size().x, cy - g.size().y / 2.0), g, theme::ACCENT_TEXT);
                    }
                    Marker::Task(done) => {
                        let r = Rect::from_center_size(pos2(pos.x - 13.0, cy), vec2(15.0, 15.0));
                        let over = pointer.is_some_and(|p| r.expand(3.0).contains(p));
                        if *done {
                            painter.rect_filled(r, CornerRadius::same(4), if over { theme::ACCENT } else { theme::ACCENT_FILL });
                            icons::paint(painter, Icon::Check, r.shrink(2.0), Color32::WHITE);
                        } else {
                            painter.rect(r, CornerRadius::same(4), theme::FIELD, Stroke::new(1.2, if over { theme::ACCENT } else { theme::BORDER_STRONG }), StrokeKind::Inside);
                        }
                        if over {
                            hand = true;
                            action = Some(Action::Toggle(i));
                        }
                    }
                }
            }
            match &*it.body {
                // Pas encore mis en page : rien, il le sera à l'image suivante.
                Body::Pending => {}
                Body::Text { galley, links, icon } => {
                    let mut gp = pos;
                    if let Some((ic, c)) = icon {
                        icons::paint(painter, *ic, Rect::from_center_size(pos2(pos.x + 8.0, pos.y + lh / 2.0), vec2(16.0, 16.0)), *c);
                        gp.x += 24.0;
                    }
                    if let Some(p) = pointer
                        && let Some(url) = link_at(galley, links, p - gp)
                    {
                        hand = true;
                        status = Some(url.clone());
                        action = Some(Action::Link(url));
                    }
                    painter.galley(gp, galley.clone(), st.text);
                }
                Body::Heading { galley, links, rule } => {
                    if let Some(p) = pointer
                        && let Some(url) = link_at(galley, links, p - pos)
                    {
                        hand = true;
                        status = Some(url.clone());
                        action = Some(Action::Link(url));
                    }
                    painter.galley(pos, galley.clone(), theme::TEXT);
                    if *rule {
                        let y = (pos.y + it.h - 1.0).round() + 0.5;
                        painter.line_segment([pos2(pos.x, y), pos2(origin.x + self.col_w(), y)], Stroke::new(1.0, theme::BORDER));
                    }
                }
                Body::Code { galley, label, text } => {
                    let r = Rect::from_min_max(pos, pos2(origin.x + self.col_w(), pos.y + it.h));
                    painter.rect(r, CornerRadius::same(theme::RADIUS), theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
                    painter.galley(pos + vec2(CODE_PAD, CODE_PAD), galley.clone(), theme::CODE_TEXT);
                    let over = pointer.is_some_and(|p| r.contains(p));
                    if let Some(l) = label
                        && !over
                    {
                        painter.galley(pos2(r.right() - l.size().x - 10.0, r.top() + 5.0), l.clone(), theme::FAINT);
                    }
                    if over {
                        let br = Rect::from_min_size(pos2(r.right() - 34.0, r.top() + 6.0), vec2(28.0, 26.0));
                        let on = pointer.is_some_and(|p| br.contains(p));
                        let done = self.copied == Some(i);
                        copied_seen |= done;
                        painter.rect(br, CornerRadius::same(theme::RADIUS_SM), if on { theme::RAISE_2 } else { theme::RAISE }, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
                        icons::paint(painter, if done { Icon::Check } else { Icon::Copy }, Rect::from_center_size(br.center(), vec2(15.0, 15.0)), if done { theme::SUCCESS } else if on { theme::TEXT } else { theme::MUTED });
                        if on {
                            hand = true;
                            status = Some(if done { t("Copié").to_string() } else { t("Copier le code").to_string() });
                            action = Some(Action::Copy(text.clone()));
                            if ui.input(|i| i.pointer.primary_clicked()) {
                                self.copied = Some(i);
                                copied_seen = true;
                            }
                        }
                    }
                }
                Body::Rule => {
                    let y = pos.y + 1.0;
                    painter.line_segment([pos2(pos.x, y), pos2(origin.x + self.col_w(), y)], Stroke::new(2.0, theme::BORDER));
                }
                Body::Table { cols, align, rows } => {
                    let total_w: f32 = cols.iter().sum();
                    let r = Rect::from_min_size(pos, vec2(total_w, it.h));
                    let mut y = pos.y;
                    let clip = painter.clip_rect();
                    for (ri, (h, cells)) in rows.iter().enumerate() {
                        // Seulement les lignes à l'écran (un tableau de mille lignes).
                        if y > clip.bottom() {
                            break;
                        }
                        if y + h < clip.top() {
                            y += h;
                            continue;
                        }
                        let row_r = Rect::from_min_size(pos2(pos.x, y), vec2(total_w, *h));
                        if ri == 0 {
                            painter.rect_filled(row_r, CornerRadius { nw: theme::RADIUS_SM, ne: theme::RADIUS_SM, sw: 0, se: 0 }, theme::RAISE);
                        } else if ri % 2 == 0 {
                            painter.rect_filled(row_r, CornerRadius::ZERO, theme::mix(theme::EDITOR_BG, theme::RAISE, 0.45));
                        }
                        let mut x = pos.x;
                        for (ci, (g, links)) in cells.iter().enumerate() {
                            let cw = cols[ci];
                            let inner = cw - 24.0;
                            let dx = match align[ci] {
                                Align::Left => 0.0,
                                Align::Center => ((inner - g.size().x) / 2.0).max(0.0),
                                Align::Right => (inner - g.size().x).max(0.0),
                            };
                            let gp = pos2(x + 12.0 + dx, y + 8.0);
                            if let Some(p) = pointer
                                && let Some(url) = link_at(g, links, p - gp)
                            {
                                hand = true;
                                status = Some(url.clone());
                                action = Some(Action::Link(url));
                            }
                            painter.galley(gp, g.clone(), st.text);
                            if ci > 0 {
                                painter.line_segment([pos2(x, y), pos2(x, y + h)], Stroke::new(1.0, theme::BORDER));
                            }
                            x += cw;
                        }
                        y += h;
                        if ri + 1 < rows.len() {
                            painter.line_segment([pos2(pos.x, y), pos2(pos.x + total_w, y)], Stroke::new(1.0, theme::BORDER));
                        }
                    }
                    painter.rect_stroke(r, CornerRadius::same(theme::RADIUS_SM), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
                }
                Body::Image { tex, size, alt, link, center } => {
                    let dx = if *center { ((self.col_w() - it.x - size.x) / 2.0).max(0.0) } else { 0.0 };
                    let r = Rect::from_min_size(pos + vec2(dx, 0.0), *size);
                    match tex {
                        Some(tex) => {
                            painter.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                        None => {
                            painter.rect(r, CornerRadius::same(theme::RADIUS_SM), theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
                            icons::paint_color(painter, Icon::IjImage, Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), vec2(16.0, 16.0)));
                            painter.galley(pos2(r.left() + 34.0, r.center().y - alt.size().y / 2.0), alt.clone(), theme::MUTED);
                        }
                    }
                    if let Some(l) = link
                        && pointer.is_some_and(|p| r.contains(p))
                    {
                        hand = true;
                        status = Some(l.clone());
                        action = Some(Action::Link(l.clone()));
                    }
                }
            }
        }
        if !copied_seen {
            self.copied = None;
        }
        if hand {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        (action, status)
    }

    fn col_w(&self) -> f32 {
        self.key.map_or(MAX_W, |k| f32::from_bits(k.1))
    }
}

/// Espace avant un bloc, en hauteurs de texte.
fn gap_between(prev: &Block, b: &Block) -> f32 {
    match &b.kind {
        Kind::Heading(level, _) => {
            if *level <= 2 {
                1.5
            } else {
                1.25
            }
        }
        _ if matches!(prev.kind, Kind::Heading(..)) => 0.6,
        _ if matches!(prev.kind, Kind::CalloutTitle(_)) => 0.3,
        _ if b.tight => 0.3,
        Kind::Code { .. } | Kind::Table { .. } | Kind::Image { .. } | Kind::Rule => 0.9,
        _ => 0.75,
    }
}

/// Le lien sous `p` (relatif au coin de la mise en page).
fn link_at(galley: &Galley, links: &[(Range<usize>, String)], p: Vec2) -> Option<String> {
    if links.is_empty() || p.x < 0.0 || p.y < 0.0 || p.x > galley.size().x || p.y > galley.size().y {
        return None;
    }
    let c = galley.cursor_from_pos(p).index.0;
    for idx in [c, c.saturating_sub(1)] {
        let a = galley.pos_from_cursor(egui::text::CCursor::new(idx));
        let b = galley.pos_from_cursor(egui::text::CCursor::new(idx + 1));
        if (a.min.y - b.min.y).abs() < 0.5 && p.x >= a.min.x.min(b.min.x) && p.x <= a.min.x.max(b.min.x) && p.y >= a.min.y && p.y <= a.max.y {
            return links.iter().find(|(r, _)| r.contains(&idx)).map(|(_, u)| u.clone());
        }
    }
    None
}

/// Coche ou décoche la case `[ ]` / `[x]` d'une ligne de liste.
fn toggle_task(doc: &mut Document, line: usize) {
    let text = doc.line_text(line).to_string();
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^\s*(?:>\s*)*(?:[-*+]|\d+[.)])\s+\[([ xX])\]").unwrap());
    let Some(m) = re.captures(&text).and_then(|c| c.get(1)) else { return };
    let col = text[..m.start()].chars().count();
    let start = doc.line_start(line) + col;
    let new = if m.as_str() == " " { "x" } else { " " };
    doc.apply(vec![(start..start + 1, new.to_string())], tenet_core::history::Kind::Other);
}

impl Preview {
    /// Les trois modes, en haut à droite de la zone : code, code et aperçu, aperçu.
    fn toggle_ui(&mut self, ui: &Ui, full: Rect, view: &mut EditorView, blocked: bool) {
        let modes = [(Mode::Editor, Icon::Code, t("Code seul")), (Mode::Split, Icon::Columns, t("Code et aperçu")), (Mode::Preview, Icon::Eye, t("Aperçu seul"))];
        let (bw, bh) = (28.0, 24.0);
        let size = vec2(bw * modes.len() as f32 + 4.0, bh + 4.0);
        let at = pos2(full.right() - size.x - 18.0, full.top() + 8.0);
        let mut chosen = None;
        egui::Area::new(ui.scope_id().with("md-modes")).order(egui::Order::Middle).fixed_pos(at).interactable(!blocked).show(ui.ctx(), |ui| {
            let (r, _) = ui.allocate_exact_size(size, Sense::hover());
            let painter = ui.painter();
            painter.rect(r, CornerRadius::same(theme::RADIUS), theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
            for (k, (mode, icon, label)) in modes.into_iter().enumerate() {
                let br = Rect::from_min_size(r.min + vec2(2.0 + k as f32 * bw, 2.0), vec2(bw, bh));
                let resp = ui.interact(br, ui.scope_id().with(("md-mode", k)), Sense::click());
                let on = self.mode == mode;
                if on || resp.hovered() {
                    painter.rect_filled(br, CornerRadius::same(theme::RADIUS_SM), if on { theme::RAISE_2 } else { theme::RAISE });
                }
                let c = if on { theme::ACCENT_TEXT } else if resp.hovered() { theme::TEXT } else { theme::MUTED };
                icons::paint(painter, icon, Rect::from_center_size(br.center(), vec2(15.0, 15.0)), c);
                if resp.clicked() {
                    chosen = Some(mode);
                }
                resp.on_hover_text(format!("{label}  ·  {}", crate::i18n::shortcut(crate::commands::entry(crate::commands::Cmd::MarkdownPreview).keys())));
            }
        });
        if let Some(mode) = chosen
            && mode != self.mode
        {
            self.mode = mode;
            if mode != Mode::Preview {
                view.focus();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    /// Un Markdown pathologique : 5 000 niveaux de citations ou de listes (retrait borné, pas
    /// de débordement de compteur), tableau, code et paragraphe démesurés (coupés, avec une note).
    #[test]
    fn pathological_documents_are_bounded() {
        let quotes = parse(&format!("{} citation\n", ">".repeat(5000)));
        assert!(!quotes.is_empty() && quotes.iter().all(|b| b.quote as usize <= MAX_NEST));
        let lists: String = (0..5000).map(|i| format!("{}- niveau {i}\n", "  ".repeat(i))).collect();
        let lists = parse(&lists);
        assert!(!lists.is_empty() && lists.iter().all(|b| b.depth as usize <= MAX_NEST));
        let mut table = String::from("| a | b | c | d | e |\n|---|---|---|---|---|\n");
        for i in 0..5000 {
            table.push_str(&format!("| {i} | x | y | z | w |\n"));
        }
        let t = parse(&table);
        let Kind::Table { rows, .. } = &t[0].kind else { panic!("{:?}", t[0]) };
        assert_eq!(rows.len(), MAX_TABLE_CELLS / 5);
        assert!(matches!(&t[1].kind, Kind::Para(s) if text(s).contains(&(5000 - MAX_TABLE_CELLS / 5).to_string())));
        let code = parse(&format!("```rust\n{}```\n", "let a = 1;\n".repeat(10_000)));
        let Kind::Code { text: c, .. } = &code[0].kind else { panic!() };
        assert_eq!(c.lines().count(), MAX_CODE_LINES);
        assert_eq!(code.len(), 2);
        let para = parse(&"*a **b _c `d ".repeat(50_000));
        let total: usize = para.iter().map(|b| match &b.kind { Kind::Para(s) => text(s).len(), _ => 0 }).sum();
        assert!(total < MAX_TEXT_CHARS + 500, "{total}");
    }

    #[test]
    fn headings_paragraphs_and_lines() {
        let b = parse("# Titre\n\nUn *petit* **texte**\nsur deux lignes.\n\n## Titre\n");
        assert_eq!(b.len(), 3);
        assert!(matches!(&b[0].kind, Kind::Heading(1, s) if text(s) == "Titre"));
        assert_eq!(b[0].anchor.as_deref(), Some("titre"));
        assert_eq!(b[2].anchor.as_deref(), Some("titre-1"));
        assert_eq!(b[1].line, 2);
        assert_eq!(b[2].line, 5);
        let Kind::Para(s) = &b[1].kind else { panic!() };
        assert_eq!(text(s), "Un petit texte sur deux lignes.");
        assert!(s.iter().any(|s| s.text == "petit" && s.style == ITALIC));
        assert!(s.iter().any(|s| s.text == "texte" && s.style == BOLD));
    }

    #[test]
    fn lists_tasks_and_nesting() {
        let b = parse("- a\n- [x] b\n  - c\n\n3. un\n4. deux\n");
        assert_eq!(b[0].marker, Some(Marker::Bullet));
        assert!(b[0].tight);
        assert_eq!(b[1].marker, Some(Marker::Task(true)));
        assert_eq!(b[2].depth, 2);
        assert_eq!(b[3].marker, Some(Marker::Number(3)));
        assert_eq!(b[4].marker, Some(Marker::Number(4)));
        assert_eq!(b[4].line, 5);
    }

    #[test]
    fn code_tables_and_quotes() {
        let b = parse("```php\necho 1;\n```\n\n| a | b |\n|:-:|--:|\n| 1 | `x` |\n\n> [!WARNING]\n> Prudence\n");
        assert_eq!(b[0].kind, Kind::Code { lang: "php".into(), text: "echo 1;".into() });
        let Kind::Table { align, head, rows } = &b[1].kind else { panic!("{:?}", b[1]) };
        assert_eq!(align, &[Align::Center, Align::Right]);
        assert_eq!(head.len(), 2);
        assert_eq!(rows[0][1][0].style, CODE);
        assert_eq!(b[2].kind, Kind::CalloutTitle(Callout::Warning));
        assert_eq!(b[3].quote, 1);
        assert_eq!(b[3].callout, Some(Callout::Warning));
    }

    #[test]
    fn links_images_footnotes_and_html() {
        let b = parse("Voir [la doc](docs/a.md#L3) et [^1].\n\n![logo](img/logo.png)\n\n[^1]: Une note.\n\n<p align=\"center\"><img src=\"x.svg\" alt=\"X\"></p>\n\n<h1>Projet &amp; co</h1>\n");
        let Kind::Para(s) = &b[0].kind else { panic!() };
        assert!(s.iter().any(|s| s.link.as_deref() == Some("docs/a.md#L3") && s.text == "la doc"));
        assert!(s.iter().any(|s| s.style == NOTE && s.link.as_deref() == Some("#fn-1")));
        assert!(matches!(&b[1].kind, Kind::Image { src, alt, .. } if src == "img/logo.png" && alt == "logo"));
        assert_eq!(b[2].marker, Some(Marker::Footnote("1".into())));
        assert_eq!(b[2].anchor.as_deref(), Some("fn-1"));
        assert!(matches!(&b[3].kind, Kind::Image { src, center: true, .. } if src == "x.svg"));
        assert!(matches!(&b[4].kind, Kind::Heading(1, s) if text(s) == "Projet & co"));
    }

    #[test]
    fn remote_badges_stay_inline() {
        let b = parse("[![CI](https://x/badge.svg)](https://x) [![v](https://y/v.svg)](https://y)\n");
        let Kind::Para(s) = &b[0].kind else { panic!("{:?}", b[0]) };
        assert_eq!(s.iter().filter(|s| s.image.is_some()).count(), 2);
        assert_eq!(s[0].link.as_deref(), Some("https://x"));
    }

    #[test]
    fn languages_slugs_and_targets() {
        assert_eq!(fence_language("python"), Language::Python);
        assert_eq!(fence_language("JS"), Language::JavaScript);
        assert_eq!(fence_language("console"), Language::Bash);
        assert_eq!(fence_language(""), Language::Plain);
        assert_eq!(fence_language("php"), Language::Php);
        assert_eq!(slug("Hello, World! (v2)"), "hello-world-v2");
        let base = Path::new("/p/docs");
        assert_eq!(classify("https://a.b/c", Some(base)), Target::Web("https://a.b/c".into()));
        assert_eq!(classify("#Install", Some(base)), Target::Anchor("install".into()));
        assert_eq!(classify("../src/main.rs#L10", Some(base)), Target::File(PathBuf::from("/p/docs/../src/main.rs"), Some(9)));
        assert_eq!(classify("a%20b.md", Some(base)), Target::File(PathBuf::from("/p/docs/a b.md"), None));
        assert_eq!(classify("javascript:alert(1)", Some(base)), Target::None);
    }

    #[test]
    fn php_snippets_are_highlighted() {
        let hl = code_highlights(Language::Php, "$a = strlen('x');");
        assert_eq!(hl.len(), 1);
        assert!(!hl[0].is_empty());
    }

    #[test]
    fn interpolates_between_points() {
        let pts = [(0.0, 0.0), (10.0, 100.0), (20.0, 120.0)];
        assert_eq!(interpolate(&pts, 5.0), 50.0);
        assert_eq!(interpolate(&pts, 15.0), 110.0);
        assert_eq!(interpolate(&pts, 30.0), 120.0);
        assert_eq!(interpolate(&pts, -1.0), 0.0);
    }

    #[test]
    fn strips_html() {
        assert_eq!(strip_tags("<p>a <b>b</b><!-- c --></p>\n  d&nbsp;e"), "a b d e");
    }
}

#[cfg(test)]
mod deep_tests {
    /// Un Markdown imbriqué sur des milliers de niveaux (citations, listes, liens, emphases,
    /// HTML) se lit sans faire déborder la pile, même sur un fil à la pile courte.
    #[test]
    fn deeply_nested_markdown_does_not_overflow_the_stack() {
        const N: usize = 20_000;
        let inputs = [
            format!("{}x\n", ">".repeat(N)),
            format!("{}x\n", "- ".repeat(N)),
            format!("{}x{}\n", "[".repeat(N), "](u)".repeat(N)),
            format!("{}x{}\n", "*".repeat(N), "*".repeat(N)),
            format!("{}x{}\n", "_a ".repeat(N), " a_".repeat(N)),
            format!("{}x{}\n", "<div>".repeat(N), "</div>".repeat(N)),
            format!("{}x{}\n", "![".repeat(N), "](i.png)".repeat(N)),
            format!("```json\n{}1{}\n```\n", "[".repeat(N), "]".repeat(N)),
        ];
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                for text in &inputs {
                    let _ = super::parse(text);
                }
                let _ = super::code_highlights(tenet_core::Language::Json, &format!("{}1{}", "[".repeat(N), "]".repeat(N)));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
