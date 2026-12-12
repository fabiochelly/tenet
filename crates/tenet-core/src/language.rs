//! Langages reconnus, d'après le nom du fichier.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Php,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Css,
    Html,
    Rust,
    Bash,
    Json,
    Yaml,
    Toml,
    Sql,
    Xml,
    Ini,
    Properties,
    Nginx,
    Pascal,
    Lua,
    /// Coloration simple, ligne par ligne (sans grammaire Tree-sitter à jour).
    Dockerfile,
    Conf,
    Markdown,
    /// Requêtes du client HTTP (`.http`, `.rest`, format d'IntelliJ).
    Http,
    /// Tables cron (`crontab`, `*.crontab`, `/etc/cron.d/*`), coloration ligne par ligne.
    Crontab,
    Plain,
}

impl Language {
    pub fn from_path(path: &Path) -> Self {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        // nginx : ses fichiers sont des .conf (ou des modèles) rangés sous un dossier nginx.
        let under_nginx = path.components().any(|c| c.as_os_str().to_str().is_some_and(|s| s.to_ascii_lowercase().contains("nginx")));
        if name == "dockerfile" || name.starts_with("dockerfile.") || name.ends_with(".dockerfile") || name == "containerfile" {
            return Self::Dockerfile;
        }
        if under_nginx && (ext == "conf" || name.ends_with(".conf.template") || ext == "template") || name == "nginx.conf" {
            return Self::Nginx;
        }
        // crontab : le fichier de la commande, ses variantes, et ceux de /etc/cron.d.
        let under_cron_d = path.parent().and_then(|p| p.file_name()).is_some_and(|d| d == "cron.d");
        if name == "crontab" || ext == "crontab" || ext == "cron" || under_cron_d && !name.contains('.') {
            return Self::Crontab;
        }
        match name.as_str() {
            ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".env" | "pkgbuild" => {
                return Self::Bash;
            }
            ".htaccess" | "redis.conf" | ".gitignore" | ".dockerignore" | ".gitattributes" => {
                return Self::Conf;
            }
            ".editorconfig" | ".my.cnf" => return Self::Ini,
            "cargo.lock" => return Self::Toml,
            _ => {}
        }
        if name.starts_with(".env.") {
            return Self::Bash;
        }
        match ext {
            "php" | "phtml" | "inc" | "php8" => Self::Php,
            "py" | "pyw" | "pyi" => Self::Python,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "css" => Self::Css,
            "html" | "htm" | "xhtml" | "twig" => Self::Html,
            "rs" => Self::Rust,
            "sh" | "bash" | "zsh" | "ksh" => Self::Bash,
            "json" | "jsonc" | "map" | "webmanifest" => Self::Json,
            "yml" | "yaml" | "neon" => Self::Yaml,
            "toml" => Self::Toml,
            "sql" => Self::Sql,
            "xml" | "svg" | "xsl" | "xsd" | "iml" | "plist" => Self::Xml,
            "ini" | "cnf" | "cfg" | "service" | "socket" | "timer" | "desktop" => Self::Ini,
            "properties" => Self::Properties,
            "pas" | "pp" | "dpr" | "lpr" | "dfm" | "lfm" => Self::Pascal,
            "lua" | "luau" => Self::Lua,
            "conf" | "template" => Self::Conf,
            "md" | "markdown" => Self::Markdown,
            "http" | "rest" => Self::Http,
            _ => Self::Plain,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Php => "PHP",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Tsx => "TSX",
            Self::Css => "CSS",
            Self::Html => "HTML",
            Self::Rust => "Rust",
            Self::Bash => "Shell",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Sql => "SQL",
            Self::Xml => "XML",
            Self::Ini => "INI",
            Self::Properties => "Properties",
            Self::Nginx => "nginx",
            Self::Pascal => "Pascal",
            Self::Lua => "Lua",
            Self::Dockerfile => "Dockerfile",
            Self::Conf => "Conf",
            Self::Markdown => "Markdown",
            Self::Http => "HTTP",
            Self::Crontab => "Crontab",
            Self::Plain => "Text",
        }
    }

    /// Commentaire de ligne : préfixe, et suffixe pour les langages qui n'ont que des blocs.
    pub fn line_comment(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Php | Self::JavaScript | Self::TypeScript | Self::Tsx | Self::Rust | Self::Pascal => Some(("//", "")),
            Self::Python | Self::Bash | Self::Yaml | Self::Toml | Self::Nginx | Self::Dockerfile | Self::Conf | Self::Properties | Self::Http | Self::Crontab => Some(("#", "")),
            Self::Ini => Some((";", "")),
            Self::Sql | Self::Lua => Some(("--", "")),
            Self::Css => Some(("/*", "*/")),
            Self::Html | Self::Xml | Self::Markdown => Some(("<!--", "-->")),
            Self::Json | Self::Plain => None,
        }
    }

    /// Une ligne qui se termine par l'un de ces caractères ouvre un bloc : la suivante est indentée.
    /// HTML ou Markdown : « < » et les marques d'emphase encadrent.
    pub fn is_markup(self) -> bool {
        matches!(self, Self::Html | Self::Markdown)
    }

    /// Un langage de programmation, où les guillemets encadrés s'échappent.
    pub fn is_code(self) -> bool {
        !matches!(self, Self::Plain | Self::Markdown | Self::Html | Self::Ini | Self::Properties | Self::Conf | Self::Dockerfile | Self::Yaml | Self::Toml | Self::Http | Self::Crontab)
    }

    pub fn opens_block(self, trimmed_line: &str) -> bool {
        let last = trimmed_line.chars().last();
        match self {
            Self::Python => matches!(last, Some(':' | '(' | '[' | '{')),
            Self::Yaml => matches!(last, Some(':')),
            Self::Plain | Self::Markdown | Self::Ini | Self::Properties | Self::Conf | Self::Dockerfile => false,
            _ => matches!(last, Some('{' | '(' | '[')),
        }
    }
}
