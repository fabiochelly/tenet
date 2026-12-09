//! Langue de l'interface : français, anglais, espagnol. Les textes sont écrits en français dans
//! le code ; `t` donne leur traduction (une recherche dans une table construite une fois), et
//! `tr!` remplit en plus les `{}` dans l'ordre. Un texte absent de la table reste en français.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Fr,
    En,
    Es,
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        2 => Lang::Es,
        _ => Lang::Fr,
    }
}

/// Choisit la langue : « fr », « en », « es », ou « auto » (celle du système, anglais à défaut).
pub fn set(setting: &str) {
    let code = match setting.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => system(),
        s => s.chars().take(2).collect(),
    };
    let l = match code.as_str() {
        "fr" => Lang::Fr,
        "es" => Lang::Es,
        _ => Lang::En,
    };
    CURRENT.store(l as u8, Ordering::Relaxed);
}

/// La langue du système, en deux lettres. Linux : variables de l'environnement, sans appel.
#[cfg(not(any(windows, target_os = "macos")))]
fn system() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
        .map(|v| v.chars().take(2).collect::<String>().to_ascii_lowercase())
        .unwrap_or_default()
}

#[cfg(any(windows, target_os = "macos"))]
fn system() -> String {
    sys_locale::get_locale().map(|v| v.chars().take(2).collect::<String>().to_ascii_lowercase()).unwrap_or_default()
}

fn table() -> &'static HashMap<&'static str, (&'static str, &'static str)> {
    static T: OnceLock<HashMap<&'static str, (&'static str, &'static str)>> = OnceLock::new();
    T.get_or_init(|| TABLE.iter().map(|&(fr, en, es)| (fr, (en, es))).collect())
}

/// Un texte de l'interface dans la langue choisie.
pub fn t(fr: &'static str) -> &'static str {
    match lang() {
        Lang::Fr => fr,
        Lang::En => table().get(fr).map_or(fr, |p| p.0),
        Lang::Es => table().get(fr).map_or(fr, |p| p.1),
    }
}

/// Remplit les `{}` d'un modèle, dans l'ordre.
pub fn fill(template: &str, args: &[&dyn std::fmt::Display]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(template.len() + 16);
    let mut args = args.iter();
    let mut rest = template;
    while let Some(i) = rest.find("{}") {
        out.push_str(&rest[..i]);
        if let Some(a) = args.next() {
            let _ = write!(out, "{a}");
        }
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

/// `tr!("Projet : {}", nom)` : le modèle traduit, puis rempli.
macro_rules! tr {
    ($k:literal $(, $a:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::t($k), &[$(&$a as &dyn std::fmt::Display),*])
    };
}
pub(crate) use tr;

/// Le nom d'une touche, tel qu'affiché sur les touches dessinées.
pub fn key(k: &str) -> &str {
    let (en, es) = match k {
        "Maj" => ("Shift", "Mayús"),
        "Espace" => ("Space", "Espacio"),
        "molette" => ("Wheel", "Rueda"),
        "moins" => ("Minus", "Menos"),
        "plus" => ("Plus", "Más"),
        "clic" => ("Click", "Clic"),
        "Échap" => ("Esc", "Esc"),
        "Entrée" => ("Enter", "Intro"),
        "Suppr" => ("Del", "Supr"),
        _ => return k,
    };
    match lang() {
        Lang::Fr => k,
        Lang::En => en,
        Lang::Es => es,
    }
}

/// Un raccourci affiché (« Ctrl-Maj-K », « F4 · Alt-J ») dans la langue de l'interface.
pub fn shortcut(s: &str) -> String {
    s.split(" · ")
        .map(|alt| {
            if alt.chars().count() <= 1 {
                return alt.to_string();
            }
            // « Ctrl-moins » mais aussi « Ctrl--» : un tiret final est la touche elle-même.
            let mut parts: Vec<String> = Vec::new();
            for p in alt.split('-') {
                if p.is_empty() {
                    if parts.last().is_some_and(|l: &String| l != "-") {
                        parts.push("-".into());
                    }
                } else {
                    parts.push(key(p).to_string());
                }
            }
            parts.join("-").replace("--", "-")
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// (français, anglais, espagnol)
const TABLE: &[(&str, &str, &str)] = &[
    // Menus
    ("Fichier", "File", "Archivo"),
    ("Édition", "Edit", "Edición"),
    ("Sélection", "Selection", "Selección"),
    ("Affichage", "View", "Ver"),
    ("Aller à", "Go to", "Ir a"),
    ("Code", "Code", "Código"),
    ("Outils", "Tools", "Herramientas"),
    ("Aide", "Help", "Ayuda"),
    ("Menu", "Menu", "Menú"),
    ("Projets récents", "Recent projects", "Proyectos recientes"),
    // Commandes
    ("Nouveau fichier", "New file", "Nuevo archivo"),
    ("Ouvrir un fichier…", "Open file…", "Abrir archivo…"),
    ("Ouvrir un fichier", "Open file", "Abrir archivo"),
    ("Ouvrir un projet…", "Open project…", "Abrir proyecto…"),
    ("Ouvrir un projet", "Open project", "Abrir proyecto"),
    ("Enregistrer", "Save", "Guardar"),
    ("Enregistrer sous…", "Save as…", "Guardar como…"),
    ("Enregistrer sous", "Save as", "Guardar como"),
    ("Tout enregistrer", "Save all", "Guardar todo"),
    ("Fermer l'onglet", "Close tab", "Cerrar pestaña"),
    ("Rouvrir l'onglet fermé", "Reopen closed tab", "Reabrir pestaña cerrada"),
    ("Quitter", "Quit", "Salir"),
    ("Annuler", "Undo", "Deshacer"),
    ("Rétablir", "Redo", "Rehacer"),
    ("Couper", "Cut", "Cortar"),
    ("Copier", "Copy", "Copiar"),
    ("Coller", "Paste", "Pegar"),
    ("Copier le chemin du fichier", "Copy file path", "Copiar ruta del archivo"),
    ("Tout sélectionner", "Select all", "Seleccionar todo"),
    ("Dupliquer la ligne ou la sélection", "Duplicate line or selection", "Duplicar línea o selección"),
    ("Supprimer la ligne", "Delete line", "Eliminar línea"),
    ("Commenter / décommenter", "Comment / uncomment", "Comentar / descomentar"),
    ("Rechercher…", "Find…", "Buscar…"),
    ("Remplacer…", "Replace…", "Reemplazar…"),
    ("Rechercher dans le projet…", "Find in project…", "Buscar en el proyecto…"),
    ("Remplacer dans le projet…", "Replace in project…", "Reemplazar en el proyecto…"),
    ("Ajouter l'occurrence suivante", "Add next occurrence", "Añadir siguiente coincidencia"),
    ("Sélectionner toutes les occurrences", "Select all occurrences", "Seleccionar todas las coincidencias"),
    ("Ajouter un curseur au-dessus", "Add cursor above", "Añadir cursor arriba"),
    ("Ajouter un curseur au-dessous", "Add cursor below", "Añadir cursor abajo"),
    ("Monter la ligne", "Move line up", "Subir línea"),
    ("Descendre la ligne", "Move line down", "Bajar línea"),
    ("Indenter", "Indent", "Sangrar"),
    ("Désindenter", "Outdent", "Quitar sangría"),
    ("Explorateur", "Explorer", "Explorador"),
    ("Problèmes", "Problems", "Problemas"),
    ("Séparateurs de méthodes", "Method separators", "Separadores de métodos"),
    ("Agrandir le code", "Zoom in", "Ampliar código"),
    ("Réduire le code", "Zoom out", "Reducir código"),
    ("Taille du code par défaut", "Reset zoom", "Tamaño de código por defecto"),
    ("Palette de commandes…", "Command palette…", "Paleta de comandos…"),
    ("Fichier…", "File…", "Archivo…"),
    ("Symbole du projet…", "Project symbol…", "Símbolo del proyecto…"),
    ("Méthode du fichier…", "Method in file…", "Método del archivo…"),
    ("Ligne…", "Line…", "Línea…"),
    ("Déclaration", "Declaration", "Declaración"),
    ("Méthode précédente", "Previous method", "Método anterior"),
    ("Méthode suivante", "Next method", "Método siguiente"),
    ("Problème suivant", "Next problem", "Problema siguiente"),
    ("Problème précédent", "Previous problem", "Problema anterior"),
    ("Onglet suivant", "Next tab", "Pestaña siguiente"),
    ("Onglet précédent", "Previous tab", "Pestaña anterior"),
    ("Compléter", "Complete", "Completar"),
    ("Documentation rapide", "Quick documentation", "Documentación rápida"),
    ("Infos sur les paramètres", "Parameter info", "Información de parámetros"),
    ("{} erreur(s), {} avertissement(s)", "{} error(s), {} warning(s)", "{} error(es), {} advertencia(s)"),
    ("Modèle introuvable", "Model not found", "Modelo no encontrado"),
    ("Étendre la sélection", "Extend selection", "Ampliar selección"),
    ("Réduire la sélection", "Shrink selection", "Reducir selección"),
    ("Joindre les lignes", "Join lines", "Unir líneas"),
    ("Majuscules / minuscules", "Toggle case", "Mayúsculas / minúsculas"),
    ("Fichiers récents…", "Recent files…", "Archivos recientes…"),
    ("Fichiers récents", "Recent files", "Archivos recientes"),
    ("Retour", "Back", "Atrás"),
    ("Avancer", "Forward", "Adelante"),
    ("Rechercher les usages", "Find usages", "Buscar usos"),
    ("Renommer…", "Rename…", "Renombrar…"),
    ("Aucun symbole sous le curseur", "No symbol at the cursor", "Ningún símbolo bajo el cursor"),
    ("Usages de « {} » dans ce fichier", "Usages of “{}” in this file", "Usos de «{}» en este archivo"),
    ("Usages de « {} »", "Usages of “{}”", "Usos de «{}»"),
    ("{} occurrence(s) renommée(s)", "{} occurrence(s) renamed", "{} ocurrencia(s) renombrada(s)"),
    ("Renommer « {} » en « {} »", "Rename “{}” to “{}”", "Renombrar «{}» a «{}»"),
    ("Renommer « {} »", "Rename “{}”", "Renombrar «{}»"),
    ("Entrée : renommer dans la fonction", "Enter: rename in the function", "Intro: renombrar en la función"),
    ("Entrée : aperçu des remplacements dans le projet", "Enter: preview replacements in the project", "Intro: vista previa de los reemplazos en el proyecto"),
    ("Signet", "Bookmark", "Marcador"),
    ("Signets…", "Bookmarks…", "Marcadores…"),
    ("Signets", "Bookmarks", "Marcadores"),
    ("Aucun signet (F11 pour en poser un)", "No bookmarks (F11 to add one)", "Sin marcadores (F11 para añadir)"),
    ("Annoter avec git blame", "Annotate with git blame", "Anotar con git blame"),
    ("Historique local du fichier…", "Local file history…", "Historial local del archivo…"),
    ("Historique local", "Local history", "Historial local"),
    ("Aucune version enregistrée de ce fichier", "No saved version of this file", "No hay versiones guardadas de este archivo"),
    ("Entrée : comparer · Maj-Entrée : restaurer", "Enter: compare · Shift-Enter: restore", "Intro: comparar · Mayús-Intro: restaurar"),
    ("version actuelle", "current version", "versión actual"),
    ("Version du {} restaurée (Ctrl-Z pour annuler)", "Version of {} restored (Ctrl-Z to undo)", "Versión del {} restaurada (Ctrl-Z para deshacer)"),
    ("Ouvrir un terminal", "Open a terminal", "Abrir una terminal"),
    ("Terminal : {}", "Terminal: {}", "Terminal: {}"),
    ("Reformater le code", "Reformat code", "Reformatear código"),
    ("Pas de formateur pour ce langage", "No formatter for this language", "Sin formateador para este lenguaje"),
    ("Code reformaté ({})", "Code reformatted ({})", "Código reformateado ({})"),
    ("{} ligne(s) réindentée(s)", "{} line(s) reindented", "{} línea(s) reindentada(s)"),
    ("git blame : {}", "git blame: {}", "git blame: {}"),
    ("Changer de style (camel → snake → SCREAMING → kebab → Pascal)", "Switch style (camel → snake → SCREAMING → kebab → Pascal)", "Cambiar estilo (camel → snake → SCREAMING → kebab → Pascal)"),
    ("En camelCase", "To camelCase", "A camelCase"),
    ("En PascalCase", "To PascalCase", "A PascalCase"),
    ("En snake_case", "To snake_case", "A snake_case"),
    ("En SCREAMING_SNAKE_CASE", "To SCREAMING_SNAKE_CASE", "A SCREAMING_SNAKE_CASE"),
    ("En kebab-case", "To kebab-case", "A kebab-case"),
    ("En dot.case", "To dot.case", "A dot.case"),
    ("En mots séparés", "To separate words", "A palabras separadas"),
    ("En Mots Capitalisés", "To Capitalized Words", "A Palabras Capitalizadas"),
    ("En phrase (majuscule initiale)", "To sentence case", "A tipo oración"),
    ("En MAJUSCULES", "To UPPER CASE", "A MAYÚSCULAS"),
    ("En minuscules", "To lower case", "A minúsculas"),
    ("Inverser la casse", "Swap case", "Invertir mayúsculas"),
    ("Inverser les lettres", "Reverse letters", "Invertir letras"),
    ("Retirer les accents", "Remove accents", "Quitar acentos"),
    ("Supprimer les espaces aux extrémités", "Trim", "Recortar espacios"),
    ("Supprimer tous les espaces", "Remove all spaces", "Quitar todos los espacios"),
    ("Réduire les espaces multiples", "Collapse whitespace", "Reducir espacios múltiples"),
    ("Échanger guillemets simples et doubles", "Swap single and double quotes", "Intercambiar comillas simples y dobles"),
    ("Échapper (chaîne JS / PHP / Java)", "Escape (JS / PHP / Java string)", "Escapar (cadena JS / PHP / Java)"),
    ("Déséchapper (chaîne JS / PHP / Java)", "Unescape (JS / PHP / Java string)", "Desescapar (cadena JS / PHP / Java)"),
    ("Échapper (JSON)", "Escape (JSON)", "Escapar (JSON)"),
    ("Déséchapper (JSON)", "Unescape (JSON)", "Desescapar (JSON)"),
    ("Échapper (HTML / XML)", "Escape (HTML / XML)", "Escapar (HTML / XML)"),
    ("Déséchapper (HTML / XML)", "Unescape (HTML / XML)", "Desescapar (HTML / XML)"),
    ("Échapper (SQL)", "Escape (SQL)", "Escapar (SQL)"),
    ("Déséchapper (SQL)", "Unescape (SQL)", "Desescapar (SQL)"),
    ("Échapper (expression régulière)", "Escape (regular expression)", "Escapar (expresión regular)"),
    ("Encoder pour une URL", "URL encode", "Codificar para URL"),
    ("Décoder une URL", "URL decode", "Decodificar URL"),
    ("Encoder en Base64", "Base64 encode", "Codificar en Base64"),
    ("Décoder du Base64", "Base64 decode", "Decodificar Base64"),
    ("Empreinte MD5", "MD5 hash", "Hash MD5"),
    ("Empreinte SHA-1", "SHA-1 hash", "Hash SHA-1"),
    ("Empreinte SHA-256", "SHA-256 hash", "Hash SHA-256"),
    ("Trier les lignes (A → Z)", "Sort lines (A → Z)", "Ordenar líneas (A → Z)"),
    ("Trier les lignes (Z → A)", "Sort lines (Z → A)", "Ordenar líneas (Z → A)"),
    ("Trier les lignes sans tenir compte de la casse", "Sort lines, case insensitive", "Ordenar líneas sin distinguir mayúsculas"),
    ("Trier les lignes (ordre naturel : 2 avant 10)", "Sort lines (natural order: 2 before 10)", "Ordenar líneas (orden natural: 2 antes de 10)"),
    ("Trier les lignes par longueur", "Sort lines by length", "Ordenar líneas por longitud"),
    ("Inverser l'ordre des lignes", "Reverse line order", "Invertir el orden de las líneas"),
    ("Mélanger les lignes", "Shuffle lines", "Mezclar líneas"),
    ("Supprimer les lignes en double", "Remove duplicate lines", "Quitar líneas duplicadas"),
    ("Supprimer les lignes vides", "Remove empty lines", "Quitar líneas vacías"),
    ("Supprimer les espaces en fin de ligne", "Trim trailing whitespace", "Quitar espacios al final de línea"),
    ("Aligner en colonnes (sur =, =>, :, |, ,)", "Align to columns (on =, =>, :, |, ,)", "Alinear en columnas (en =, =>, :, |, ,)"),
    ("Numéroter les lignes", "Number lines", "Numerar líneas"),
    ("Trier les éléments séparés par des virgules", "Sort comma-separated items", "Ordenar elementos separados por comas"),
    ("Incrémenter les nombres", "Increment numbers", "Incrementar números"),
    ("Décrémenter les nombres", "Decrement numbers", "Decrementar números"),
    ("Créer une suite (un nombre par curseur)", "Create sequence (one number per cursor)", "Crear secuencia (un número por cursor)"),
    ("Manipulation de texte…", "String manipulation…", "Manipulación de texto…"),
    ("Manipulation de texte", "String manipulation", "Manipulación de texto"),
    ("Changer de style de nommage", "Switch naming style", "Cambiar estilo de nombre"),
    ("Opération…", "Operation…", "Operación…"),
    ("Rien à transformer", "Nothing to transform", "Nada que transformar"),
    ("Actions contextuelles…", "Show context actions…", "Acciones contextuales…"),
    ("Aucune action ici", "No action here", "Ninguna acción aquí"),
    ("Remplacer les apostrophes par des guillemets", "Replace single quotes with double quotes", "Reemplazar comillas simples por dobles"),
    ("Remplacer les guillemets par des apostrophes", "Replace double quotes with single quotes", "Reemplazar comillas dobles por simples"),
    ("Convertir en chaîne simple", "Convert to plain string", "Convertir en cadena simple"),
    ("Convertir en littéral de gabarit", "Convert to template literal", "Convertir en plantilla literal"),
    ("Couper la chaîne ici", "Split string here", "Dividir la cadena aquí"),
    ("Remplacer l'interpolation par une concaténation", "Replace interpolation with concatenation", "Reemplazar interpolación por concatenación"),
    ("Remplacer le gabarit par une concaténation", "Replace template with concatenation", "Reemplazar plantilla por concatenación"),
    ("Joindre les chaînes", "Join string literals", "Unir las cadenas"),
    ("Remplacer la concaténation par une interpolation", "Replace concatenation with interpolation", "Reemplazar concatenación por interpolación"),
    ("Remplacer la concaténation par un gabarit", "Replace concatenation with template literal", "Reemplazar concatenación por plantilla"),
    ("Inverser les opérandes", "Flip operands", "Invertir operandos"),
    ("Remplacer == par ===", "Replace == with ===", "Reemplazar == por ==="),
    ("Remplacer != par !==", "Replace != with !==", "Reemplazar != por !=="),
    ("Remplacer === par ==", "Replace === with ==", "Reemplazar === por =="),
    ("Remplacer !== par !=", "Replace !== with !=", "Reemplazar !== por !="),
    ("Inverser la condition du if", "Invert if condition", "Invertir la condición del if"),
    ("Retirer les accolades", "Remove braces", "Quitar las llaves"),
    ("Ajouter des accolades", "Add braces", "Añadir llaves"),
    ("Utiliser la syntaxe courte des tableaux", "Convert to short array syntax", "Usar la sintaxis corta de arrays"),
    ("Utiliser la syntaxe array()", "Convert to array() syntax", "Usar la sintaxis array()"),
    ("Remplacer par l'opérateur ??", "Replace with ?? operator", "Reemplazar por el operador ??"),
    ("Ajouter un PHPDoc", "Add PHPDoc", "Añadir PHPDoc"),
    ("Remplacer var par let", "Replace var with let", "Reemplazar var por let"),
    ("Remplacer var par const", "Replace var with const", "Reemplazar var por const"),
    ("Convertir en fonction fléchée", "Convert to arrow function", "Convertir en función flecha"),
    ("Convertir en corps d'expression", "Convert to expression body", "Convertir en cuerpo de expresión"),
    ("Convertir en corps de bloc", "Convert to block body", "Convertir en cuerpo de bloque"),
    ("Encadrer la sélection en tapant un guillemet ou une parenthèse", "Surround selection when typing a quote or bracket", "Envolver la selección al teclear comillas o paréntesis"),
    ("Parcourir…", "Browse…", "Examinar…"),
    ("Choisir n'importe quel dossier", "Pick any folder", "Elegir cualquier carpeta"),
    ("Projet ou chemin…", "Project or path…", "Proyecto o ruta…"),
    ("Entrée : dans cette fenêtre  ·  Maj-Entrée : nouvelle fenêtre  ·  / ou ~ : chemin (Tab complète)  ·  Ctrl-O : parcourir…", "Enter: this window  ·  Shift-Enter: new window  ·  / or ~: path (Tab completes)  ·  Ctrl-O: browse…", "Entrar: esta ventana  ·  Mayús-Entrar: nueva ventana  ·  / o ~: ruta (Tab completa)  ·  Ctrl-O: examinar…"),
    ("Aucun résultat", "No results", "Sin resultados"),
    ("Recherche en cours…", "Searching…", "Buscando…"),
    ("Recherche… {} résultat(s)", "Searching… {} result(s)", "Buscando… {} resultado(s)"),
    ("Remplacer les {} occurrences", "Replace {} occurrences", "Reemplazar {} apariciones"),
    ("Aperçu indisponible", "Preview unavailable", "Vista previa no disponible"),
    ("ouvrir", "open", "abrir"),
    ("ligne {}", "line {}", "línea {}"),
    ("{} résultat(s) dans {} fichier(s)", "{} result(s) in {} file(s)", "{} resultado(s) en {} archivo(s)"),
    ("{} ligne(s) ajoutée(s)", "{} line(s) added", "{} línea(s) añadida(s)"),
    ("{} ligne(s) supprimée(s)", "{} line(s) deleted", "{} línea(s) eliminada(s)"),
    ("{} ligne(s) modifiée(s)", "{} line(s) changed", "{} línea(s) modificada(s)"),
    ("Annuler la modification", "Rollback change", "Revertir el cambio"),
    ("Ces lignes n'existent pas dans HEAD.", "These lines don't exist in HEAD.", "Estas líneas no existen en HEAD."),
    ("… et {} ligne(s) de plus", "… and {} more line(s)", "… y {} línea(s) más"),
    ("Ajout", "Added", "Añadido"),
    ("Suppression", "Deleted", "Eliminado"),
    ("Modification", "Changed", "Modificado"),
    ("après la ligne {}", "after line {}", "tras la línea {}"),
    ("lignes {}–{}", "lines {}–{}", "líneas {}–{}"),
    ("Remettre ces lignes comme dans HEAD (Ctrl-Alt-Z)", "Restore these lines as in HEAD (Ctrl-Alt-Z)", "Restaurar estas líneas como en HEAD (Ctrl-Alt-Z)"),
    ("Bloc précédent (↑)", "Previous change (↑)", "Cambio anterior (↑)"),
    ("Bloc suivant (↓)", "Next change (↓)", "Cambio siguiente (↓)"),
    ("↑ ↓ : autres blocs   ·   Ctrl-Alt-Z : annuler la modification   ·   Échap : fermer", "↑ ↓: other changes   ·   Ctrl-Alt-Z: rollback   ·   Esc: close", "↑ ↓: otros cambios   ·   Ctrl-Alt-Z: revertir   ·   Esc: cerrar"),
    ("Ctrl-Alt-Z : annuler la modification   ·   Échap : fermer", "Ctrl-Alt-Z: rollback   ·   Esc: close", "Ctrl-Alt-Z: revertir   ·   Esc: cerrar"),
    ("Modifiés", "Changes", "Cambios"),
    ("Non suivis", "Unversioned files", "Sin seguimiento"),
    ("{} lignes identiques", "{} unchanged lines", "{} líneas sin cambios"),
    ("Déplier", "Expand", "Expandir"),
    ("Replier les zones identiques", "Collapse unchanged fragments", "Contraer zonas sin cambios"),
    ("Aucune version enregistrée de ce fichier : chaque enregistrement en garde une", "No saved version of this file yet: every save keeps one", "Aún no hay versiones de este archivo: cada guardado conserva una"),
    ("Version restaurée dans l'éditeur (Ctrl-Z pour annuler)", "Version restored in the editor (Ctrl-Z to undo)", "Versión restaurada en el editor (Ctrl-Z para deshacer)"),
    ("à l'instant", "just now", "ahora mismo"),
    ("il y a {} min", "{} min ago", "hace {} min"),
    ("il y a {} h", "{} h ago", "hace {} h"),
    ("il y a {} j", "{} d ago", "hace {} d"),
    ("{} — historique", "{} — history", "{} — historial"),
    ("Maintenant", "Now", "Ahora"),
    ("identique à la version actuelle", "same as the current version", "igual a la versión actual"),
    ("par rapport à l'actuel : ", "compared to now: ", "respecto a la actual: "),
    ("Restaurer cette version", "Restore this version", "Restaurar esta versión"),
    ("Comparer avec l'actuel", "Compare with current", "Comparar con la actual"),
    ("Pas encore de version enregistrée : chaque enregistrement en ajoute une", "No saved version yet: every save adds one", "Aún no hay versiones: cada guardado añade una"),
    ("{} versions  ·  molette sur la frise ou ← → : remonter le temps  ·  Entrée : restaurer", "{} versions  ·  wheel on the timeline or ← →: travel back in time  ·  Enter: restore", "{} versiones  ·  rueda sobre la línea de tiempo o ← →: retroceder en el tiempo  ·  Intro: restaurar"),
    ("Comparer avec HEAD", "Compare with HEAD", "Comparar con HEAD"),
    ("Ouvrir", "Open", "Abrir"),
    ("Annuler les modifications (revenir à HEAD)", "Rollback changes (back to HEAD)", "Revertir cambios (volver a HEAD)"),
    ("Branche git : {} — branches et opérations (Alt-`)", "Git branch: {} — branches and operations (Alt-`)", "Rama git: {} — ramas y operaciones (Alt-`)"),
    ("Patientez : {}", "Please wait: {}", "Espere: {}"),
    ("git : {}", "git: {}", "git: {}"),
    ("{} a changé sur le disque, mais vos modifications ici ne sont pas enregistrées : elles sont gardées", "{} changed on disk, but you have unsaved changes here: they are kept", "{} cambió en el disco, pero tiene cambios sin guardar aquí: se conservan"),
    ("Rechargé depuis le disque : {}", "Reloaded from disk: {}", "Recargado desde el disco: {}"),
    ("{} fichiers rechargés depuis le disque", "{} files reloaded from disk", "{} archivos recargados desde el disco"),
    ("Mettre à jour (pull) : {} commit(s) à récupérer — Ctrl-T", "Update (pull): {} incoming commit(s) — Ctrl-T", "Actualizar (pull): {} commit(s) entrantes — Ctrl-T"),
    ("Mettre à jour (pull) — Ctrl-T", "Update (pull) — Ctrl-T", "Actualizar (pull) — Ctrl-T"),
    ("Pousser (push) : {} commit(s) à envoyer — Ctrl-Maj-K", "Push: {} outgoing commit(s) — Ctrl-Shift-K", "Push: {} commit(s) salientes — Ctrl-Mayús-K"),
    ("Pousser (push) — Ctrl-Maj-K", "Push — Ctrl-Shift-K", "Push — Ctrl-Mayús-K"),
    ("Branches, mises de côté… (Alt-`)", "Branches, stashes… (Alt-`)", "Ramas, stashes… (Alt-`)"),
    ("Message du commit (Ctrl-Entrée : valider)", "Commit message (Ctrl-Enter: commit)", "Mensaje del commit (Ctrl-Intro: confirmar)"),
    ("Modifier le dernier commit", "Amend last commit", "Modificar el último commit"),
    ("Valider", "Commit", "Confirmar"),
    ("Valider {} fichier(s)", "Commit {} file(s)", "Confirmar {} archivo(s)"),
    ("Valider et pousser", "Commit and push", "Confirmar y hacer push"),
    ("Valider, puis envoyer la branche (push)", "Commit, then push the branch", "Confirmar y luego enviar la rama (push)"),
    ("Écrivez d'abord un message de commit", "Write a commit message first", "Escriba primero un mensaje de commit"),
    ("Cochez au moins un fichier à valider", "Check at least one file to commit", "Marque al menos un archivo"),
    ("Nouvelle branche « {} »", "New branch “{}”", "Nueva rama «{}»"),
    ("créée ici et activée", "created here and checked out", "creada aquí y activada"),
    ("Actions", "Actions", "Acciones"),
    ("Mettre à jour le projet (pull)", "Update project (pull)", "Actualizar el proyecto (pull)"),
    ("à récupérer", "incoming", "entrantes"),
    ("Pousser (push)", "Push", "Push"),
    ("à envoyer", "outgoing", "salientes"),
    ("Récupérer les dépôts distants (fetch)", "Fetch remotes", "Obtener los remotos (fetch)"),
    ("Mettre de côté les modifications (stash)", "Stash changes", "Guardar cambios (stash)"),
    ("Branches locales", "Local branches", "Ramas locales"),
    ("Branches distantes", "Remote branches", "Ramas remotas"),
    ("Mises de côté", "Stashes", "Stashes"),
    ("Git", "Git", "Git"),
    ("Git — branche {}", "Git — branch {}", "Git — rama {}"),
    ("Branche, action ou nom d'une nouvelle branche…", "Branch, action or a new branch name…", "Rama, acción o nombre de una nueva rama…"),
    ("Lecture des branches…", "Reading branches…", "Leyendo las ramas…"),
    ("Entrée : passer sur la branche ou lancer  ·  sur une mise de côté, Maj-Entrée : l'appliquer sans la retirer", "Enter: check out the branch or run  ·  on a stash, Shift-Enter: apply without dropping it", "Intro: cambiar a la rama o ejecutar  ·  en un stash, Mayús-Intro: aplicarlo sin quitarlo"),
    ("Poussé vers le dépôt distant", "Pushed to the remote", "Enviado al remoto"),
    ("Validation et envoi…", "Committing and pushing…", "Confirmando y enviando…"),
    ("Validation…", "Committing…", "Confirmando…"),
    ("Validé : {}", "Committed: {}", "Confirmado: {}"),
    ("Envoi (push)…", "Pushing…", "Enviando (push)…"),
    ("Mise à jour (pull)…", "Updating (pull)…", "Actualizando (pull)…"),
    ("Déjà à jour", "Already up to date", "Ya está actualizado"),
    ("Projet mis à jour", "Project updated", "Proyecto actualizado"),
    ("Récupération (fetch)…", "Fetching…", "Obteniendo (fetch)…"),
    ("Dépôts distants récupérés", "Remotes fetched", "Remotos obtenidos"),
    ("Passage sur {}…", "Checking out {}…", "Cambiando a {}…"),
    ("Branche courante : {}", "Current branch: {}", "Rama actual: {}"),
    ("Mise de côté…", "Stashing…", "Guardando (stash)…"),
    ("Aucune modification à mettre de côté", "No changes to stash", "No hay cambios que guardar"),
    ("Modifications mises de côté", "Changes stashed", "Cambios guardados"),
    ("Réapplication…", "Applying stash…", "Aplicando…"),
    ("Modifications réappliquées", "Stash applied", "Cambios aplicados"),
    ("Annulation des modifications…", "Rolling back…", "Revirtiendo…"),
    ("{} fichier(s) remis comme dans HEAD", "{} file(s) restored as in HEAD", "{} archivo(s) restaurados como en HEAD"),
    ("Valider (commit)…", "Commit…", "Confirmar (commit)…"),
    ("Branches et opérations git…", "Branches and git operations…", "Ramas y operaciones git…"),
    ("Bloc copié dans l'onglet du fichier de gauche (non enregistré, Ctrl-Z possible)", "Block copied into the left file's tab (unsaved, Ctrl-Z to undo)", "Bloque copiado en la pestaña del archivo izquierdo (sin guardar, Ctrl-Z posible)"),
    ("Bloc copié dans {}", "Block copied into {}", "Bloque copiado en {}"),
    ("Ouvrez d'abord le fichier à comparer", "Open the file to compare first", "Abra primero el archivo a comparar"),
    ("Comparer le fichier actif avec…", "Compare the active file with…", "Comparar el archivo activo con…"),
    ("absent", "absent", "ausente"),
    ("Copier ce bloc à gauche (←)", "Copy this block to the left (←)", "Copiar este bloque a la izquierda (←)"),
    ("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant", "Change {} of {}  ·  ↑ ↓: previous / next change", "Cambio {} de {}  ·  ↑ ↓: cambio anterior / siguiente"),
    ("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant  ·  → / ← : copier le bloc à droite / à gauche", "Change {} of {}  ·  ↑ ↓: previous / next change  ·  → / ←: copy the change right / left", "Cambio {} de {}  ·  ↑ ↓: anterior / siguiente  ·  → / ←: copiar a la derecha / izquierda"),
    ("Historique : {}", "History: {}", "Historial: {}"),
    ("Journal git", "Git log", "Registro git"),
    ("Filtrer : message, auteur, hash, branche…", "Filter: message, author, hash, branch…", "Filtrar: mensaje, autor, hash, rama…"),
    ("Lecture du journal…", "Reading the log…", "Leyendo el registro…"),
    ("{} commit(s)", "{} commit(s)", "{} commit(s)"),
    ("Copier le hash", "Copy hash", "Copiar hash"),
    ("Lecture…", "Loading…", "Cargando…"),
    ("{} fichier(s) changé(s)  ·  clic : comparer avec le parent", "{} changed file(s)  ·  click: compare with parent", "{} archivo(s) cambiados  ·  clic: comparar con el padre"),
    ("Comparer avec un fichier…", "Compare with a file…", "Comparar con un archivo…"),
    ("Historique git du fichier", "Git history of the file", "Historial git del archivo"),
    ("Conflits (clic : résoudre)", "Conflicts (click: resolve)", "Conflictos (clic: resolver)"),
    ("Pas de marqueur de conflit dans ce fichier : ouvrez-le pour choisir la version à garder", "No conflict markers in this file: open it to choose the version to keep", "Sin marcadores de conflicto en este archivo: ábralo para elegir la versión"),
    ("Marquage comme résolu…", "Marking as resolved…", "Marcando como resuelto…"),
    ("Conflit résolu : {}", "Conflict resolved: {}", "Conflicto resuelto: {}"),
    ("{} — conflits", "{} — conflicts", "{} — conflictos"),
    ("Tous les conflits sont réglés", "All conflicts resolved", "Todos los conflictos resueltos"),
    ("{} conflit(s) à régler sur {}", "{} of {} conflict(s) left", "{} de {} conflicto(s) por resolver"),
    ("Enregistrer et marquer résolu", "Save and mark resolved", "Guardar y marcar como resuelto"),
    ("Tout prendre à droite", "Accept all theirs", "Aceptar todo lo suyo"),
    ("Tout prendre à gauche", "Accept all yours", "Aceptar todo lo nuestro"),
    ("Ouvrir dans l'éditeur", "Open in editor", "Abrir en el editor"),
    ("Notre version ({})", "Yours ({})", "Nuestra versión ({})"),
    ("Résultat", "Result", "Resultado"),
    ("Leur version ({})", "Theirs ({})", "Su versión ({})"),
    ("↑ ↓ : conflit précédent / suivant  ·  ← : garder la nôtre  ·  → : garder la leur  ·  le texte commun est replié", "↑ ↓: previous / next conflict  ·  ←: keep yours  ·  →: keep theirs  ·  common text is folded", "↑ ↓: conflicto anterior / siguiente  ·  ←: nuestra  ·  →: la suya  ·  el texto común está plegado"),
    ("{} lignes communes", "{} common lines", "{} líneas comunes"),
    ("Garder la nôtre →", "Keep yours →", "Nuestra →"),
    ("← Garder la leur", "← Keep theirs", "← La suya"),
    ("Conflit {}", "Conflict {}", "Conflicto {}"),
    ("nôtre", "yours", "nuestra"),
    ("leur", "theirs", "la suya"),
    ("les deux (nôtre puis leur)", "both (yours, then theirs)", "ambas (nuestra y luego la suya)"),
    ("les deux (leur puis nôtre)", "both (theirs, then yours)", "ambas (la suya y luego nuestra)"),
    ("Réglé : {}", "Resolved: {}", "Resuelto: {}"),
    ("À régler", "Unresolved", "Por resolver"),
    ("Les deux : nôtre puis leur", "Both: yours, then theirs", "Ambas: nuestra y luego la suya"),
    ("Les deux : leur puis nôtre", "Both: theirs, then yours", "Ambas: la suya y luego nuestra"),
    ("exclu", "excluded", "excluido"),
    ("Ne plus exclure", "Stop excluding", "Dejar de excluir"),
    ("Exclure de la recherche et du Ctrl-clic", "Exclude from search and Ctrl-click", "Excluir de la búsqueda y del Ctrl-clic"),
    ("Le serveur de langage {} s'est arrêté", "Language server {} stopped", "El servidor de lenguaje {} se detuvo"),
    ("{} : démarrage…", "{}: starting…", "{}: iniciando…"),
    ("Serveur de langage (LSP)", "Language server (LSP)", "Servidor de lenguaje (LSP)"),
    ("Installation des serveurs de langage…", "Installing language servers…", "Instalando servidores de lenguaje…"),
    ("npm est introuvable : installez Node.js", "npm not found: install Node.js", "npm no encontrado: instale Node.js"),
    ("Serveurs de langage installés dans {}", "Language servers installed in {}", "Servidores de lenguaje instalados en {}"),
    ("Installer les serveurs de langage (LSP)", "Install language servers (LSP)", "Instalar servidores de lenguaje (LSP)"),
    ("Terminal {}", "Terminal {}", "Terminal {}"),
    ("Journaux", "Logs", "Registros"),
    ("docker compose logs -f, dans un terminal", "docker compose logs -f, in a terminal", "docker compose logs -f, en una terminal"),
    ("Supprimer", "Remove", "Eliminar"),
    ("docker compose down : arrête et supprime les conteneurs", "docker compose down: stops and removes the containers", "docker compose down: detiene y elimina los contenedores"),
    ("Suppression des conteneurs…", "Removing containers…", "Eliminando contenedores…"),
    ("Arrêter", "Stop", "Detener"),
    ("Arrêt des services…", "Stopping services…", "Deteniendo servicios…"),
    ("Redémarrer", "Restart", "Reiniciar"),
    ("Redémarrage des services…", "Restarting services…", "Reiniciando servicios…"),
    ("Démarrer", "Start", "Iniciar"),
    ("Démarrage des services…", "Starting services…", "Iniciando servicios…"),
    ("Lancer", "Run", "Ejecutar"),
    ("Construire", "Build", "Construir"),
    ("Construction de {}", "Building {}", "Construyendo {}"),
    ("en marche, en mauvaise santé", "running, unhealthy", "en marcha, con fallos"),
    ("démarrage…", "starting…", "iniciando…"),
    ("en marche", "running", "en marcha"),
    ("redémarre en boucle", "restarting in a loop", "reiniciando en bucle"),
    ("en pause", "paused", "en pausa"),
    ("arrêté", "stopped", "detenido"),
    ("pas de conteneur", "no container", "sin contenedor"),
    ("Arrêt de {}…", "Stopping {}…", "Deteniendo {}…"),
    ("Redémarrage de {}…", "Restarting {}…", "Reiniciando {}…"),
    ("Ouvrir un shell", "Open a shell", "Abrir una shell"),
    ("Démarrage de {}…", "Starting {}…", "Iniciando {}…"),
    ("Journaux de {}", "Logs of {}", "Registros de {}"),
    ("Aller au service", "Go to the service", "Ir al servicio"),
    ("Nouveau terminal", "New terminal", "Nueva terminal"),
    ("Claude Code dans le projet", "Claude Code in the project", "Claude Code en el proyecto"),
    ("Masquer (Alt-F12)", "Hide (Alt-F12)", "Ocultar (Alt-F12)"),
    ("Terminal", "Terminal", "Terminal"),
    ("Claude Code dans le terminal", "Claude Code in the terminal", "Claude Code en la terminal"),
    ("Ouvrir un terminal externe", "Open an external terminal", "Abrir una terminal externa"),
    ("docker est introuvable", "docker not found", "docker no encontrado"),
    ("docker compose {} : terminé", "docker compose {}: done", "docker compose {}: terminado"),
    ("Ajouter une clé ({})", "Add a key ({})", "Añadir una clave ({})"),
    ("défaut : {}", "default: {}", "por defecto: {}"),
    ("Pas de description", "No description", "Sin descripción"),
    ("Réglages", "Settings", "Ajustes"),
    ("Placez le curseur sur une clé pour son aide et ses valeurs · {} clés connues · appliqué dès que le JSON est valide", "Put the cursor on a key for its help and values · {} known keys · applied as soon as the JSON is valid", "Coloque el cursor en una clave para ver su ayuda y valores · {} claves conocidas · se aplica en cuanto el JSON es válido"),
    ("booléen", "boolean", "booleano"),
    ("nombre", "number", "número"),
    ("entier", "integer", "entero"),
    ("texte", "text", "texto"),
    ("liste", "list", "lista"),
    ("objet", "object", "objeto"),
    ("texte ou null", "text or null", "texto o null"),
    ("JSON invalide : {}", "Invalid JSON: {}", "JSON no válido: {}"),
    ("Le fichier doit être un objet { … }", "The file must be an object { … }", "El archivo debe ser un objeto { … }"),
    ("Clé inconnue « {} » : vouliez-vous dire « {} » ?", "Unknown key “{}”: did you mean “{}”?", "Clave desconocida «{}»: ¿quiso decir «{}»?"),
    ("Clé inconnue « {} » : elle est ignorée", "Unknown key “{}”: it is ignored", "Clave desconocida «{}»: se ignora"),
    ("« {} » attend un {} ; la valeur par défaut s'applique", "“{}” expects a {}; the default value applies", "«{}» espera un {}; se aplica el valor por defecto"),
    ("« {} » n'est pas une valeur connue de « {} » ({})", "“{}” is not a known value of “{}” ({})", "«{}» no es un valor conocido de «{}» ({})"),
    ("Erreur", "Error", "Error"),
    ("Avertissement", "Warning", "Advertencia"),
    ("Information", "Information", "Información"),
    ("Table inconnue « {} » dans {}", "Unknown table “{}” in {}", "Tabla desconocida «{}» en {}"),
    ("Colonne inconnue « {} » dans « {} »", "Unknown column “{}” in “{}”", "Columna desconocida «{}» en «{}»"),
    ("connexion introuvable dans biodb", "connection not found in biodb", "conexión no encontrada en biodb"),
    ("Base SQL du projet (validation des requêtes)…", "Project SQL database (query validation)…", "Base SQL del proyecto (validación de consultas)…"),
    ("Aucune : seulement les erreurs visibles sans serveur", "None: only errors visible without a server", "Ninguna: solo los errores visibles sin servidor"),
    ("Aucune connexion MySQL dans biodb (~/.config/biodb/biodb.json)", "No MySQL connection in biodb (~/.config/biodb/biodb.json)", "Ninguna conexión MySQL en biodb (~/.config/biodb/biodb.json)"),
    ("Base qui valide les requêtes SQL du projet", "Database that validates the project's SQL queries", "Base que valida las consultas SQL del proyecto"),
    ("Tables et colonnes inconnues signalées dans le code ; connexions de biodb", "Unknown tables and columns flagged in the code; biodb connections", "Tablas y columnas desconocidas señaladas en el código; conexiones de biodb"),
    ("Requêtes SQL validées par {} (chargement du schéma…)", "SQL queries validated by {} (loading the schema…)", "Consultas SQL validadas por {} (cargando el esquema…)"),
    ("Requêtes SQL : vérification sans base", "SQL queries: checked without a database", "Consultas SQL: verificación sin base"),
    ("SQL : {} (schéma…)", "SQL: {} (schema…)", "SQL: {} (esquema…)"),
    ("SQL : {} ({} tables)", "SQL: {} ({} tables)", "SQL: {} ({} tablas)"),
    ("SQL : {} injoignable", "SQL: {} unreachable", "SQL: {} inaccesible"),
    ("Message de commit : {}", "Commit message: {}", "Mensaje de commit: {}"),
    ("Rédiger le message", "Write the message", "Redactar el mensaje"),
    ("Le modèle local résume les fichiers cochés, dans le style des derniers commits", "The local model summarises the checked files, in the style of the latest commits", "El modelo local resume los archivos marcados, al estilo de los últimos commits"),
    ("lecture des modifications…", "reading the changes…", "leyendo los cambios…"),
    ("chargement du modèle…", "loading the model…", "cargando el modelo…"),
    ("rédaction…", "writing…", "redactando…"),
    ("aucune modification dans les fichiers cochés", "no changes in the checked files", "ningún cambio en los archivos marcados"),
    ("annulé", "cancelled", "cancelado"),
    ("le modèle ne démarre pas (llama-server)", "the model does not start (llama-server)", "el modelo no arranca (llama-server)"),
    ("le modèle n'a pas répondu", "the model did not answer", "el modelo no respondió"),
    ("le modèle n'a rien proposé", "the model proposed nothing", "el modelo no propuso nada"),
    ("Bases de données (biodb)", "Databases (biodb)", "Bases de datos (biodb)"),
    ("Retour au code (Alt-8)", "Back to the code (Alt-8)", "Volver al código (Alt-8)"),
    ("Bases de données (Alt-8)", "Databases (Alt-8)", "Bases de datos (Alt-8)"),
    ("le modèle a recopié un ancien message ; écrivez-le vous-même", "the model copied an old message; please write it yourself", "el modelo copió un mensaje antiguo; escríbalo usted mismo"),
    ("Glisser pour agrandir la zone du message", "Drag to resize the message area", "Arrastrar para cambiar el tamaño del mensaje"),
    ("{} ouvert dans {}", "{} opened in {}", "{} abierto en {}"),
    ("Ouvrir dans csvfab", "Open in csvfab", "Abrir en csvfab"),
    ("Ouvrir comme texte", "Open as text", "Abrir como texto"),
    ("Ignorer « {} » pour cette instruction", "Suppress “{}” for this statement", "Ignorar «{}» en esta instrucción"),
    ("Ignorer « {} » pour la fonction", "Suppress “{}” for the function", "Ignorar «{}» en la función"),
    ("Ignorer « {} » pour le fichier", "Suppress “{}” for the file", "Ignorar «{}» en el archivo"),
    ("Désactiver « {} » partout", "Disable “{}” everywhere", "Desactivar «{}» en todas partes"),
    ("« {} » désactivé partout (réglage disabled_inspections)", "“{}” disabled everywhere (disabled_inspections setting)", "«{}» desactivado en todas partes (ajuste disabled_inspections)"),
    ("Mago : {} fichiers PHP analysés en {} ms, suivis en direct", "Mago: {} PHP files analysed in {} ms, tracked live", "Mago: {} archivos PHP analizados en {} ms, seguidos en directo"),
    ("Variable `{}` non définie", "Undefined variable `{}`", "Variable `{}` no definida"),
    ("Variable `{}` peut-être non définie ici", "Variable `{}` might not be defined here", "La variable `{}` puede no estar definida aquí"),
    ("`{}` existe toujours et n'est jamais null : isset() est inutile", "`{}` always exists and is never null: isset() is useless", "`{}` siempre existe y nunca es null: isset() es inútil"),
    ("`{}` existe toujours et n'est jamais vide : empty() est inutile", "`{}` always exists and is never empty: empty() is useless", "`{}` siempre existe y nunca está vacía: empty() es inútil"),
    ("Méthode statique `{2}()` inconnue dans `{1}`", "Unknown static method `{2}()` in `{1}`", "Método estático `{2}()` desconocido en `{1}`"),
    ("Méthode `{2}()` inconnue dans `{1}`", "Unknown method `{2}()` in `{1}`", "Método `{2}()` desconocido en `{1}`"),
    ("Propriété `{2}` inconnue dans `{1}`", "Unknown property `{2}` in `{1}`", "Propiedad `{2}` desconocida en `{1}`"),
    ("Constante `{2}` inconnue dans `{1}`", "Unknown constant `{2}` in `{1}`", "Constante `{2}` desconocida en `{1}`"),
    ("Classe `{2}` introuvable (appel de `{1}()`)", "Class `{2}` not found (calling `{1}()`)", "Clase `{2}` no encontrada (llamada a `{1}()`)"),
    ("Classe `{}` introuvable", "Class `{}` not found", "Clase `{}` no encontrada"),
    ("Fonction `{}()` introuvable", "Function `{}()` not found", "Función `{}()` no encontrada"),
    ("Constante `{}` introuvable", "Constant `{}` not found", "Constante `{}` no encontrada"),
    ("`{3}()` : l'argument {1} (`{2}`) attend `{4}`, reçoit `{5}`", "`{3}()`: argument {1} (`{2}`) expects `{4}`, gets `{5}`", "`{3}()`: el argumento {1} (`{2}`) espera `{4}`, recibe `{5}`"),
    ("`new {3}` : l'argument {1} (`{2}`) attend `{4}`, reçoit `{5}`", "`new {3}`: argument {1} (`{2}`) expects `{4}`, gets `{5}`", "`new {3}`: el argumento {1} (`{2}`) espera `{4}`, recibe `{5}`"),
    ("`{1}()` appelée avec {2} argument(s), {3} attendu(s)", "`{1}()` called with {2} argument(s), {3} expected", "`{1}()` llamada con {2} argumento(s), se esperan {3}"),
    ("`new {1}` avec {2} argument(s), {3} attendu(s)", "`new {1}` with {2} argument(s), {3} expected", "`new {1}` con {2} argumento(s), se esperan {3}"),
    ("`{1}()` doit renvoyer `{2}` : il manque un return", "`{1}()` must return `{2}`: a return is missing", "`{1}()` debe devolver `{2}`: falta un return"),
    ("`{1}()` doit renvoyer `{2}`, renvoie `{3}`", "`{1}()` must return `{2}`, returns `{3}`", "`{1}()` debe devolver `{2}`, devuelve `{3}`"),
    ("`{1}()` est void mais renvoie `{2}`", "`{1}()` is void but returns `{2}`", "`{1}()` es void pero devuelve `{2}`"),
    ("`{1}()` : type de retour non déclaré", "`{1}()`: no return type declared", "`{1}()`: tipo de retorno no declarado"),
    ("`{1}()` : le paramètre `{2}` n'a pas de type", "`{1}()`: parameter `{2}` has no type", "`{1}()`: el parámetro `{2}` no tiene tipo"),
    ("`{1}()` : type des éléments du `{2}` renvoyé non précisé", "`{1}()`: element type of the returned `{2}` not specified", "`{1}()`: tipo de los elementos del `{2}` devuelto no precisado"),
    ("`{1}()` : type des éléments de `{2}` non précisé", "`{1}()`: element type of `{2}` not specified", "`{1}()`: tipo de los elementos de `{2}` no precisado"),
    ("La propriété `{2}` n'a pas de type", "Property `{2}` has no type", "La propiedad `{2}` no tiene tipo"),
    ("La propriété `{2}` : type des éléments non précisé", "Property `{2}`: element type not specified", "Propiedad `{2}`: tipo de los elementos no precisado"),
    ("La propriété `{2}` (`{3}`) n'accepte pas `{4}`", "Property `{2}` (`{3}`) does not accept `{4}`", "La propiedad `{2}` (`{3}`) no acepta `{4}`"),
    ("Appel de `{1}()` sur `{2}`, qui n'est pas toujours un objet", "Calling `{1}()` on `{2}`, which is not always an object", "Llamada a `{1}()` sobre `{2}`, que no siempre es un objeto"),
    ("Accès à `{1}` sur `{2}`, qui n'est pas toujours un objet", "Accessing `{1}` on `{2}`, which is not always an object", "Acceso a `{1}` sobre `{2}`, que no siempre es un objeto"),
    ("Accès à la clé `{1}` sur `{2}`, qui n'est pas un tableau", "Accessing key `{1}` on `{2}`, which is not an array", "Acceso a la clave `{1}` sobre `{2}`, que no es un array"),
    ("Clé `{1}` absente de `{2}`", "Key `{1}` does not exist in `{2}`", "La clave `{1}` no existe en `{2}`"),
    ("Clé `{1}` peut-être absente de `{2}`", "Key `{1}` might not exist in `{2}`", "La clave `{1}` puede no existir en `{2}`"),
    ("Code jamais atteint : ce qui précède se termine toujours", "Unreachable code: what comes before always terminates", "Código inalcanzable: lo anterior siempre termina"),
    ("Condition du if : toujours {}", "if condition: always {}", "Condición del if: siempre {}"),
    ("Condition du elseif : toujours {}", "elseif condition: always {}", "Condición del elseif: siempre {}"),
    ("Condition du ternaire : toujours {}", "Ternary condition: always {}", "Condición del ternario: siempre {}"),
    ("Côté {1} de `{2}` : toujours {3}", "{1} side of `{2}`: always {3}", "Lado {1} de `{2}`: siempre {3}"),
    ("Négation : toujours {}", "Negation: always {}", "Negación: siempre {}"),
    ("`{1}` entre `{2}` et `{3}` : toujours {4}", "`{1}` between `{2}` and `{3}`: always {4}", "`{1}` entre `{2}` y `{3}`: siempre {4}"),
    ("Opération `{1}` impossible entre `{2}` et `{3}`", "Operation `{1}` impossible between `{2}` and `{3}`", "Operación `{1}` imposible entre `{2}` y `{3}`"),
    ("`{1}()` ne renvoie rien (void) : son résultat est utilisé", "`{1}()` returns nothing (void): its result is used", "`{1}()` no devuelve nada (void): se usa su resultado"),
    ("`{1}()` avec `{2}` : toujours {3}", "`{1}()` with `{2}`: always {3}", "`{1}()` con `{2}`: siempre {3}"),
    ("catch inutile : `{}` n'est jamais levée dans le try", "Useless catch: `{}` is never thrown in the try", "catch inútil: `{}` nunca se lanza en el try"),
    ("vrai", "true", "verdadero"),
    ("faux", "false", "falso"),
    ("gauche", "Left", "izquierdo"),
    ("droit", "Right", "derecho"),
    ("`{}` : {} argument(s) donné(s), {} obligatoire(s)", "`{}`: {} argument(s) given, {} required", "`{}`: {} argumento(s) dado(s), {} obligatorio(s)"),
    ("`{}` : {} argument(s) donné(s), {} au plus", "`{}`: {} argument(s) given, at most {}", "`{}`: {} argumento(s) dado(s), {} como máximo"),
    ("`{}` n'a pas de paramètre `{}`", "`{}` has no parameter `{}`", "`{}` no tiene parámetro `{}`"),
    ("Fonction `{}` inconnue", "Unknown function `{}`", "Función `{}` desconocida"),
    ("Méthode `{}()` inconnue dans `{}`", "Unknown method `{}()` in `{}`", "Método `{}()` desconocido en `{}`"),
    ("Constante `{}` inconnue dans `{}`", "Unknown constant `{}` in `{}`", "Constante `{}` desconocida en `{}`"),
    ("`{}` n'est pas statique : l'appeler avec :: plante en PHP 8", "`{}` is not static: calling it with :: fails in PHP 8", "`{}` no es estático: llamarlo con :: falla en PHP 8"),
    ("`{}` est privée : inaccessible d'ici", "`{}` is private: not accessible here", "`{}` es privado: inaccesible desde aquí"),
    ("`{}` est protégée : inaccessible d'ici", "`{}` is protected: not accessible here", "`{}` está protegido: inaccesible desde aquí"),
    ("`{}` est abstraite (ou une interface) : new impossible", "`{}` is abstract (or an interface): cannot be instantiated", "`{}` es abstracta (o una interfaz): new imposible"),
    ("`{}` doit écrire les méthodes abstraites héritées : {}", "`{}` must implement the inherited abstract methods: {}", "`{}` debe implementar los métodos abstractos heredados: {}"),
    ("`{}` est dépréciée", "`{}` is deprecated", "`{}` está obsoleto"),
    ("Affectation dans la condition : `{}` (vouliez-vous == ?)", "Assignment in condition: `{}` (did you mean ==?)", "Asignación en la condición: `{}` (¿quería decir ==?)"),
    ("Clé {} en double : la valeur précédente est perdue", "Duplicate key {}: the previous value is lost", "Clave {} duplicada: el valor anterior se pierde"),
    ("case {} en double : jamais atteint", "Duplicate case {}: never reached", "case {} duplicado: nunca se alcanza"),
    ("Expression comparée à elle-même : `{}`", "Expression compared with itself: `{}`", "Expresión comparada consigo misma: `{}`"),
    ("Paramètre `{}` optionnel avant un obligatoire : sa valeur par défaut ne sert jamais", "Optional parameter `{}` before a required one: its default is never used", "Parámetro `{}` opcional antes de uno obligatorio: su valor por defecto nunca se usa"),
    ("aucun paramètre", "no parameters", "sin parámetros"),
    ("Pas d'appel de fonction sous le curseur", "No function call at the cursor", "No hay llamada de función bajo el cursor"),
    ("Pas de documentation ici", "No documentation here", "No hay documentación aquí"),
    ("Pas de documentation trouvée", "No documentation found", "No se encontró documentación"),
    ("Replier le bloc", "Fold block", "Plegar bloque"),
    ("Déplier le bloc", "Unfold block", "Desplegar bloque"),
    ("Replier toutes les méthodes", "Fold all methods", "Plegar todos los métodos"),
    ("Style : cadres", "Style: frames", "Estilo: marcos"),
    ("Style : rubans", "Style: ribbons", "Estilo: cintas"),
    ("Rubans colorés ou blocs encadrés reliés par un trait (Araxis Merge)", "Coloured ribbons, or framed blocks linked by a line (Araxis Merge)", "Cintas de color o bloques enmarcados unidos por una línea (Araxis Merge)"),
    ("Tout déplier", "Unfold all", "Desplegar todo"),
    ("Analyser le fichier (PHPStan, ruff, basedpyright)", "Analyze file (PHPStan, ruff, basedpyright)", "Analizar archivo (PHPStan, ruff, basedpyright)"),
    ("Comparer avec la version git (HEAD)", "Compare with git version (HEAD)", "Comparar con la versión git (HEAD)"),
    ("Fichiers modifiés (git)", "Changed files (git)", "Archivos modificados (git)"),
    ("Structure du fichier", "File structure", "Estructura del archivo"),
    ("Réindexer le projet", "Reindex project", "Reindexar proyecto"),
    ("Réglages (settings.json)", "Settings (settings.json)", "Ajustes (settings.json)"),
    ("Constantes déclarées pour PHPStan", "Constants declared for PHPStan", "Constantes declaradas para PHPStan"),
    ("À propos de tenet", "About tenet", "Acerca de tenet"),
    // Barre du haut, explorateur
    ("{}\nChanger de projet (Ctrl-Maj-O)", "{}\nSwitch project (Ctrl-Shift-O)", "{}\nCambiar de proyecto (Ctrl-Mayús-O)"),
    ("Branche git : {}", "Git branch: {}", "Rama git: {}"),
    ("Commandes, onglets, projets…", "Commands, tabs, projects…", "Comandos, pestañas, proyectos…"),
    ("Projet (Alt-1)", "Project (Alt-1)", "Proyecto (Alt-1)"),
    ("Fichiers modifiés, git (Alt-0)", "Changed files, git (Alt-0)", "Archivos modificados, git (Alt-0)"),
    ("Structure du fichier (Alt-7)", "File structure (Alt-7)", "Estructura del archivo (Alt-7)"),
    ("Problèmes du projet", "Project problems", "Problemas del proyecto"),
    ("Projet", "Project", "Proyecto"),
    ("Projet…", "Project…", "Proyecto…"),
    ("Relire les dossiers", "Reload folders", "Releer carpetas"),
    ("Tout replier", "Collapse all", "Plegar todo"),
    ("Modifications", "Changes", "Cambios"),
    ("Relire l'état git", "Reload git status", "Releer estado git"),
    ("   Lecture de l'état git…", "   Reading git status…", "   Leyendo estado git…"),
    ("   Aucune modification", "   No changes", "   Sin cambios"),
    ("Structure", "Structure", "Estructura"),
    ("   Aucun fichier", "   No file", "   Ningún archivo"),
    ("   Aucun problème dans les fichiers analysés", "   No problems in analyzed files", "   Ningún problema en los archivos analizados"),
    ("Pas un dépôt git", "Not a git repository", "No es un repositorio git"),
    ("git a échoué", "git failed", "git falló"),
    ("git introuvable : {}", "git not found: {}", "git no encontrado: {}"),
    ("non suivi", "untracked", "sin seguimiento"),
    ("en conflit", "conflicted", "en conflicto"),
    ("ajouté", "added", "añadido"),
    ("supprimé", "deleted", "eliminado"),
    ("renommé", "renamed", "renombrado"),
    ("modifié", "modified", "modificado"),
    // Onglets, messages
    ("sans titre", "untitled", "sin título"),
    ("Remplacer : {}", "Replace: {}", "Reemplazar: {}"),
    ("Recherche : {}", "Search: {}", "Búsqueda: {}"),
    ("Enregistré : {}", "Saved: {}", "Guardado: {}"),
    ("Échec de l'enregistrement de {} : {}", "Could not save {}: {}", "No se pudo guardar {}: {}"),
    ("Réglages appliqués", "Settings applied", "Ajustes aplicados"),
    ("Réglages : {}", "Settings: {}", "Ajustes: {}"),
    ("Réglages illisibles ({}), valeurs par défaut : {}", "Unreadable settings ({}), using defaults: {}", "Ajustes ilegibles ({}), valores por defecto: {}"),
    ("Projet : {}", "Project: {}", "Proyecto: {}"),
    ("Copié : {}", "Copied: {}", "Copiado: {}"),
    ("Aucun fichier à comparer", "No file to compare", "Ningún archivo para comparar"),
    (
        "Pas encore de constantes déclarées (projet sans PHP, ou index en cours)",
        "No declared constants yet (no PHP in project, or indexing)",
        "Aún no hay constantes declaradas (proyecto sin PHP, o indexando)",
    ),
    ("Index du projet en cours de construction…", "Building project index…", "Construyendo el índice del proyecto…"),
    ("Aucune déclaration trouvée pour « {} »", "No declaration found for “{}”", "Ninguna declaración encontrada para «{}»"),
    ("Déclarations de « {} »", "Declarations of “{}”", "Declaraciones de «{}»"),
    ("{} occurrence(s) remplacée(s) — Ctrl-Z pour annuler", "{} occurrence(s) replaced — Ctrl-Z to undo", "{} coincidencia(s) reemplazada(s) — Ctrl-Z para deshacer"),
    (
        "{} occurrence(s) remplacée(s) dans {} fichier(s). Les fichiers ouverts sont modifiés sans être enregistrés (Ctrl-Z possible).",
        "{} occurrence(s) replaced in {} file(s). Open files are changed but not saved (Ctrl-Z works).",
        "{} coincidencia(s) reemplazada(s) en {} archivo(s). Los archivos abiertos se modifican sin guardarse (Ctrl-Z posible).",
    ),
    (" Échec : {}", " Failed: {}", " Error: {}"),
    ("absent de HEAD", "not in HEAD", "ausente de HEAD"),
    ("copie de travail", "working copy", "copia de trabajo"),
    (
        "Bloc repris dans l'onglet du fichier (non enregistré, Ctrl-Z possible)",
        "Block taken into the file's tab (not saved, Ctrl-Z works)",
        "Bloque recuperado en la pestaña del archivo (sin guardar, Ctrl-Z posible)",
    ),
    ("Bloc repris dans {}", "Block taken into {}", "Bloque recuperado en {}"),
    ("Échec de l'écriture de {} : {}", "Could not write {}: {}", "No se pudo escribir {}: {}"),
    // Barre d'état
    ("Problèmes (Alt-6)", "Problems (Alt-6)", "Problemas (Alt-6)"),
    ("indexation…", "indexing…", "indexando…"),
    ("{} symboles", "{} symbols", "{} símbolos"),
    ("{} fichiers indexés en {} ms", "{} files indexed in {} ms", "{} archivos indexados en {} ms"),
    ("{} dans ce fichier — F2 / Maj-F2 pour les parcourir", "{} in this file — F2 / Shift-F2 to step through", "{} en este archivo — F2 / Mayús-F2 para recorrerlos"),
    // Rechercher / remplacer
    ("Rechercher", "Find", "Buscar"),
    ("Respecter la casse", "Match case", "Distinguir mayúsculas"),
    ("Mot entier", "Whole word", "Palabra completa"),
    ("Expression régulière", "Regular expression", "Expresión regular"),
    ("{} résultat(s)", "{} result(s)", "{} resultado(s)"),
    ("{} résultat(s)…", "{} result(s)…", "{} resultado(s)…"),
    ("Précédent (Maj-Entrée, Maj-F3)", "Previous (Shift-Enter, Shift-F3)", "Anterior (Mayús-Intro, Mayús-F3)"),
    ("Suivant (Entrée, F3)", "Next (Enter, F3)", "Siguiente (Intro, F3)"),
    ("Fermer (Échap)", "Close (Esc)", "Cerrar (Esc)"),
    ("Remplacer par ($1, $2…)", "Replace with ($1, $2…)", "Reemplazar por ($1, $2…)"),
    ("Remplacer par", "Replace with", "Reemplazar por"),
    ("Remplacer par…", "Replace with…", "Reemplazar por…"),
    ("Remplacer", "Replace", "Reemplazar"),
    ("Tout remplacer", "Replace all", "Reemplazar todo"),
    ("{} résultat(s) dans {} fichier(s), en {} ms", "{} result(s) in {} file(s), in {} ms", "{} resultado(s) en {} archivo(s), en {} ms"),
    ("Remplacer les {} occurrences dans {} fichier(s)", "Replace the {} occurrences in {} file(s)", "Reemplazar las {} coincidencias en {} archivo(s)"),
    ("Remplacer dans le projet (texte exact, casse respectée)", "Replace in project (exact text, case-sensitive)", "Reemplazar en el proyecto (texto exacto, distingue mayúsculas)"),
    ("Rechercher dans le projet (rg)", "Find in project", "Buscar en el proyecto"),
    ("Texte…", "Text…", "Texto…"),
    ("Entrée : chercher — les résultats s'ouvrent dans un onglet", "Enter: search — results open in a tab", "Intro: buscar — los resultados se abren en una pestaña"),
    ("Ligne[:colonne]", "Line[:column]", "Línea[:columna]"),
    ("Ligne {}", "Line {}", "Línea {}"),
    // Sélecteurs
    ("Rien à afficher", "Nothing to show", "Nada que mostrar"),
    ("Rien ne correspond à « {} »", "Nothing matches “{}”", "Nada coincide con «{}»"),
    ("Symboles du projet", "Project symbols", "Símbolos del proyecto"),
    ("Indexation en cours…", "Indexing…", "Indexando…"),
    ("{} symboles dans {} fichiers", "{} symbols in {} files", "{} símbolos en {} archivos"),
    ("Classe, méthode, fonction, constante…", "Class, method, function, constant…", "Clase, método, función, constante…"),
    ("Méthode, fonction, classe…", "Method, function, class…", "Método, función, clase…"),
    ("Onglet", "Tab", "Pestaña"),
    ("Une commande, un onglet, un projet…", "A command, a tab, a project…", "Un comando, una pestaña, un proyecto…"),
    (
        "Entrée : dans cette fenêtre  ·  Maj-Entrée : nouvelle fenêtre  ·  Ctrl-O : parcourir…",
        "Enter: this window  ·  Shift-Enter: new window  ·  Ctrl-O: browse…",
        "Intro: esta ventana  ·  Mayús-Intro: nueva ventana  ·  Ctrl-O: explorar…",
    ),
    (
        "Ctrl-Maj-N : fichier   ·   Ctrl-N : symbole   ·   Ctrl-Maj-F : chercher dans le projet   ·   Ctrl-Maj-O : projet   ·   Ctrl-P : commandes",
        "Ctrl-Shift-N: file   ·   Ctrl-N: symbol   ·   Ctrl-Shift-F: find in project   ·   Ctrl-Shift-O: project   ·   Ctrl-P: commands",
        "Ctrl-Mayús-N: archivo   ·   Ctrl-N: símbolo   ·   Ctrl-Mayús-F: buscar en el proyecto   ·   Ctrl-Mayús-O: proyecto   ·   Ctrl-P: comandos",
    ),
    // Diff
    ("Reprendre ce bloc à droite (annule la modification)", "Take this block to the right (reverts the change)", "Recuperar este bloque a la derecha (deshace el cambio)"),
    ("Aucune différence", "No differences", "Sin diferencias"),
    ("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant  ·  → : reprendre le bloc à droite", "Change {} of {}  ·  ↑ ↓: previous / next change  ·  →: apply the change to the right", "Cambio {} de {}  ·  ↑ ↓: cambio anterior / siguiente  ·  →: aplicar el cambio a la derecha"),
    ("supprimés", "deleted", "eliminados"),
    ("ajoutés", "added", "añadidos"),
    ("modifiés", "changed", "modificados"),
    // Analyse
    ("{} introuvable (réglage « tools » pour indiquer son chemin)", "{} not found (set its path in the “tools” setting)", "{} no encontrado (indique su ruta en el ajuste «tools»)"),
    ("outil inconnu : {}", "unknown tool: {}", "herramienta desconocida: {}"),
    ("sortie illisible", "unreadable output", "salida ilegible"),
    ("Syntaxe : « {} » manquant", "Syntax: missing “{}”", "Sintaxis: falta «{}»"),
    ("Erreur de syntaxe", "Syntax error", "Error de sintaxis"),
    ("syntaxe", "syntax", "sintaxis"),
];

/// Tests qui changent ou lisent la langue : un à la fois (la langue est globale).
#[cfg(test)]
pub static TEST_LANG: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque texte passé à `t` ou `tr!` dans le code, et chaque libellé de commande, a sa
    /// traduction ; aucune entrée en double.
    #[test]
    fn every_text_is_translated() {
        let mut keys: Vec<String> = Vec::new();
        let re = regex::Regex::new(r#"(?:^|[^\w])(?:t\(|tr!\()"((?:[^"\\]|\\.)*)""#).unwrap();
        for src in [include_str!("app.rs"), include_str!("diffview.rs"), include_str!("editor.rs"), include_str!("lint.rs"), include_str!("settings.rs"), include_str!("widgets.rs"), include_str!("historyview.rs"), include_str!("git.rs"), include_str!("logview.rs"), include_str!("mergeview.rs"), include_str!("lsp.rs"), include_str!("docker.rs"), include_str!("settings_help.rs"), include_str!("terminal.rs"), include_str!("commands.rs"), include_str!("hunkview.rs"), include_str!("searchview.rs"), include_str!("diagview.rs"), include_str!("sqlcheck.rs"), include_str!("commitgen.rs"), include_str!("phpmsg.rs"), include_str!("inspect.rs")] {
            keys.extend(re.captures_iter(src).map(|c| c[1].replace("\\n", "\n")));
        }
        keys.extend(crate::commands::ENTRIES.iter().map(|e| e.fr.to_string()));
        keys.extend(crate::commands::MENUS.iter().map(|m| m.0.to_string()));
        let missing: Vec<&String> = keys.iter().filter(|k| !table().contains_key(k.as_str())).collect();
        assert!(missing.is_empty(), "sans traduction : {missing:#?}");
        assert_eq!(table().len(), TABLE.len(), "entrée en double dans la table");
    }

    #[test]
    fn fills_in_order() {
        let _lock = super::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        CURRENT.store(Lang::En as u8, Ordering::Relaxed);
        assert_eq!(tr!("lignes {}–{}", 2, 5), "lines 2–5");
        assert_eq!(key("Maj"), "Shift");
        assert_eq!(shortcut("Ctrl-Maj-O"), "Ctrl-Shift-O");
        assert_eq!(shortcut("Ctrl-Espace · F4"), "Ctrl-Space · F4");
        assert_eq!(shortcut("Ctrl-moins"), "Ctrl-Minus");
        CURRENT.store(Lang::Fr as u8, Ordering::Relaxed);
        assert_eq!(shortcut("Ctrl-Maj-O"), "Ctrl-Maj-O");
    }
}
