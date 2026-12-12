//! Traductions des textes du multibuffer (français, anglais, espagnol), à part de la grande table.

pub const TABLE: &[(&str, &str, &str)] = &[
    ("{} extrait(s) dans {} fichier(s)", "{} excerpt(s) in {} file(s)", "{} extracto(s) en {} archivo(s)"),
    ("{} endroit(s) non montré(s)", "{} place(s) not shown", "{} lugar(es) no mostrado(s)"),
    ("{} fichier(s) modifié(s) — Ctrl-S les enregistre", "{} file(s) changed — Ctrl-S saves them", "{} archivo(s) modificado(s) — Ctrl-S los guarda"),
    ("Chaque frappe va dans le fichier", "Every keystroke goes into the file", "Cada pulsación va al archivo"),
    ("Aucun extrait", "No excerpt", "Ningún extracto"),
    ("Plus de contexte au-dessus", "More context above", "Más contexto arriba"),
    ("Plus de contexte au-dessous", "More context below", "Más contexto abajo"),
    ("Rien à montrer en multibuffer", "Nothing to show in a multibuffer", "Nada que mostrar en un multibuffer"),
    ("Aucun problème dans les fichiers analysés", "No problem in the analyzed files", "Ningún problema en los archivos analizados"),
    ("Aucune modification non commitée", "No uncommitted change", "Ningún cambio sin confirmar"),
    ("Modifications non commitées", "Uncommitted changes", "Cambios sin confirmar"),
    ("Enregistré : {} fichier(s)", "Saved: {} file(s)", "Guardado: {} archivo(s)"),
    ("Ouvrir en multibuffer", "Open in a multibuffer", "Abrir en un multibuffer"),
    ("Chaque résultat dans un extrait modifiable en place", "Every result in an excerpt you can edit in place", "Cada resultado en un extracto editable en su sitio"),
    ("Ouvrir les modifications en multibuffer", "Open the changes in a multibuffer", "Abrir los cambios en un multibuffer"),
    ("Ouvrir en multibuffer (résultats, problèmes ou modifications)", "Open in a multibuffer (results, problems or changes)", "Abrir en un multibuffer (resultados, problemas o cambios)"),
    ("Multibuffer : problèmes", "Multibuffer: problems", "Multibuffer: problemas"),
    ("Multibuffer : modifications git non commitées", "Multibuffer: uncommitted git changes", "Multibuffer: cambios de git sin confirmar"),
];
