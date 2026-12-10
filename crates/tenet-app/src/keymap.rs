//! Raccourcis clavier personnalisables : ~/.config/tenet/keymap.json (à côté de settings.json).
//!
//! Le fichier ne garde que les changements : un objet « id de commande → raccourci », le
//! raccourci étant un texte (« Ctrl-Maj-D », « ctrl+shift+d »), une liste de textes, ou ""
//! / null pour retirer le raccourci. Les valeurs par défaut restent dans `commands::ENTRIES`.
//! Les clés qui commencent par « $ » (« $help ») sont des notes, ignorées.
//!
//! « Ctrl » désigne la touche de commande d'egui (`Modifiers::COMMAND`) : Ctrl sous Linux et
//! Windows, ⌘ sous macOS, comme partout dans Tenet ; Cmd, Meta et Super en sont des synonymes.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use egui::{Key, Modifiers};
use serde_json::Value;

use crate::commands::{self, Cmd, ENTRIES, Scope};
use crate::editor::{Diagnostic, Severity};
use crate::i18n::{t, tr};

/// Une combinaison de touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Key,
}

impl Chord {
    /// La touche pressée correspond-elle ? Maj compte, sauf (`lenient`) pour une touche de
    /// ponctuation, que certains claviers ne donnent qu'avec Maj (« / » en AZERTY).
    pub fn matches(&self, key: Key, m: Modifiers, lenient: bool) -> bool {
        canon(self.key) == canon(key) && self.ctrl == m.command && self.alt == m.alt && (self.shift == m.shift || lenient && is_symbol(key))
    }

    /// En français, comme dans la table des commandes (« Ctrl-Alt-Maj-N ») ; `i18n::shortcut`
    /// le traduit et donne ⌘⌥⇧ sous macOS.
    pub fn display(&self) -> String {
        let mut s = String::new();
        for (on, name) in [(self.ctrl, "Ctrl-"), (self.alt, "Alt-"), (self.shift, "Maj-")] {
            if on {
                s.push_str(name);
            }
        }
        s.push_str(key_fr(self.key));
        s
    }

    /// À écrire dans keymap.json, dans la langue de l'interface (relu par `parse_chord`).
    pub fn written(&self) -> String {
        let mac = cfg!(target_os = "macos");
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push(if mac { "Cmd" } else { "Ctrl" });
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push(if mac { "Shift" } else { crate::i18n::key("Maj") });
        }
        parts.push(crate::i18n::key(key_fr(self.key)));
        parts.join("-")
    }
}

/// « = » vaut « + » : les deux sont sur la même touche de la plupart des claviers.
fn canon(k: Key) -> Key {
    if k == Key::Equals { Key::Plus } else { k }
}

fn is_symbol(k: Key) -> bool {
    use Key::*;
    matches!(k, Minus | Plus | Equals | Slash | Colon | Comma | Period | Semicolon | Backslash | Pipe | Questionmark | Exclamationmark | OpenBracket | CloseBracket | OpenCurlyBracket | CloseCurlyBracket | Backtick | Quote)
}

fn key_fr(k: Key) -> &'static str {
    match k {
        Key::Enter => "Entrée",
        Key::Escape => "Échap",
        Key::Space => "Espace",
        Key::Delete => "Suppr",
        Key::Insert => "Inser",
        Key::Minus => "moins",
        Key::Plus => "plus",
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::ArrowLeft => "←",
        Key::ArrowRight => "→",
        k => k.symbol_or_name(),
    }
}

/// Un modificateur, en français, anglais ou espagnol (en minuscules).
fn modifier(tok: &str) -> Option<u8> {
    Some(match tok {
        "ctrl" | "control" | "ctl" | "contrôle" | "controle" | "cmd" | "command" | "commande" | "meta" | "méta" | "super" | "win" | "⌘" => 0,
        "alt" | "option" | "opt" | "⌥" => 1,
        "maj" | "shift" | "majuscule" | "mayús" | "mayus" | "⇧" => 2,
        _ => return None,
    })
}

/// Le nom d'une touche, en français, anglais ou espagnol ; sinon celui d'egui (« F4 », « A »,
/// « / », « Backtick »…).
fn key_name(tok: &str) -> Option<Key> {
    let low = tok.to_lowercase();
    let k = match low.as_str() {
        "entrée" | "entree" | "enter" | "return" | "retour" | "intro" | "↵" | "⏎" => Key::Enter,
        "échap" | "echap" | "échappement" | "esc" | "escape" => Key::Escape,
        "tab" | "tabulation" => Key::Tab,
        "espace" | "space" | "espacio" | "spc" => Key::Space,
        "suppr" | "supprimer" | "delete" | "del" | "supr" => Key::Delete,
        "inser" | "insert" | "ins" | "insérer" | "inserer" => Key::Insert,
        "backspace" | "retourarrière" | "retourarriere" | "effacement" | "⌫" => Key::Backspace,
        "début" | "debut" | "home" | "origine" | "inicio" => Key::Home,
        "fin" | "end" => Key::End,
        "pageup" | "pgup" | "pageprec" | "pageprécédente" | "pagehaut" | "repág" => Key::PageUp,
        "pagedown" | "pgdn" | "pagesuiv" | "pagesuivante" | "pagebas" | "avpág" => Key::PageDown,
        "haut" | "up" | "↑" | "arrowup" | "arriba" => Key::ArrowUp,
        "bas" | "down" | "↓" | "arrowdown" | "abajo" => Key::ArrowDown,
        "gauche" | "left" | "←" | "arrowleft" | "izquierda" => Key::ArrowLeft,
        "droite" | "right" | "→" | "arrowright" | "derecha" => Key::ArrowRight,
        "moins" | "minus" | "menos" => Key::Minus,
        "plus" | "más" | "mas" => Key::Plus,
        "égal" | "egal" | "égale" | "equals" | "equal" => Key::Equals,
        "virgule" => Key::Comma,
        "point" => Key::Period,
        "pointvirgule" | "point-virgule" => Key::Semicolon,
        "deuxpoints" => Key::Colon,
        "accentgrave" | "grave" | "backtick" => Key::Backtick,
        _ => {
            let mut c = low.chars();
            let title: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
            return Key::from_name(tok).or_else(|| Key::from_name(&title));
        }
    };
    Some(k)
}

/// « Ctrl-Maj-D », « ctrl+shift+d », « Alt-Entrée », « Ctrl-- », « Cmd+K »…
pub fn parse_chord(s: &str) -> Result<Chord, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in s.chars().filter(|c| !c.is_whitespace()) {
        if (c == '-' || c == '+') && !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        } else {
            // Un « - » ou « + » au début ou après un séparateur : la touche elle-même.
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let Some(last) = tokens.pop() else { return Err(t("raccourci vide").into()) };
    let mut chord = Chord { ctrl: false, alt: false, shift: false, key: Key::A };
    for tok in &tokens {
        match modifier(&tok.to_lowercase()) {
            Some(0) => chord.ctrl = true,
            Some(1) => chord.alt = true,
            Some(_) => chord.shift = true,
            None => return Err(tr!("« {} » n'est pas un modificateur (Ctrl, Alt, Maj)", tok)),
        }
    }
    if modifier(&last.to_lowercase()).is_some() {
        return Err(t("il manque la touche").into());
    }
    chord.key = key_name(&last).ok_or_else(|| tr!("touche inconnue « {} »", last))?;
    Ok(chord)
}

/// Un problème du fichier : sur la ligne d'une clé (`key`), ou à une position (JSON invalide).
#[derive(Clone, Debug)]
pub struct Problem {
    pub key: Option<String>,
    pub pos: Option<(usize, usize)>,
    pub message: String,
    pub error: bool,
}

/// Les raccourcis en vigueur : ceux de la table, keymap.json appliqué.
pub struct Keymap {
    /// Dans l'ordre de `ENTRIES`.
    binds: Vec<Vec<Chord>>,
    display: Vec<&'static str>,
    /// Les commandes changées par le fichier.
    changed: Vec<bool>,
}

fn index(cmd: Cmd) -> usize {
    ENTRIES.iter().position(|e| e.cmd == cmd).expect("commande sans entrée")
}

/// Les raccourcis par défaut d'une commande, et les gestes de souris (affichés seulement).
pub fn defaults(e: &commands::Entry) -> (Vec<Chord>, Vec<&'static str>) {
    let mut keys = Vec::new();
    let mut mouse = Vec::new();
    for part in e.default_keys.split(" · ").filter(|p| !p.is_empty()) {
        match parse_chord(part) {
            Ok(c) => keys.push(c),
            Err(_) => mouse.push(part),
        }
    }
    (keys, mouse)
}

/// Garde les textes affichés sans les réallouer à chaque image (et sans fuite à chaque
/// rechargement : un même texte n'est gardé qu'une fois).
fn intern(s: String) -> &'static str {
    static POOL: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Default::default);
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = pool.get(s.as_str()) {
        return v;
    }
    let v: &'static str = Box::leak(s.into_boxed_str());
    pool.insert(v);
    v
}

impl Keymap {
    pub fn defaults() -> Self {
        Self::with(vec![None; ENTRIES.len()])
    }

    fn with(overrides: Vec<Option<Vec<Chord>>>) -> Self {
        let mut binds = Vec::with_capacity(ENTRIES.len());
        let mut display = Vec::with_capacity(ENTRIES.len());
        let mut changed = Vec::with_capacity(ENTRIES.len());
        for (e, o) in ENTRIES.iter().zip(overrides) {
            let (def, mouse) = defaults(e);
            changed.push(o.is_some());
            let keys = o.unwrap_or(def);
            let shown: Vec<String> = keys.iter().map(Chord::display).chain(mouse.iter().map(|m| m.to_string())).collect();
            display.push(intern(shown.join(" · ")));
            binds.push(keys);
        }
        Keymap { binds, display, changed }
    }

    /// Le fichier lu : None si ce n'est pas un objet JSON (le problème dit pourquoi).
    pub fn from_text(text: &str) -> (Option<Self>, Vec<Problem>) {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                let pos = (e.line().saturating_sub(1), e.column().saturating_sub(1));
                return (None, vec![Problem { key: None, pos: Some(pos), message: tr!("JSON invalide : {}", e), error: true }]);
            }
        };
        let Value::Object(map) = value else {
            return (None, vec![Problem { key: None, pos: Some((0, 0)), message: t("Le fichier doit être un objet { … }").into(), error: true }]);
        };
        let mut problems = Vec::new();
        let mut overrides: Vec<Option<Vec<Chord>>> = vec![None; ENTRIES.len()];
        for (id, v) in &map {
            if id.starts_with('$') {
                continue;
            }
            let problem = |message: String, error: bool| Problem { key: Some(id.clone()), pos: None, message, error };
            let Some(i) = ENTRIES.iter().position(|e| e.id == id) else {
                let near = ENTRIES.iter().map(|e| (crate::settings_help::distance(id, e.id), e.id)).min();
                problems.push(problem(
                    match near {
                        Some((d, near)) if d <= 3 => tr!("Commande inconnue « {} » : vouliez-vous dire « {} » ?", id, near),
                        _ => tr!("Commande inconnue « {} » : elle est ignorée", id),
                    },
                    false,
                ));
                continue;
            };
            let e = &ENTRIES[i];
            if e.scope == Scope::Fixed {
                problems.push(problem(tr!("« {} » n'est pas personnalisable ({})", id, e.default_keys), false));
                continue;
            }
            let texts: Vec<&str> = match v {
                Value::Null => Vec::new(),
                Value::String(s) => s.split('·').collect(),
                Value::Array(a) if a.iter().all(|x| x.is_string() || x.is_null()) => a.iter().filter_map(|x| x.as_str()).flat_map(|s| s.split('·')).collect(),
                _ => {
                    problems.push(problem(tr!("« {} » attend un raccourci ({}), une liste de raccourcis, ou {} pour le retirer", id, format!("\"{}\"", example()), r#""""#), true));
                    continue;
                }
            };
            let mut keys = Vec::new();
            let mut bad = false;
            for s in texts.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                match parse_chord(s) {
                    Ok(c) if !keys.contains(&c) => keys.push(c),
                    Ok(_) => {}
                    Err(why) => {
                        bad = true;
                        problems.push(problem(tr!("Raccourci illisible « {} » : {}", s, why), true));
                    }
                }
            }
            // Rien de lisible : le raccourci par défaut reste (plutôt qu'aucun).
            if !(bad && keys.is_empty()) {
                overrides[i] = Some(keys);
            }
        }
        let km = Keymap::with(overrides);
        // Deux commandes sur la même combinaison : signalé sur la ligne de celle(s) que le
        // fichier a changée(s).
        for (chord, cmds) in km.conflicts() {
            for &a in &cmds {
                let ia = index(a);
                if !km.changed[ia] {
                    continue;
                }
                for &b in cmds.iter().filter(|&&b| b != a) {
                    let eb = commands::entry(b);
                    problems.push(Problem {
                        key: Some(ENTRIES[ia].id.to_string()),
                        pos: None,
                        message: tr!("{} : déjà pris par « {} » ({}) ; un seul des deux répondra", crate::i18n::shortcut(&chord.display()), eb.label(), eb.id),
                        error: false,
                    });
                }
            }
        }
        (Some(km), problems)
    }

    #[cfg(test)]
    pub fn chords(&self, cmd: Cmd) -> &[Chord] {
        &self.binds[index(cmd)]
    }

    pub fn display(&self, cmd: Cmd) -> &'static str {
        self.display[index(cmd)]
    }

    #[cfg(test)]
    pub fn is_changed(&self, cmd: Cmd) -> bool {
        self.changed[index(cmd)]
    }

    /// Les combinaisons prises par plusieurs commandes (« = » et « + » comptent pour une).
    pub fn conflicts(&self) -> Vec<(Chord, Vec<Cmd>)> {
        let mut seen: Vec<(Chord, Vec<Cmd>)> = Vec::new();
        for (e, keys) in ENTRIES.iter().zip(&self.binds) {
            for c in keys {
                let c = Chord { key: canon(c.key), ..*c };
                match seen.iter_mut().find(|(k, _)| *k == c) {
                    Some((_, cmds)) if !cmds.contains(&e.cmd) => cmds.push(e.cmd),
                    Some(_) => {}
                    None => seen.push((c, vec![e.cmd])),
                }
            }
        }
        seen.retain(|(_, cmds)| cmds.len() > 1);
        seen
    }

    /// La commande de cette touche parmi celles de `scope` (et que `allow` garde) : la
    /// combinaison exacte d'abord (Ctrl-Maj-D ne répond pas à Ctrl-D), puis sans tenir compte
    /// de Maj pour une touche de ponctuation.
    pub fn command(&self, scope: Scope, key: Key, m: Modifiers, allow: impl Fn(Cmd) -> bool) -> Option<Cmd> {
        [false, true].into_iter().find_map(|lenient| ENTRIES.iter().zip(&self.binds).find(|(e, keys)| e.scope == scope && allow(e.cmd) && keys.iter().any(|c| c.matches(key, m, lenient))).map(|(e, _)| e.cmd))
    }

    /// La commande d'édition de cette touche.
    pub fn editor_command(&self, key: Key, m: Modifiers) -> Option<Cmd> {
        self.command(Scope::Editor, key, m, |_| true)
    }
}

static CURRENT: LazyLock<RwLock<Arc<Keymap>>> = LazyLock::new(|| RwLock::new(Arc::new(Keymap::defaults())));

/// Les raccourcis en vigueur.
pub fn current() -> Arc<Keymap> {
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set(k: Keymap) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(k);
}

/// Les raccourcis en vigueur d'une commande, en français (« Ctrl-Maj-D · Alt-J »).
pub fn shortcut(cmd: Cmd) -> &'static str {
    current().display(cmd)
}

pub fn path() -> Option<PathBuf> {
    Some(crate::platform::config_dir()?.join("tenet").join("keymap.json"))
}

/// Relit keymap.json et l'applique. Sans fichier : les raccourcis par défaut. Un JSON
/// invalide laisse les raccourcis en vigueur. Renvoie les problèmes à signaler.
pub fn load() -> Vec<Problem> {
    let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        set(Keymap::defaults());
        return Vec::new();
    };
    let (km, problems) = Keymap::from_text(&text);
    if let Some(km) = km {
        set(km);
    }
    problems
}

/// Un raccourci d'exemple, écrit dans la langue de l'interface (« Ctrl-Maj-D », « Ctrl-Shift-D »).
pub fn example() -> String {
    Chord { ctrl: true, alt: false, shift: true, key: Key::D }.written()
}

/// Le fichier de départ : une note d'aide, aucun changement.
pub fn template() -> String {
    let form = tr!("Forme : {}, ou une liste {}, ou {} (ou null) pour retirer le raccourci.", format!("\"id\": \"{}\"", example()), r#"["F4", "Alt-J"]"#, r#""""#);
    let help = [
        t("Raccourcis clavier personnalisés. Seuls les changements sont écrits ici : les autres commandes gardent leur raccourci par défaut."),
        form.as_str(),
        t("Modificateurs : Ctrl (⌘ sous macOS ; Cmd, Meta et Super sont synonymes), Alt, Maj ou Shift. Touches : A à Z, 0 à 9, F1 à F12, Entrée, Échap, Tab, Espace, Suppr, Inser, ↑ ↓ ← → (ou Haut, Bas, Gauche, Droite), ponctuation (/ , . ; `)."),
        t("Dans Tenet, la barre au-dessus de ce fichier donne pour chaque id son libellé et son raccourci par défaut, et « Ajouter un raccourci » les liste tous. Le fichier s'applique à l'enregistrement."),
    ];
    let mut map = serde_json::Map::new();
    map.insert("$help".into(), Value::Array(help.iter().map(|h| Value::String(h.to_string())).collect()));
    serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| "{}".into()) + "\n"
}

/// Crée keymap.json avec le modèle s'il manque ; renvoie son chemin.
pub fn ensure_file() -> Option<PathBuf> {
    let p = path()?;
    if !p.exists() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&p, template()).ok()?;
    }
    Some(p)
}

/// Les problèmes, placés dans le fichier (pour le panneau des problèmes).
pub fn diagnostics(text: &str, problems: &[Problem]) -> Vec<Diagnostic> {
    let lines: Vec<&str> = text.lines().collect();
    problems
        .iter()
        .map(|p| {
            let (line, col, len) = match (&p.pos, &p.key) {
                (Some((l, c)), _) => (*l, *c, 1),
                (None, Some(k)) => {
                    let (l, c) = lines.iter().enumerate().find_map(|(i, l)| (crate::settings_help::key_on_line(l).as_deref() == Some(k.as_str())).then(|| (i, l.find('"').map_or(0, |b| l[..b].chars().count())))).unwrap_or((0, 0));
                    (l, c, k.chars().count() + 2)
                }
                _ => (0, 0, 1),
            };
            Diagnostic { line, col, end_line: line, end_col: col + len, severity: if p.error { Severity::Error } else { Severity::Warning }, message: p.message.clone(), source: "keymap.json" }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(ctrl: bool, alt: bool, shift: bool, key: Key) -> Chord {
        Chord { ctrl, alt, shift, key }
    }

    #[test]
    fn parses_french_and_english() {
        assert_eq!(parse_chord("Ctrl-Maj-D"), Ok(c(true, false, true, Key::D)));
        assert_eq!(parse_chord("ctrl+shift+d"), Ok(c(true, false, true, Key::D)));
        assert_eq!(parse_chord("Cmd+K"), Ok(c(true, false, false, Key::K)));
        assert_eq!(parse_chord("Meta-Alt-Super-x"), Ok(c(true, true, false, Key::X)));
        assert_eq!(parse_chord("Alt-Entrée"), Ok(c(false, true, false, Key::Enter)));
        assert_eq!(parse_chord("alt+enter"), Ok(c(false, true, false, Key::Enter)));
        assert_eq!(parse_chord("Échap"), Ok(c(false, false, false, Key::Escape)));
        assert_eq!(parse_chord("Esc"), Ok(c(false, false, false, Key::Escape)));
        assert_eq!(parse_chord("Maj-F11"), Ok(c(false, false, true, Key::F11)));
        assert_eq!(parse_chord("shift+f3"), Ok(c(false, false, true, Key::F3)));
        assert_eq!(parse_chord("Ctrl--"), Ok(c(true, false, false, Key::Minus)));
        assert_eq!(parse_chord("Ctrl-moins"), Ok(c(true, false, false, Key::Minus)));
        assert_eq!(parse_chord("ctrl++"), Ok(c(true, false, false, Key::Plus)));
        assert_eq!(parse_chord("Ctrl-/"), Ok(c(true, false, false, Key::Slash)));
        assert_eq!(parse_chord("Alt-`"), Ok(c(false, true, false, Key::Backtick)));
        assert_eq!(parse_chord("Alt-1"), Ok(c(false, true, false, Key::Num1)));
        assert_eq!(parse_chord("Ctrl-Alt-←"), Ok(c(true, true, false, Key::ArrowLeft)));
        assert_eq!(parse_chord("alt+gauche"), Ok(c(false, true, false, Key::ArrowLeft)));
        assert_eq!(parse_chord("Alt-Up"), Ok(c(false, true, false, Key::ArrowUp)));
        assert_eq!(parse_chord("Ctrl-Espace"), Ok(c(true, false, false, Key::Space)));
        assert_eq!(parse_chord("Ctrl + Space"), Ok(c(true, false, false, Key::Space)));
        assert_eq!(parse_chord("Mayús-Intro"), Ok(c(false, false, true, Key::Enter)));
        assert_eq!(parse_chord("Tab"), Ok(c(false, false, false, Key::Tab)));
        assert!(parse_chord("").is_err());
        assert!(parse_chord("Ctrl-Maj").is_err());
        assert!(parse_chord("Hyper-K").is_err());
        assert!(parse_chord("Ctrl-Truc").is_err());
    }

    #[test]
    fn written_reads_back() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        for e in ENTRIES {
            for ch in defaults(e).0 {
                assert_eq!(parse_chord(&ch.written()), Ok(ch), "{}", ch.written());
            }
        }
    }

    #[test]
    fn default_table_is_sound() {
        let mut ids = HashSet::new();
        for e in ENTRIES {
            assert!(ids.insert(e.id), "id en double : {}", e.id);
            assert!(e.id.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "id : {}", e.id);
            let (keys, mouse) = defaults(e);
            assert!(mouse.iter().all(|m| m.contains("clic") || m.contains("molette")), "raccourci illisible pour {} : {:?}", e.id, mouse);
            // Le texte affiché ne change pas : c'est la forme de la table.
            let shown: Vec<String> = keys.iter().map(Chord::display).chain(mouse.iter().map(|m| m.to_string())).collect();
            assert_eq!(shown.join(" · "), e.default_keys);
        }
        let km = Keymap::defaults();
        assert!(km.conflicts().is_empty(), "{:?}", km.conflicts());
        assert_eq!(km.display(Cmd::Duplicate), "Ctrl-Maj-D");
        assert_eq!(km.display(Cmd::GotoDeclaration), "Ctrl-B · Ctrl-clic");
    }

    #[test]
    fn overrides_merge() {
        let (km, problems) = Keymap::from_text(r#"{ "$help": ["x"], "duplicate_line": "Alt-Maj-D", "goto_file": ["Ctrl-Maj-N", "alt+shift+o"], "find_usages": "", "rename": null }"#);
        let km = km.unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(km.chords(Cmd::Duplicate), &[c(false, true, true, Key::D)]);
        assert_eq!(km.display(Cmd::GotoFile), "Ctrl-Maj-N · Alt-Maj-O");
        assert!(km.chords(Cmd::FindUsages).is_empty());
        assert_eq!(km.display(Cmd::Rename), "");
        // Le reste garde ses valeurs par défaut.
        assert_eq!(km.display(Cmd::Save), "Ctrl-S");
        assert!(km.is_changed(Cmd::Duplicate) && !km.is_changed(Cmd::Save));
        // L'éditeur et l'application.
        assert_eq!(km.editor_command(Key::Z, Modifiers::COMMAND), Some(Cmd::Undo));
        let app = |k: Key, m: Modifiers| km.command(Scope::App, k, m, |_| true);
        assert_eq!(app(Key::D, Modifiers::ALT | Modifiers::SHIFT), Some(Cmd::Duplicate));
        assert_eq!(app(Key::D, Modifiers::COMMAND | Modifiers::SHIFT), None);
        assert_eq!(app(Key::D, Modifiers::COMMAND), Some(Cmd::DeployMenu));
        assert_eq!(app(Key::F7, Modifiers::ALT), None);
        assert_eq!(app(Key::P, Modifiers::COMMAND | Modifiers::SHIFT), Some(Cmd::ParameterInfo));
    }

    #[test]
    fn editor_keys() {
        let km = Keymap::defaults();
        let shift_ctrl = Modifiers::COMMAND | Modifiers::SHIFT;
        assert_eq!(km.editor_command(Key::Z, shift_ctrl), Some(Cmd::Redo));
        assert_eq!(km.editor_command(Key::F4, Modifiers::NONE), Some(Cmd::NextOccurrence));
        assert_eq!(km.editor_command(Key::F4, Modifiers::SHIFT), Some(Cmd::AllOccurrences));
        assert_eq!(km.editor_command(Key::Equals, Modifiers::COMMAND), Some(Cmd::Unfold));
        assert_eq!(km.editor_command(Key::Plus, shift_ctrl), Some(Cmd::UnfoldAll));
        // « / » en AZERTY vient avec Maj.
        assert_eq!(km.editor_command(Key::Slash, shift_ctrl), Some(Cmd::ToggleComment));
        assert_eq!(km.editor_command(Key::ArrowUp, Modifiers::ALT | Modifiers::SHIFT), Some(Cmd::MoveLineUp));
        assert_eq!(km.editor_command(Key::ArrowUp, Modifiers::ALT), Some(Cmd::CursorAbove));
        assert_eq!(km.editor_command(Key::D, shift_ctrl), None, "Ctrl-Maj-D est à l'application");
        let (km, _) = Keymap::from_text(r#"{ "undo": "Alt-Z" }"#);
        let km = km.unwrap();
        assert_eq!(km.editor_command(Key::Z, Modifiers::COMMAND), None);
        assert_eq!(km.editor_command(Key::Z, Modifiers::ALT), Some(Cmd::Undo));
    }

    #[test]
    fn conflicts_are_reported() {
        let (km, problems) = Keymap::from_text("{\n  \"duplicate_line\": \"Ctrl-S\"\n}");
        let km = km.unwrap();
        assert_eq!(km.conflicts(), vec![(c(true, false, false, Key::S), vec![Cmd::Save, Cmd::Duplicate])]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("save"), "{}", problems[0].message);
        let d = diagnostics("{\n  \"duplicate_line\": \"Ctrl-S\"\n}", &problems);
        assert_eq!((d[0].line, d[0].col), (1, 2));
        // Deux changements sur la même touche : signalé des deux côtés.
        let (_, problems) = Keymap::from_text(r#"{ "save_all": "F12", "about": "F12" }"#);
        assert_eq!(problems.len(), 2);
    }

    #[test]
    fn unknown_ids_and_bad_values() {
        let text = "{\n  \"duplicat_line\": \"F5\",\n  \"nothing_like_this_at_all\": \"F6\",\n  \"save\": 3,\n  \"find\": \"Ctrl-Truc\",\n  \"copy\": \"F7\"\n}";
        let (km, problems) = Keymap::from_text(text);
        assert!(km.is_some());
        assert_eq!(problems.len(), 5, "{problems:?}");
        let by = |k: &str| problems.iter().find(|p| p.key.as_deref() == Some(k)).unwrap();
        assert!(by("duplicat_line").message.contains("duplicate_line"));
        assert!(!by("duplicat_line").error);
        assert!(by("save").error);
        assert!(by("find").error);
        assert!(!by("copy").error, "fixe : averti");
        let d = diagnostics(text, &problems);
        assert!(d.iter().any(|x| x.line == 3 && x.severity == Severity::Error));
        // JSON invalide : rien d'appliqué.
        let (km, problems) = Keymap::from_text("{ \"save\": ");
        assert!(km.is_none() && problems.len() == 1 && problems[0].pos.is_some());
    }

    #[test]
    fn template_is_valid_and_empty() {
        let (km, problems) = Keymap::from_text(&template());
        assert!(problems.is_empty());
        assert!(ENTRIES.iter().all(|e| !km.as_ref().unwrap().is_changed(e.cmd)));
    }
}
