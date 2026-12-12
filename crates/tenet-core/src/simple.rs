//! Coloration ligne par ligne, par motifs, pour les fichiers sans grammaire Tree-sitter à jour :
//! Dockerfile, fichiers de configuration génériques (`key value`, .htaccess, redis.conf…) et
//! Markdown. Une ligne coûte quelques expressions régulières : rien à analyser d'avance.

use std::sync::OnceLock;

use regex::Regex;

use crate::language::Language;
use crate::syntax::Highlight;

struct Rule {
    re: Regex,
    /// Groupe de capture colorié (0 : tout le motif).
    group: usize,
    hl: Highlight,
}

fn rules(lang: Language) -> &'static [Rule] {
    fn r(pat: &str, group: usize, hl: Highlight) -> Rule {
        Rule { re: Regex::new(pat).expect("motif de coloration"), group, hl }
    }
    static DOCKER: OnceLock<Vec<Rule>> = OnceLock::new();
    static CONF: OnceLock<Vec<Rule>> = OnceLock::new();
    static MD: OnceLock<Vec<Rule>> = OnceLock::new();
    static HTTP: OnceLock<Vec<Rule>> = OnceLock::new();
    static CRON: OnceLock<Vec<Rule>> = OnceLock::new();
    match lang {
        Language::Dockerfile => DOCKER.get_or_init(|| {
            vec![
                r(r"(?i)^\s*(FROM|RUN|CMD|LABEL|MAINTAINER|EXPOSE|ENV|ADD|COPY|ENTRYPOINT|VOLUME|USER|WORKDIR|ARG|ONBUILD|STOPSIGNAL|HEALTHCHECK|SHELL)\b", 1, Highlight::Keyword),
                r(r"(?i)\s(AS)\s+\S+\s*$", 1, Highlight::Keyword),
                r(r"\s(--[\w-]+)(=\S*)?", 1, Highlight::Attribute),
                r(r"\b(apt-get|apk|pip|composer|npm|docker-php-ext-install|docker-php-ext-configure|pecl|curl|wget|chmod|chown|mkdir|rm|cp|mv|ln|echo|cd|sed|tar)\b", 1, Highlight::FunctionBuiltin),
                r(r"&&|\|\||\\$|\|", 0, Highlight::Operator),
                r(r"\b\d+(\.\d+)*\b", 0, Highlight::Number),
                r(r#""(?:[^"\\]|\\.)*"|'[^']*'"#, 0, Highlight::String),
                r(r"\$\{?\w+\}?", 0, Highlight::PhpVariable),
                r(r"^\s*#.*$", 0, Highlight::Comment),
            ]
        }),
        Language::Conf => CONF.get_or_init(|| {
            vec![
                r(r"^\s*(<\/?)(\w+)", 2, Highlight::Tag),
                r(r"^\s*([A-Za-z_][\w.\-]*)", 1, Highlight::Property),
                r(r"^\s*\[[^\]]*\]", 0, Highlight::Type),
                r(r"\b(on|off|yes|no|true|false|none|all)\b", 1, Highlight::ConstantBuiltin),
                r(r"\b\d+(\.\d+)?[kKmMgGsSh%]?\b", 0, Highlight::Number),
                r(r"[=:]", 0, Highlight::Operator),
                r(r#""(?:[^"\\]|\\.)*"|'[^']*'"#, 0, Highlight::String),
                r(r"[%$]\{?[\w:]+\}?", 0, Highlight::PhpVariable),
                r(r"^\s*[#;].*$|\s#\s.*$", 0, Highlight::Comment),
            ]
        }),
        Language::Markdown => MD.get_or_init(|| {
            vec![
                r(r"^\s*([-*+]|\d+\.)\s", 1, Highlight::Operator),
                r(r"\*\*[^*]+\*\*|__[^_]+__", 0, Highlight::Constant),
                r(r"(?:^|[^*])(\*[^*\s][^*]*\*)", 1, Highlight::Modifier),
                r(r"\[[^\]]*\]", 0, Highlight::Function),
                r(r"\]\(([^)]*)\)", 1, Highlight::String),
                r(r"`[^`]+`", 0, Highlight::String),
                r(r"^\s*>.*$", 0, Highlight::Comment),
                r(r"^\s*```.*$", 0, Highlight::Escape),
                r(r"^\s*#{1,6}\s.*$", 0, Highlight::Keyword),
            ]
        }),
        // Client HTTP : ligne de requête, en-têtes, variables, séparateurs ; le corps (JSON le
        // plus souvent) garde ses chaînes et ses nombres ; le script de réponse s'efface.
        Language::Http => HTTP.get_or_init(|| {
            vec![
                r(r"\b-?\d+(\.\d+)?\b|\b(true|false|null)\b", 0, Highlight::Number),
                r(r#""(?:[^"\\]|\\.)*""#, 0, Highlight::String),
                r(r#""(?:[^"\\]|\\.)*"\s*:"#, 0, Highlight::Property),
                r(r"^\s*(GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS|TRACE|CONNECT)\s+(\S+)", 2, Highlight::String),
                r(r"^\s*(GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS|TRACE|CONNECT)\b", 1, Highlight::Keyword),
                r(r"^\s*https?://\S+", 0, Highlight::String),
                r(r"\s(HTTP/[\d.]+)\s*$", 1, Highlight::Constant),
                r(r"^([A-Za-z][\w-]*)(:)\s", 1, Highlight::Property),
                r(r"^\s*<@?\s+\S.*$", 0, Highlight::Attribute),
                r(r"^\s*@[\w.-]+\s*=", 0, Highlight::Parameter),
                r(r"\{\{\s*\$?[\w.-]+(\([^)]*\))?\s*\}\}", 0, Highlight::PhpVariable),
                r(r"^\s*(#|//).*$|^\s*>\s*\{%.*$|^\s*%\}\s*$|^\s*<>.*$", 0, Highlight::Comment),
                r(r"^\s*(#|//)\s*(@[\w-]+)", 2, Highlight::Decorator),
                r(r"^\s*###.*$", 0, Highlight::Keyword),
            ]
        }),
        // crontab : les cinq champs de la planification (ou @daily…), les variables
        // d'environnement en tête, puis la commande colorée comme un script shell.
        Language::Crontab => CRON.get_or_init(|| {
            vec![
                r(r"&&|\|\||[|;>]|2>&1", 0, Highlight::Operator),
                r(r"\s(--?[\w-]+)", 1, Highlight::Attribute),
                r(r"\b(cd|php|python3?|node|bash|sh|curl|wget|find|rm|test|flock|nice|timeout|docker|echo)\b", 1, Highlight::FunctionBuiltin),
                r(r#""(?:[^"\\]|\\.)*"|'[^']*'"#, 0, Highlight::String),
                r(r"\$\{?\w+\}?|\$\(|%", 0, Highlight::PhpVariable),
                r(r"^\s*((?:[\d*/,\-]+|[A-Za-z]{3}(?:-[A-Za-z]{3})?)(?:\s+(?:[\d*/,\-]+|[A-Za-z]{3}(?:-[A-Za-z]{3})?)){4})\s", 1, Highlight::Number),
                r(r"^\s*(@(?:reboot|yearly|annually|monthly|weekly|daily|midnight|hourly))\b", 1, Highlight::Keyword),
                r(r"^\s*([A-Za-z_]\w*)\s*=", 1, Highlight::Property),
                r(r"^\s*#.*$", 0, Highlight::Comment),
            ]
        }),
        _ => &[],
    }
}

/// Les tranches (début, fin en caractères, catégorie) d'une ligne ; la dernière règle qui
/// couvre un caractère l'emporte (les commentaires et les chaînes sont donc à la fin).
pub fn highlight_line(lang: Language, line: &str) -> Vec<(usize, usize, Highlight)> {
    let rules = rules(lang);
    if rules.is_empty() || line.is_empty() || line.len() > 4000 {
        return Vec::new();
    }
    let mut paint: Vec<Option<Highlight>> = vec![None; line.len()];
    for rule in rules {
        for caps in rule.re.captures_iter(line) {
            if let Some(m) = caps.get(rule.group) {
                paint[m.start()..m.end()].fill(Some(rule.hl));
            }
        }
    }
    let mut out = Vec::new();
    let mut current: Option<(usize, Highlight)> = None;
    let mut col = 0;
    for (byte, _) in line.char_indices() {
        let v = paint[byte];
        if current.map(|c| Some(c.1)) != Some(v) {
            if let Some((s, hl)) = current.take() {
                out.push((s, col, hl));
            }
            current = v.map(|hl| (col, hl));
        }
        col += 1;
    }
    if let Some((s, hl)) = current {
        out.push((s, col, hl));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dockerfile_and_conf_lines() {
        let d = highlight_line(Language::Dockerfile, "RUN apt-get install -y curl && echo \"$HOME\"");
        assert_eq!(d[0], (0, 3, Highlight::Keyword));
        assert!(d.iter().any(|s| s.2 == Highlight::String));
        let c = highlight_line(Language::Conf, "maxmemory 256mb # limite");
        assert_eq!(c[0], (0, 9, Highlight::Property));
        assert_eq!(c.last().unwrap().2, Highlight::Comment);
        assert_eq!(highlight_line(Language::Markdown, "## Titre"), vec![(0, 8, Highlight::Keyword)]);
        let h = highlight_line(Language::Http, "POST {{host}}/api HTTP/1.1");
        assert_eq!(h[0], (0, 4, Highlight::Keyword));
        assert!(h.contains(&(5, 13, Highlight::PhpVariable)));
        assert_eq!(h.last().unwrap(), &(18, 26, Highlight::Constant));
        assert_eq!(highlight_line(Language::Http, "Content-Type: x")[0], (0, 12, Highlight::Property));
        assert_eq!(highlight_line(Language::Http, "### Connexion"), vec![(0, 13, Highlight::Keyword)]);
        assert_eq!(highlight_line(Language::Http, "# @name login")[1], (2, 7, Highlight::Decorator));
    }

    #[test]
    fn crontab_lines() {
        let c = highlight_line(Language::Crontab, "*/5 2-4 * * mon-fri cd /app && php run.php > /dev/null 2>&1");
        assert_eq!(c[0], (0, 19, Highlight::Number));
        assert!(c.iter().any(|s| s.2 == Highlight::Operator));
        assert!(c.iter().any(|s| s.2 == Highlight::FunctionBuiltin));
        assert_eq!(highlight_line(Language::Crontab, "@daily /x.sh")[0], (0, 6, Highlight::Keyword));
        assert_eq!(highlight_line(Language::Crontab, "MAILTO=\"\"")[0], (0, 6, Highlight::Property));
        assert_eq!(highlight_line(Language::Crontab, "# 0 * * * * x"), vec![(0, 13, Highlight::Comment)]);
        use std::path::Path;
        for p in ["crontab", "app.crontab", "jobs.cron", "/etc/cron.d/backup"] {
            assert_eq!(Language::from_path(Path::new(p)), Language::Crontab, "{p}");
        }
    }
}
