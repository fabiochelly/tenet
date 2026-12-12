//! Emmet dans l'éditeur : le réglage (activé, langages), et l'abréviation au curseur, prête à
//! déployer (Tab, la liste de complétion, la commande « Développer l'abréviation Emmet »).

use std::sync::RwLock;

use tenet_core::emmet::{self, Host, Syntax};
use tenet_core::templates::Template;
use tenet_core::{Document, Highlight, Language};

/// Les langages d'Emmet par défaut (`emmet_languages`). Le JavaScript sans JSX (« js ») n'y est
/// pas : un mot suivi de Tab y est trop souvent autre chose.
pub const DEFAULT_LANGUAGES: &[&str] = &["html", "php", "twig", "blade", "vue", "jsx", "tsx", "css", "scss", "sass", "less"];

/// Les langages où Emmet s'applique (aucun : désactivé) ; avant `configure`, ceux par défaut.
static CONFIG: RwLock<Option<Option<Vec<String>>>> = RwLock::new(None);

/// Applique les réglages (au démarrage et à chaque changement).
pub fn configure(s: &crate::settings::Settings) {
    let langs = s.emmet.then(|| s.emmet_languages.iter().map(|l| l.trim().trim_start_matches('.').to_ascii_lowercase()).collect());
    *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(langs);
}

/// Le nom d'Emmet du fichier (« blade », « scss »…), d'après son chemin ou son langage.
pub fn kind_of(doc: &Document) -> Option<&'static str> {
    let name = doc.path.as_deref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if name.ends_with(".blade.php") {
        return Some("blade");
    }
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    Some(match ext {
        "html" | "htm" | "xhtml" => "html",
        "php" | "phtml" => "php",
        "twig" => "twig",
        "vue" | "svelte" => "vue",
        "jsx" => "jsx",
        "tsx" => "tsx",
        "js" | "mjs" => "js",
        "css" => "css",
        "scss" => "scss",
        "sass" => "sass",
        "less" => "less",
        _ => match doc.language {
            Language::Html => "html",
            Language::Php => "php",
            Language::Css => "css",
            Language::Tsx => "tsx",
            _ => return None,
        },
    })
}

fn host_of(kind: &str) -> Host {
    match kind {
        "php" | "blade" => Host::Php,
        "jsx" | "tsx" | "js" => Host::Jsx,
        "css" | "scss" | "sass" | "less" => Host::Css,
        _ => Host::Html,
    }
}

/// Emmet s'applique-t-il à ce fichier ?
fn host(doc: &Document) -> Option<Host> {
    let kind = kind_of(doc)?;
    let cfg = CONFIG.read().unwrap_or_else(|e| e.into_inner());
    let on = match cfg.as_ref() {
        Some(langs) => langs.as_ref()?.iter().any(|l| l == kind),
        None => DEFAULT_LANGUAGES.contains(&kind),
    };
    on.then(|| host_of(kind))
}

/// L'abréviation qui finit au curseur (un seul curseur, sans sélection), si elle se déploie
/// ici : début (caractère) et modèle. Pas dans une chaîne, un commentaire, une balise, du PHP.
pub fn at_cursor(doc: &Document) -> Option<(usize, Template)> {
    if doc.sels.len() != 1 || !doc.primary().is_empty() {
        return None;
    }
    let host = host(doc)?;
    let head = doc.primary().head;
    let line = doc.line_of(head);
    let line_start = doc.line_start(line);
    if head == line_start || head - line_start > 2000 {
        return None;
    }
    // L'abréviation se termine au curseur : rien de collé après (sauf une fermeture).
    if head < doc.rope.len_chars() && doc.rope.char(head).is_alphanumeric() {
        return None;
    }
    let before_line: String = doc.rope.slice(line_start..head).to_string();
    let ctx_from = line_start.saturating_sub(20_000);
    let mut before: String = doc.rope.slice(ctx_from..line_start).to_string();
    // Le contexte s'arrête au début de l'abréviation (son `>` n'est pas la fin d'une balise).
    let guess = emmet::extract(&before_line, if host == Host::Css { Syntax::Css } else { Syntax::Html })?;
    before.push_str(&before_line[..guess]);
    let syntax = emmet::syntax_at(host, &before)?;
    let start_byte = emmet::extract(&before_line, syntax)?;
    let abbr = &before_line[start_byte..];
    let start_col = before_line[..start_byte].chars().count();
    // Pas dans une chaîne ni un commentaire (la coloration le sait, y compris dans le JSX).
    let col = head - line_start;
    let hl = doc.highlight_cols(line, start_col..col.max(start_col + 1));
    let quoted = |c: usize| hl.iter().any(|&(a, b, h)| a <= c && c < b && matches!(h, Highlight::String | Highlight::Comment | Highlight::HtmlValue | Highlight::SqlString | Highlight::Escape));
    if quoted(start_col) || quoted(col.saturating_sub(1)) {
        return None;
    }
    let t = emmet::expandable(abbr, syntax)?;
    Some((line_start + start_col, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(path: &str, text: &str) -> Document {
        let mut d = Document::new(text, Language::from_path(std::path::Path::new(path)));
        d.path = Some(path.into());
        d.set_cursor(text.chars().count(), false);
        d
    }

    #[test]
    fn found_where_it_makes_sense() {
        let ok = |path: &str, text: &str| at_cursor(&doc(path, text)).map(|(s, t)| (s, t.abbr));
        assert_eq!(ok("a.html", "<body>\n  ul>li*3"), Some((9, "ul>li*3".to_string())));
        assert_eq!(ok("a.html", "<div>p.x"), Some((5, "p.x".to_string())));
        assert_eq!(ok("a.php", "<?php echo 1; ?>\n<div>.row"), Some((22, ".row".to_string())));
        assert_eq!(ok("a.php", "<?php\n$a = div"), None);
        assert_eq!(ok("a.html", "<div class=\"ul>li"), None);
        assert_eq!(ok("a.html", "<!-- ul>li"), None);
        assert_eq!(ok("a.html", "hello"), None);
        assert_eq!(ok("a.css", "a {\n  m10"), Some((6, "m10".to_string())));
        assert_eq!(ok("a.css", "m10"), None);
        assert_eq!(ok("a.scss", ".a {\n  df"), Some((7, "df".to_string())));
        assert_eq!(ok("a.tsx", "return (\n  div.card>h2"), Some((11, "div.card>h2".to_string())));
        assert_eq!(ok("a.tsx", "const s = \"div.card"), None);
        assert_eq!(ok("a.js", "div.card"), None);
        assert_eq!(ok("a.rs", "div.card"), None);
    }
}
