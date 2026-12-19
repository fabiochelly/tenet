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

    /// Le langage d'un fichier dont on a le texte : celui du nom, précisé par le contenu là où
    /// l'extension est partagée par plusieurs formats.
    /// - `.map` : une source map est un objet JSON ; les autres (tables de caractères, cartes
    ///   d'un éditeur de liens) sont du texte.
    /// - `.cfg` : un INI commence par une section `[…]` (ou une clé `nom = valeur`) ; sinon,
    ///   c'est une configuration d'un autre format (HAProxy, options de compilateur…).
    pub fn from_path_text(path: &Path, text: &str) -> Self {
        let lang = Self::from_path(path);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let first = text.trim_start_matches('\u{feff}').trim_start();
        match (lang, ext.as_str()) {
            (Self::Json, "map") if !first.starts_with('{') => Self::Plain,
            (Self::Ini, "cfg") if !looks_like_ini(text) => Self::Conf,
            _ => lang,
        }
    }

    /// La grammaire de ce langage ne décrit pas ce fichier, d'un format voisin : elle sert à
    /// la coloration, ses erreurs de syntaxe n'en sont pas.
    /// - `.dfm`, `.lfm` : fiches de Delphi et de Lazarus (objets et propriétés), pas du Pascal ;
    /// - `.luau` : Luau ajoute à Lua les types, les expressions `if`, `continue`, `+=`…
    pub fn syntax_unchecked(path: &Path) -> bool {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        matches!(ext.as_str(), "dfm" | "lfm" | "luau")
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

/// Un texte de format INI : sa première ligne utile est une section `[…]` ou une clé
/// `nom = valeur` (commentaires `;` et `#` sautés).
fn looks_like_ini(text: &str) -> bool {
    let Some(line) = text.lines().map(|l| l.trim().trim_start_matches('\u{feff}')).find(|l| !l.is_empty() && !l.starts_with([';', '#'])) else { return true };
    if line.starts_with('[') {
        return line.ends_with(']');
    }
    line.split_once('=').is_some_and(|(k, _)| {
        let k = k.trim();
        !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
    })
}

#[cfg(test)]
mod tests {
    use super::Language;
    use std::path::Path;

    #[test]
    fn content_decides_for_shared_extensions() {
        let lang = |p: &str, t: &str| Language::from_path_text(Path::new(p), t);
        // .map : source map JSON, ou table de caractères / carte d'éditeur de liens.
        assert_eq!(lang("app.js.map", "{\"version\":3,\"sources\":[]}"), Language::Json);
        assert_eq!(lang("cp1252.map", "!00 U+0000 .notdef\n!01 U+0001 .notdef\n"), Language::Plain);
        assert_eq!(lang("projet.map", "\n Start         Length     Name                   Class\n"), Language::Plain);
        // .cfg : INI, ou un autre format.
        assert_eq!(lang("setup.cfg", "[metadata]\nname = x\n"), Language::Ini);
        assert_eq!(lang("a.cfg", "; réglages\nport = 80\n"), Language::Ini);
        assert_eq!(lang("haproxy.cfg", "global\n    maxconn 100\n"), Language::Conf);
        assert_eq!(lang("projet.cfg", "-$A8\n-$B-\n"), Language::Conf);
        // Les autres : le nom seul.
        assert_eq!(lang("a.json", "x"), Language::Json);
        assert_eq!(lang("a.ini", "global\n"), Language::Ini);
    }

    #[test]
    fn grammar_of_a_neighbour_format() {
        assert!(Language::syntax_unchecked(Path::new("Fiche.dfm")));
        assert!(Language::syntax_unchecked(Path::new("a/b.luau")));
        assert!(!Language::syntax_unchecked(Path::new("Unit1.pas")));
        assert!(!Language::syntax_unchecked(Path::new("init.lua")));
    }
}
