//! Les modèles de code (`<config>/tenet/templates.json`) : créés avec ceux par défaut au premier
//! usage, relus quand le fichier change. Une erreur de syntaxe garde les modèles par défaut.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tenet_core::Language;
use tenet_core::templates::{self, Template};

pub fn path() -> Option<PathBuf> {
    Some(crate::settings::path()?.with_file_name("templates.json"))
}

struct Loaded {
    stamp: Option<SystemTime>,
    all: Arc<Vec<(String, Template)>>,
    error: Option<String>,
}

static CACHE: Mutex<Option<Loaded>> = Mutex::new(None);

/// Tous les modèles (famille, modèle), relus si le fichier a changé.
fn all() -> Arc<Vec<(String, Template)>> {
    let file = path();
    let stamp = file.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = cache.as_ref()
        && l.stamp == stamp
        && stamp.is_some()
    {
        return l.all.clone();
    }
    let mut error = None;
    let list = match file.as_ref().map(std::fs::read_to_string) {
        Some(Ok(text)) => match templates::parse(&text) {
            Ok(v) => v,
            Err(e) => {
                error = Some(e);
                templates::parse(&templates::default_json()).unwrap_or_default()
            }
        },
        _ => {
            // Pas encore de fichier : il est écrit, pour être modifié.
            let json = templates::default_json();
            if let Some(p) = &file {
                if let Some(dir) = p.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(p, &json);
            }
            templates::parse(&json).unwrap_or_default()
        }
    };
    let stamp = file.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    let all = Arc::new(list);
    *cache = Some(Loaded { stamp, all: all.clone(), error });
    all
}

/// Les modèles d'un langage.
pub fn for_language(lang: Language) -> Vec<Template> {
    let Some(fam) = templates::family(lang) else { return Vec::new() };
    all().iter().filter(|(f, _)| f == fam).map(|(_, t)| t.clone()).collect()
}

/// L'erreur de lecture du fichier, s'il y en a une.
pub fn error() -> Option<String> {
    all();
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|l| l.error.clone())
}
