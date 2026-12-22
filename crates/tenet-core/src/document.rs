//! Un fichier ouvert : le texte, ses sélections, son historique et sa syntaxe.
//!
//! Toutes les positions sont en caractères depuis le début du texte. Une modification est une
//! liste de remplacements (plage d'origine → nouveau texte), triés et disjoints, appliqués en une
//! fois à toutes les sélections : c'est ce qui rend le multicurseur naturel.

use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ropey::Rope;
use tree_sitter::{InputEdit, Point};

use crate::history::{Change, History, Kind};
use crate::language::Language;
use crate::outline::{self, ItemKind, OutlineItem};
use crate::selection::{self, Selection};
use crate::syntax::{Highlight, Syntax};

pub const TAB: usize = 4;
/// Au-delà (caractères), une ligne est « très longue » (minifié, journal sur une ligne) :
/// l'éditeur n'en traite que la partie visible, et ses colonnes affichées sont ses colonnes
/// en caractères (tabulations comptées pour un) : les convertir coûterait un parcours de la
/// ligne entière à chaque fois.
pub const LONG_LINE: usize = 2000;
/// Au-delà (octets), la structure se calcule sur un autre fil (des dizaines de ms pour un
/// minifié de plusieurs Mo) ; la précédente sert en attendant.
pub const ASYNC_OUTLINE_BYTES: usize = 256 * 1024;
/// Au-delà de tant de déclarations, la structure se recalcule aussi sur un autre fil.
pub const ASYNC_OUTLINE_ITEMS: usize = 2000;

/// Une structure calculée sur un autre fil, et ce que ce calcul a appris.
type OutlineJob = std::sync::Arc<std::sync::Mutex<Option<(Vec<OutlineItem>, Option<outline::Reuse>)>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    Home,
    End,
    DocStart,
    DocEnd,
    PageUp(usize),
    PageDown(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Newline,
    Other,
}

fn class_of(c: char) -> CharClass {
    if c == '\n' || c == '\r' {
        CharClass::Newline
    } else if c.is_whitespace() {
        CharClass::Space
    } else if c.is_alphanumeric() || c == '_' || c == '$' {
        CharClass::Word
    } else {
        CharClass::Other
    }
}


/// Les nouvelles versions de tous les documents du processus. Qui suit des dizaines de
/// documents à chaque image (un multibuffer) sait sans les parcourir qu'aucun n'a changé.
static EDITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Avance à chaque nouvelle version d'un document, quel qu'il soit.
pub fn edits_generation() -> u64 {
    EDITS.load(std::sync::atomic::Ordering::Relaxed)
}

pub struct Document {
    pub rope: Rope,
    pub sels: Vec<Selection>,
    pub primary: usize,
    pub language: Language,
    pub path: Option<PathBuf>,
    history: History,
    syntax: Option<Syntax>,
    local_marks: Option<(u64, crate::locals::LocalMarks)>,
    /// Ce que l'analyse des variables locales garde d'une version à la suivante (voir
    /// `locals::analyze_reusing`).
    local_reuse: std::sync::Arc<std::sync::Mutex<crate::locals::Reuse>>,
    version: u64,
    /// Versions dues à une analyse reprise d'un autre fil, le texte restant le même (voir
    /// `text_version`).
    syntax_bumps: u64,
    /// Gros fichier : les lignes que montre l'éditeur (voir `set_view_lines`).
    view_lines: Range<usize>,
    saved_version: u64,
    /// Le texte enregistré (ou ouvert) : annuler jusqu'à le retrouver rend le document « propre ».
    /// Cloner une corde ne copie rien (morceaux partagés).
    saved_rope: Rope,
    /// `is_dirty` pour une version : (version << 1) | modifié ; u64::MAX : pas encore calculé.
    dirty_memo: std::sync::atomic::AtomicU64,
    outline: Option<(u64, Vec<OutlineItem>)>,
    /// Ce que le dernier calcul de la structure a appris (voir outline::Reuse).
    outline_reuse: Option<outline::Reuse>,
    /// Gros fichier : la structure en cours de calcul sur un autre fil, pour cette version.
    outline_job: Option<(u64, OutlineJob)>,
    /// Compte des structures calculées : ce qui en dépend se recalcule quand il change.
    outline_stamp: u64,
    /// Régions repliées (ligne d'ouverture, dernière ligne cachée), triées, disjointes.
    pub folds: Vec<(usize, usize)>,
    /// Durée de la dernière modification (texte + analyse incrémentale), en microsecondes.
    pub last_edit_us: u64,
    /// Les versions (de, à) d'une suite de modifications qui ne changent ni le nombre de
    /// lignes ni l'indentation d'aucune ligne (voir `indents_same_since`).
    same_indents: (u64, u64),
    /// Un guillemet ou une parenthèse tapé sur une sélection l'encadre.
    pub surround: bool,
    /// Plages suivies à travers les modifications (champs d'un modèle de code) : un texte
    /// tapé au bord d'une plage l'agrandit.
    pub tracked: Vec<Range<usize>>,
    /// Une position qui suit son texte à travers les modifications (l'encart ouvert sous une
    /// ligne).
    pub pin: Option<usize>,
    /// Retour à la ligne automatique : rangées de chaque ligne pour la largeur affichée
    /// (None : lignes non coupées, rien n'est calculé).
    wrap: Option<crate::wrap::WrapCache>,
    /// Fichier pathologique (minifié, imbriqué à l'extrême, énorme) ouvert en mode simplifié :
    /// texte brut, sans analyse ; l'édition reste complète.
    pub simplified: Option<Simplified>,
    /// Encodage du fichier, gardé à l'enregistrement (UTF-16 et Windows-1252 compris).
    pub encoding: crate::encoding::Encoding,
    /// Les autres vues du même texte (éditeurs côte à côte), par clé : leurs sélections et
    /// replis suivent les modifications faites dans la vue active (`swap_view` les échange).
    pub views: Vec<(u64, ViewMarks)>,
}

/// Ce qui est propre à une vue d'un document : sélections, replis, et rangées du retour à la
/// ligne (la largeur de chaque vue).
#[derive(Clone, Debug, Default)]
pub struct ViewMarks {
    pub sels: Vec<Selection>,
    pub primary: usize,
    pub folds: Vec<(usize, usize)>,
    wrap: Option<crate::wrap::WrapCache>,
}

/// Pourquoi un fichier est ouvert en mode simplifié.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Simplified {
    /// Lignes très longues (minifié : plus de 300 octets par ligne en moyenne, ou une ligne de
    /// plus de 10 000).
    LongLines,
    /// Imbrication de plus de SIMPLIFIED_DEPTH niveaux (JSON ou code généré).
    DeepNesting,
    /// Plus de SIMPLIFIED_BYTES.
    Huge,
}

/// Imbrication (crochets, accolades, parenthèses) au-delà de laquelle l'analyse est évitée.
pub const SIMPLIFIED_DEPTH: usize = 500;
/// Taille au-delà de laquelle l'analyse est évitée.
pub const SIMPLIFIED_BYTES: usize = 32 << 20;

/// Une ligne sans son saut de ligne final (`\n`, ou `\r\n`) : comme `Document::line_len`.
fn without_eol(s: &str) -> &str {
    match s.strip_suffix('\n') {
        Some(t) => t.strip_suffix('\r').unwrap_or(t),
        None => s,
    }
}

/// Le texte est-il pathologique pour l'éditeur (analyse, coloration, structure) ? Un passage
/// sur les octets.
pub fn simplified_reason(text: &str) -> Option<Simplified> {
    if text.len() > SIMPLIFIED_BYTES {
        return Some(Simplified::Huge);
    }
    if text.len() < 4096 {
        return None;
    }
    let b = text.as_bytes();
    // L'imbrication d'abord : même sur une ligne, l'analyse y serait trop lente. Les signes
    // ouvrants et fermants sont trouvés par recherche vectorisée (memchr) puis pris dans
    // l'ordre : un octet après l'autre, un fichier de 8 Mo coûtait 19 ms à l'ouverture.
    let mut opens = memchr::memchr3_iter(b'{', b'[', b'(', b);
    let mut closes = memchr::memchr3_iter(b'}', b']', b')', b);
    let (mut open, mut close) = (opens.next(), closes.next());
    let mut depth = 0usize;
    loop {
        match (open, close) {
            (Some(o), Some(c)) if o < c => {}
            (Some(_), None) => {}
            (_, Some(_)) => {
                depth = depth.saturating_sub(1);
                close = closes.next();
                continue;
            }
            (None, None) => break,
        }
        depth += 1;
        if depth > SIMPLIFIED_DEPTH {
            return Some(Simplified::DeepNesting);
        }
        open = opens.next();
    }
    // Les lignes comptées d'un seul passage vectorisé ; une ligne de plus de LONG octets (saut
    // de ligne compris) cherchée par bonds : du début d'une ligne, le dernier saut de ligne des
    // LONG octets qui suivent ; aucun, la ligne est trop longue.
    const LONG: usize = 10_000;
    let lines = memchr::memchr_iter(b'\n', b).count() + 1;
    let mut start = 0;
    let long_line = loop {
        let window = &b[start..(start + LONG).min(b.len())];
        match memchr::memrchr(b'\n', window) {
            Some(k) => start += k + 1,
            // La fin du texte, sans saut de ligne : trop longue au-delà de LONG octets.
            None => break b.len() - start > LONG,
        }
    };
    (text.len() / lines > 300 || long_line).then_some(Simplified::LongLines)
}

/// [`simplified_reason`] octet par octet : la référence des tests.
#[cfg(test)]
fn simplified_reason_bytewise(text: &str) -> Option<Simplified> {
    if text.len() > SIMPLIFIED_BYTES {
        return Some(Simplified::Huge);
    }
    if text.len() < 4096 {
        return None;
    }
    let (mut lines, mut line_len, mut longest) = (1usize, 0usize, 0usize);
    let (mut depth, mut deepest) = (0usize, 0usize);
    for &b in text.as_bytes() {
        line_len += 1;
        match b {
            b'\n' => {
                lines += 1;
                longest = longest.max(line_len);
                line_len = 0;
            }
            b'{' | b'[' | b'(' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' | b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    longest = longest.max(line_len);
    if deepest > SIMPLIFIED_DEPTH {
        return Some(Simplified::DeepNesting);
    }
    (text.len() / lines > 300 || longest > 10_000).then_some(Simplified::LongLines)
}

/// Au-delà, l'éditeur refuse un fichier (l'application ouvre les gros fichiers dans la vue
/// texte du moteur de tableaux, qui ne charge rien en entier) : le texte, la copie en `Rope` et
/// la conversion prendraient plusieurs fois sa taille en mémoire.
pub const MAX_OPEN_BYTES: u64 = 1 << 30;

/// Un fichier ordinaire (liens suivis) : ni FIFO, ni périphérique (`/dev/zero`), ni socket, ni
/// dossier. Lire les autres bloque (une FIFO sans écrivain bloque dès l'ouverture) ou ne finit
/// jamais (`/dev/zero` remplit la mémoire).
pub fn is_readable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Le contenu d'un fichier ordinaire ; les autres sont refusés avant d'être ouverts.
fn read_regular(path: &Path) -> std::io::Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_OPEN_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, "fichier trop gros pour l'éditeur"));
    }
    if !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, if meta.is_dir() { "c'est un dossier" } else { "pas un fichier ordinaire (FIFO, périphérique, socket)" }));
    }
    let mut file = std::fs::File::open(path)?;
    // Remplacé entre-temps par autre chose (course entre metadata et open) : refusé aussi.
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "pas un fichier ordinaire"));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(1 << 30) as usize);
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(bytes)
}

/// Balises ouvertes (non fermées) au-delà desquelles un HTML ou un XML est ouvert en mode
/// simplifié : le scanner de tree-sitter-html y devient quadratique (290 Ko de balises jamais
/// fermées : 18 s d'analyse à chaque modification).
pub const SIMPLIFIED_TAG_DEPTH: usize = 2000;

/// Les éléments HTML sans fermeture.
const VOID_TAGS: &[&[u8]] = &[b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta", b"param", b"source", b"track", b"wbr", b"keygen", b"command"];

/// L'imbrication des balises d'un HTML ou d'un XML dépasse-t-elle SIMPLIFIED_TAG_DEPTH ? Un
/// passage sur les octets ; `<br>`, `<x/>`, `<!…>` et `<?…?>` ne comptent pas.
pub fn markup_too_deep(text: &str, lang: Language) -> bool {
    if !matches!(lang, Language::Html | Language::Xml) || text.len() < 4096 {
        return false;
    }
    let b = text.as_bytes();
    let (mut depth, mut i) = (0usize, 0usize);
    while let Some(off) = b[i..].iter().position(|&c| c == b'<') {
        i += off + 1;
        match b.get(i) {
            Some(b'/') => depth = depth.saturating_sub(1),
            Some(c) if c.is_ascii_alphabetic() => {
                let name_end = b[i..].iter().position(|&c| !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b':' | b'_'))).map_or(b.len(), |n| i + n);
                let name = b[i..name_end].to_ascii_lowercase();
                // Jusqu'au `>` (ou au `<` suivant : « <a<a<a… » resterait linéaire).
                let close = b[name_end..].iter().position(|&c| c == b'>' || c == b'<').map(|n| name_end + n);
                let self_closing = close.is_some_and(|c| b[c] == b'>' && c > 0 && b[c - 1] == b'/');
                if !self_closing && !(lang == Language::Html && VOID_TAGS.contains(&name.as_slice())) {
                    depth += 1;
                    if depth > SIMPLIFIED_TAG_DEPTH {
                        return true;
                    }
                }
                i = name_end;
            }
            _ => {}
        }
    }
    false
}

/// La raison du mode simplifié d'un fichier : [`simplified_reason`], et les balises trop
/// imbriquées d'un HTML ou d'un XML.
fn simplified_for(text: &str, path: &Path) -> Option<Simplified> {
    simplified_reason(text).or_else(|| markup_too_deep(text, Language::from_path(path)).then_some(Simplified::DeepNesting))
}

impl Document {
    pub fn new(text: &str, language: Language) -> Self {
        let rope = Rope::from_str(text);
        let syntax = Syntax::for_editor(language, &rope);
        Self {
            saved_rope: rope.clone(),
            dirty_memo: std::sync::atomic::AtomicU64::new(u64::MAX),
            rope,
            sels: vec![Selection::cursor(0)],
            primary: 0,
            language,
            path: None,
            history: History::default(),
            syntax,
            local_marks: None,
            local_reuse: Default::default(),
            version: 0,
            saved_version: 0,
            outline: None,
            outline_reuse: None,
            outline_job: None,
            outline_stamp: 0,
            syntax_bumps: 0,
            view_lines: 0..0,
            folds: Vec::new(),
            last_edit_us: 0,
            same_indents: (0, 0),
            surround: true,
            tracked: Vec::new(),
            pin: None,
            wrap: None,
            simplified: None,
            encoding: crate::encoding::Encoding::Utf8,
            views: Vec::new(),
        }
    }

    /// Une autre vue : les sélections et replis de la vue active, copiés, sous la clé `key`.
    pub fn add_view(&mut self, key: u64) {
        self.views.retain(|v| v.0 != key);
        self.views.push((key, ViewMarks { sels: self.sels.clone(), primary: self.primary, folds: self.folds.clone(), wrap: self.wrap.clone() }));
    }

    /// Un retour à la ligne à tenir à jour : celui de la vue active ou d'une autre.
    fn wraps_any(&self) -> bool {
        self.wrap.is_some() || self.views.iter().any(|v| v.1.wrap.is_some())
    }

    fn wraps_mut(&mut self) -> impl Iterator<Item = &mut crate::wrap::WrapCache> {
        self.wrap.iter_mut().chain(self.views.iter_mut().filter_map(|v| v.1.wrap.as_mut()))
    }

    pub fn remove_view(&mut self, key: u64) {
        self.views.retain(|v| v.0 != key);
    }

    /// Échange la vue active et la vue `key` (sans effet si elle n'existe pas) : ses sélections
    /// et replis deviennent ceux du document, les actuels sont rangés sous cette clé.
    pub fn swap_view(&mut self, key: u64) -> bool {
        let Some(i) = self.views.iter().position(|v| v.0 == key) else { return false };
        let m = &mut self.views[i].1;
        std::mem::swap(&mut self.sels, &mut m.sels);
        std::mem::swap(&mut self.primary, &mut m.primary);
        std::mem::swap(&mut self.folds, &mut m.folds);
        std::mem::swap(&mut self.wrap, &mut m.wrap);
        let lines = self.len_lines();
        self.folds.retain(|&(a, b)| a < b && b < lines);
        self.clamp_sels();
        true
    }

    /// Un fichier pathologique. Minifié : analysé (`parse`) ou à analyser ailleurs, pour la
    /// coloration des seuls morceaux affichés ; rien d'autre (structure, replis, erreurs).
    /// Imbriqué à l'extrême ou énorme : texte brut, l'analyse elle-même coûterait trop.
    fn new_simplified(text: &str, path: &Path, why: Simplified, parse: bool) -> Self {
        let lang = Language::from_path_text(path, text);
        let mut doc = Self::new(text, if why == Simplified::LongLines && parse { lang } else { Language::Plain });
        if why == Simplified::LongLines {
            doc.language = lang;
        }
        // L'arbre ne sert qu'aux couleurs des morceaux affichés : au-delà du seuil d'ouverture
        // en fenêtre, jamais d'arbre complet (des centaines de Mo pour un minifié).
        if let Some(s) = &mut doc.syntax {
            s.window_only();
        }
        doc.path = Some(path.to_path_buf());
        doc.simplified = Some(why);
        doc
    }

    pub fn open(path: &Path) -> std::io::Result<Self> {
        let bytes = read_regular(path)?;
        let (text, encoding) = crate::encoding::decode(&bytes);
        if let Some(why) = simplified_for(&text, path) {
            let mut doc = Self::new_simplified(&text, path, why, true);
            doc.encoding = encoding;
            return Ok(doc);
        }
        let mut doc = Self::new(&text, Language::from_path_text(path, &text));
        doc.path = Some(path.to_path_buf());
        doc.encoding = encoding;
        Ok(doc)
    }

    /// Le texte seul, sans analyse : de quoi l'afficher tout de suite (sans couleurs) pendant
    /// qu'un autre fil l'analyse. [`Self::adopt_syntax`] y mettra l'analyse.
    pub fn open_plain(path: &Path) -> std::io::Result<Self> {
        let bytes = read_regular(path)?;
        let (text, encoding) = crate::encoding::decode(&bytes);
        if let Some(why) = simplified_for(&text, path) {
            let mut doc = Self::new_simplified(&text, path, why, false);
            doc.encoding = encoding;
            return Ok(doc);
        }
        let mut doc = Self::new(&text, Language::Plain);
        doc.language = Language::from_path_text(path, &text);
        doc.path = Some(path.to_path_buf());
        doc.encoding = encoding;
        Ok(doc)
    }

    /// Le document attend-il son analyse (ouvert par [`Self::open_plain`]) ?
    pub fn awaits_syntax(&self) -> bool {
        self.syntax.is_none() && crate::syntax::ts_language(self.language).is_some()
    }

    /// Reprend l'analyse de `parsed`, le même fichier analysé sur un autre fil. Si le texte a
    /// changé entre-temps (frappe très rapide), il est réanalysé ici. La version avance : tout
    /// ce qui dépend de l'arbre (couleurs, structure…) se recalcule ; un document enregistré le
    /// reste.
    pub fn adopt_syntax(&mut self, parsed: Document) {
        if !self.awaits_syntax() {
            return;
        }
        if parsed.language == self.language && parsed.rope == self.rope {
            self.syntax = parsed.syntax;
            self.outline_reuse = parsed.outline_reuse;
            self.outline = parsed.outline.map(|(_, items)| (self.version + 1, items));
        } else {
            self.syntax = Syntax::for_editor(self.language, &self.rope);
        }
        if self.simplified.is_some()
            && let Some(s) = &mut self.syntax
        {
            s.window_only();
        }
        let clean = !self.is_dirty();
        self.bump_version();
        if clean {
            self.mark_saved();
        }
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let tmp = path.with_extension(format!("{}.tenet-tmp", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
        // Un autre encodage que l'UTF-8 : converti d'abord (un caractère impossible en
        // Windows-1252 arrête tout avant d'écrire quoi que ce soit).
        let converted = match self.encoding {
            crate::encoding::Encoding::Utf8 | crate::encoding::Encoding::Utf8Lossy => None,
            enc => Some(crate::encoding::encode(&self.rope.to_string(), enc)?.into_owned()),
        };
        {
            let mut file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            match &converted {
                Some(bytes) => std::io::Write::write_all(&mut file, bytes)?,
                None => {
                    for chunk in self.rope.chunks() {
                        std::io::Write::write_all(&mut file, chunk.as_bytes())?;
                    }
                }
            }
            std::io::Write::flush(&mut file)?;
        }
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, path)?;
        self.mark_saved();
        self.history.seal();
        Ok(())
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Ne change qu'avec le texte (pas quand un arbre analysé sur un autre fil arrive : la
    /// fenêtre d'un gros fichier qui suit la vue) : clé de ce qui ne lit que le texte.
    pub fn text_version(&self) -> u64 {
        self.version - self.syntax_bumps
    }

    /// Le fichier a changé sur le disque (autre programme, checkout, pull…) : le tampon prend
    /// le nouveau texte. Seule la partie différente est remplacée (curseurs et repliages restent
    /// en place ailleurs), l'opération s'annule par Ctrl-Z et le document est « enregistré ».
    pub fn reload_from(&mut self, text: &str) -> bool {
        let edit = reload_edit(&self.rope, text);
        self.apply_reload(edit)
    }

    /// Applique un changement calculé par `reload_edit` (sur un autre fil, pour une version
    /// du document qui doit être celle-ci).
    pub fn apply_reload(&mut self, edit: Option<(Range<usize>, String)>) -> bool {
        let Some((range, middle)) = edit else {
            self.mark_saved();
            return false;
        };
        self.seal_history();
        self.apply(vec![(range, middle)], crate::history::Kind::Other);
        self.seal_history();
        self.mark_saved();
        true
    }

    /// Prend la place du document : `other` est le même fichier relu et analysé sur un autre fil
    /// (un changement trop gros pour être appliqué et réanalysé sur place, sans figer). La
    /// version avance (tout ce qui en dépend se recalcule), les curseurs restent où ils peuvent,
    /// l'historique d'annulation repart de zéro ; le document est « enregistré ».
    pub fn replace_with(&mut self, mut other: Document) {
        let version = self.version + 1;
        other.path = self.path.take();
        other.sels = std::mem::take(&mut self.sels);
        other.primary = self.primary;
        other.surround = self.surround;
        other.pin = self.pin.map(|p| p.min(other.rope.len_chars()));
        other.views = std::mem::take(&mut self.views);
        // Un autre texte : les rangées des autres vues sont à recalculer.
        for v in &mut other.views {
            v.1.wrap = None;
        }
        other.version = version;
        other.mark_saved();
        *self = other;
        self.clamp_sels();
    }

    /// Le texte actuel est celui enregistré (ou ouvert).
    fn mark_saved(&mut self) {
        self.saved_version = self.version;
        self.saved_rope = self.rope.clone();
    }

    /// Modifié depuis l'enregistrement (ou l'ouverture) : une autre version, et un autre texte
    /// (annuler jusqu'au texte enregistré n'en laisse rien). La comparaison ne se fait qu'à
    /// longueur égale, une fois par version.
    /// Une nouvelle version du texte (voir [`edits_generation`]).
    fn bump_version(&mut self) {
        self.version += 1;
        EDITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_dirty(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.version == self.saved_version {
            return false;
        }
        let memo = self.dirty_memo.load(Relaxed);
        if memo != u64::MAX && memo >> 1 == self.version {
            return memo & 1 == 1;
        }
        let dirty = self.rope.len_bytes() != self.saved_rope.len_bytes() || self.rope != self.saved_rope;
        self.dirty_memo.store(self.version << 1 | dirty as u64, Relaxed);
        dirty
    }

    pub fn primary(&self) -> Selection {
        self.sels[self.primary.min(self.sels.len() - 1)]
    }

    // ---------------------------------------------------------------- lignes

    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn line_of(&self, pos: usize) -> usize {
        self.rope.char_to_line(pos.min(self.rope.len_chars()))
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line.min(self.rope.len_lines()))
    }

    /// Longueur de la ligne en caractères, sans le saut de ligne.
    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let l = self.rope.line(line);
        // Une ligne dans un seul morceau de la corde (presque toutes) : comptée dans le texte
        // même, sans redescendre dans l'arbre de la corde pour chaque caractère lu.
        if let Some(s) = l.as_str() {
            return without_eol(s).chars().count();
        }
        let mut n = l.len_chars();
        if n > 0 && l.char(n - 1) == '\n' {
            n -= 1;
            if n > 0 && l.char(n - 1) == '\r' {
                n -= 1;
            }
        }
        n
    }

    pub fn line_end(&self, line: usize) -> usize {
        self.line_start(line) + self.line_len(line)
    }

    /// Texte de la ligne, sans le saut de ligne.
    pub fn line_text(&self, line: usize) -> Cow<'_, str> {
        if line >= self.rope.len_lines() {
            return Cow::Borrowed("");
        }
        // Une ligne dans un seul morceau de la corde : empruntée telle quelle (une descente dans
        // l'arbre de la corde au lieu de cinq ; l'éditeur en lit des dizaines par image).
        if let Some(t) = self.rope.line(line).as_str() {
            return Cow::Borrowed(without_eol(t));
        }
        let start = self.line_start(line);
        Cow::from(self.rope.slice(start..start + self.line_len(line)))
    }

    pub fn line_col(&self, pos: usize) -> (usize, usize) {
        let line = self.line_of(pos);
        (line, pos - self.line_start(line))
    }

    pub fn pos(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.line_start(line) + col.min(self.line_len(line))
    }

    /// Colonne affichée (tabulations développées) d'une colonne en caractères.
    pub fn visual_col(&self, line: usize, col: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let len = self.line_len(line);
        if len > LONG_LINE {
            return col.min(len);
        }
        let mut v = 0;
        // Sans copier la ligne.
        for c in self.rope.line(line).chars().take(col.min(self.line_len(line))) {
            v = if c == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
        }
        v
    }

    pub fn col_from_visual(&self, line: usize, visual: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let len = self.line_len(line);
        if len > LONG_LINE {
            return visual.min(len);
        }
        let mut v = 0;
        for (i, c) in self.rope.line(line).chars().take(self.line_len(line)).enumerate() {
            let next = if c == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
            if next > visual {
                return i;
            }
            v = next;
        }
        self.line_len(line)
    }

    fn indent_of(&self, line: usize) -> String {
        if line >= self.rope.len_lines() {
            return String::new();
        }
        // Sans copier la ligne (elle peut faire des Mo).
        self.rope.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    }

    fn char_at(&self, pos: usize) -> Option<char> {
        (pos < self.rope.len_chars()).then(|| self.rope.char(pos))
    }

    // ---------------------------------------------------------------- syntaxe

    /// Le couple (ouvrant, fermant) touché par `pos` : accolade, parenthèse, crochet ou
    /// guillemets d'une chaîne. Cherché dans l'arbre syntaxique : une accolade dans une chaîne
    /// ou un commentaire n'est pas appariée. Positions en caractères, sur le délimiteur.
    pub fn matching_pair(&self, pos: usize) -> Option<(usize, usize)> {
        let tree = self.syntax.as_ref()?.tree()?;
        let len = self.rope.len_chars();
        // Le caractère sous le curseur d'abord, puis celui qui le précède (comme IntelliJ).
        for at in [Some(pos).filter(|&p| p < len), pos.checked_sub(1).filter(|&p| p < len)].into_iter().flatten() {
            let c = self.rope.char(at);
            if !"(){}[]\"'`".contains(c) {
                continue;
            }
            let byte = self.rope.char_to_byte(at);
            let Some(leaf) = tree.root_node().descendant_for_byte_range(byte, byte + c.len_utf8()) else {
                continue;
            };
            let pair = |node: tree_sitter::Node| -> Option<(usize, usize)> {
                let (s, e) = (node.start_byte(), node.end_byte());
                if e < s + 2 {
                    return None;
                }
                let first = self.rope.char(self.rope.byte_to_char(s));
                let last_at = self.rope.byte_to_char(e) - 1;
                let last = self.rope.char(last_at);
                let ok = matches!((first, last), ('(', ')') | ('{', '}') | ('[', ']')) || (first == last && "\"'`".contains(first));
                ok.then(|| (self.rope.byte_to_char(s), last_at))
            };
            // Le délimiteur est une feuille : son parent est le nœud qu'il encadre.
            let mut node = Some(leaf);
            for _ in 0..3 {
                let Some(n) = node else { break };
                if let Some((a, b)) = pair(n)
                    && (a == at || b == at)
                {
                    return Some((a, b));
                }
                node = n.parent();
            }
        }
        None
    }

    // ---------------------------------------------------------------- repliage

    /// Reporte les régions repliées après des modifications (ligne de début, ligne de fin de
    /// la plage remplacée, lignes ajoutées moins lignes ôtées). Une région touchée est dépliée.
    fn shift_folds(&mut self, line_edits: &[(usize, usize, isize)]) {
        let mut folds = std::mem::take(&mut self.folds);
        shift_fold_list(&mut folds, line_edits);
        self.folds = folds;
        for v in &mut self.views {
            shift_fold_list(&mut v.1.folds, line_edits);
        }
    }
}

fn shift_fold_list(folds: &mut Vec<(usize, usize)>, line_edits: &[(usize, usize, isize)]) {
    {
        folds.retain_mut(|(a, b)| {
            let mut delta: isize = 0;
            for &(s, e, d) in line_edits {
                if e < *a {
                    delta += d;
                } else if s <= *b && !(s == *a && e == *a && d == 0) {
                    return false;
                }
            }
            *a = (*a as isize + delta) as usize;
            *b = (*b as isize + delta) as usize;
            true
        });
    }
}

impl Document {
    /// Fin de la région repliable qui commence sur `line`, si elle existe.
    pub fn fold_range(&self, line: usize) -> Option<(usize, usize)> {
        if self.simplified.is_some() {
            return None;
        }
        let syntax = self.syntax.as_ref()?;
        crate::fold::fold_end_with(syntax.tree()?, line, &|n| syntax.end_of(n)).map(|end| (line, end.min(self.len_lines().saturating_sub(1))))
    }

    /// Défilement collant : les blocs englobants de `line` dont l'en-tête est au-dessus d'elle,
    /// du plus extérieur au plus intérieur (voir [`crate::sticky`]).
    pub fn sticky_scopes(&self, line: usize) -> Vec<crate::sticky::Scope> {
        if self.simplified.is_some() || line >= self.len_lines() {
            return Vec::new();
        }
        match self.syntax.as_ref().and_then(|s| Some((s, s.tree()?))) {
            Some((syntax, tree)) => crate::sticky::scopes_at_with(tree, line, &|n| syntax.end_of(n)),
            None => Vec::new(),
        }
    }

    pub fn is_folded(&self, line: usize) -> bool {
        self.folds.iter().any(|&(a, _)| a == line)
    }

    pub fn fold_line(&mut self, line: usize) -> bool {
        let Some((a, b)) = self.fold_range(line) else {
            return false;
        };
        if b <= a {
            return false;
        }
        // Les régions intérieures disparaissent dans la nouvelle.
        self.folds.retain(|&(x, y)| y < a || x > b);
        let at = self.folds.partition_point(|&(x, _)| x < a);
        self.folds.insert(at, (a, b));
        // Les curseurs cachés remontent sur la ligne d'ouverture.
        let end = self.line_end(a);
        for s in &mut self.sels {
            let l = self.rope.char_to_line(s.head.min(self.rope.len_chars()));
            if l > a && l <= b {
                *s = Selection::cursor(end);
            }
        }
        self.primary = selection::normalize(&mut self.sels, self.primary);
        true
    }

    pub fn unfold_line(&mut self, line: usize) -> bool {
        let n = self.folds.len();
        self.folds.retain(|&(a, b)| !(a == line || (line > a && line <= b)));
        n != self.folds.len()
    }

    pub fn toggle_fold(&mut self, line: usize) {
        if !self.unfold_line(line) {
            self.fold_line(line);
        }
    }

    /// Ctrl-moins : replie le plus petit bloc autour du curseur (ou qui s'ouvre sur sa ligne).
    pub fn fold_at_cursor(&mut self) {
        let line = self.line_of(self.primary().head);
        if !self.is_folded(line) && self.fold_range(line).is_some() {
            self.fold_line(line);
            return;
        }
        let Some((syntax, tree)) = self.syntax.as_ref().and_then(|s| Some((s, s.tree()?))) else {
            return;
        };
        if let Some(start) = crate::fold::enclosing_fold_start_with(tree, line, &|n| syntax.end_of(n)) {
            self.fold_line(start);
        }
    }

    /// Ctrl-plus : déplie le bloc du curseur.
    pub fn unfold_at_cursor(&mut self) {
        let line = self.line_of(self.primary().head);
        self.unfold_line(line);
    }

    /// Ctrl-Maj-moins : replie le corps de toutes les méthodes et fonctions.
    pub fn fold_all(&mut self) {
        let lines: Vec<usize> = self.outline_sync().iter().filter(|i| i.kind != crate::outline::ItemKind::Class).map(|i| i.line).collect();
        for l in lines {
            // La région peut commencer sur la ligne du nom ou, en style PSR, sur l'accolade.
            if self.fold_range(l).is_some() {
                self.fold_line(l);
            }
        }
    }

    pub fn unfold_all(&mut self) {
        self.folds.clear();
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.folds.iter().any(|&(a, b)| line > a && line <= b)
    }

    /// Nombre de lignes affichées (les lignes cachées par un repliage ne comptent pas).
    pub fn visible_lines(&self) -> usize {
        self.len_lines() - self.folds.iter().map(|&(a, b)| b - a).sum::<usize>()
    }

    pub fn line_to_row(&self, line: usize) -> usize {
        let mut hidden = 0;
        for &(a, b) in &self.folds {
            if b < line {
                hidden += b - a;
            } else if a < line {
                return a - hidden; // ligne cachée : celle de l'en-tête
            } else {
                break;
            }
        }
        line - hidden
    }

    pub fn row_to_line(&self, row: usize) -> usize {
        let mut line = row;
        for &(a, b) in &self.folds {
            if a < line {
                line += b - a;
            } else {
                break;
            }
        }
        line.min(self.len_lines().saturating_sub(1))
    }

    /// La ligne visible située `delta` lignes affichées plus loin.
    pub fn step_visible(&self, line: usize, delta: isize) -> usize {
        let row = self.line_to_row(line) as isize + delta;
        self.row_to_line(row.clamp(0, self.visible_lines().saturating_sub(1) as isize) as usize)
    }

    // ---------------------------------------------------------------- retour à la ligne

    /// Retour à la ligne automatique à `width` colonnes, ou aucun. Le calcul complet ne se
    /// fait qu'au changement de largeur ; un document sans retour à la ligne ne coûte rien.
    pub fn set_wrap(&mut self, width: Option<usize>) {
        match width {
            None => self.wrap = None,
            Some(w) => {
                let w = w.max(crate::wrap::MIN_WIDTH);
                if self.wrap.as_ref().is_none_or(|c| c.width() != w) {
                    self.wrap = Some(crate::wrap::WrapCache::new(&self.rope, w));
                }
            }
        }
    }

    pub fn wrap_width(&self) -> Option<usize> {
        self.wrap.as_ref().map(|w| w.width())
    }

    /// Rangées affichées par une ligne (1 sans retour à la ligne).
    pub fn line_rows(&self, line: usize) -> usize {
        self.wrap.as_ref().map_or(1, |w| w.rows(line))
    }

    /// Les coupures d'une ligne (aucune sans retour à la ligne).
    pub fn wrap_breaks(&self, line: usize) -> crate::wrap::Breaks {
        match &self.wrap {
            Some(w) if w.rows(line) > 1 => w.breaks_of(&self.rope, line),
            _ => crate::wrap::Breaks::default(),
        }
    }

    /// Rangées cachées par un repli (a, b).
    fn folded_rows(w: &crate::wrap::WrapCache, a: usize, b: usize) -> usize {
        w.before(b + 1) - w.before(a + 1)
    }

    /// Première rangée affichée d'une ligne (repliages et retours à la ligne compris) ; une
    /// ligne cachée donne celle de son en-tête.
    pub fn line_to_vrow(&self, line: usize) -> usize {
        let Some(w) = &self.wrap else { return self.line_to_row(line) };
        let mut hidden = 0;
        for &(a, b) in &self.folds {
            if b < line {
                hidden += Self::folded_rows(w, a, b);
            } else if a < line {
                return w.before(a) - hidden;
            } else {
                break;
            }
        }
        w.before(line) - hidden
    }

    /// La ligne affichée à la rangée `vrow`, et la rangée dans cette ligne.
    pub fn vrow_to_line(&self, vrow: usize) -> (usize, usize) {
        let Some(w) = &self.wrap else { return (self.row_to_line(vrow), 0) };
        let mut hidden = 0;
        for &(a, b) in &self.folds {
            if vrow + hidden < w.before(a + 1) {
                break;
            }
            hidden += Self::folded_rows(w, a, b);
        }
        w.line_at(vrow + hidden)
    }

    /// Nombre de rangées affichées.
    pub fn visible_vrows(&self) -> usize {
        let Some(w) = &self.wrap else { return self.visible_lines() };
        w.total() - self.folds.iter().map(|&(a, b)| Self::folded_rows(w, a, b)).sum::<usize>()
    }

    /// Ligne et rangée affichée (dans la ligne) d'une position.
    pub fn vrow_of(&self, pos: usize) -> (usize, usize) {
        let (line, col) = self.line_col(pos);
        if self.line_rows(line) == 1 {
            return (line, 0);
        }
        (line, self.wrap_breaks(line).row_of(col))
    }

    /// Colonne à l'écran (retrait compris) d'une position dans sa rangée.
    pub fn screen_col(&self, pos: usize) -> usize {
        let (line, col) = self.line_col(pos);
        if self.line_rows(line) == 1 {
            return self.visual_col(line, col);
        }
        let b = self.wrap_breaks(line);
        let k = b.row_of(col);
        self.visual_col(line, col) - self.visual_col(line, b.row_start(k)) + b.indent_of(k)
    }

    /// La position de la rangée `k` de `line` la plus proche de la colonne d'écran `goal`.
    fn pos_in_row(&self, line: usize, k: usize, goal: usize) -> usize {
        let len = self.line_len(line);
        let b = self.wrap_breaks(line);
        let k = k.min(b.rows() - 1);
        let (rs, re) = (b.row_start(k), b.row_end(k, len));
        let want = self.visual_col(line, rs) + goal.saturating_sub(b.indent_of(k));
        let last = if k + 1 < b.rows() { re.saturating_sub(1).max(rs) } else { len };
        self.line_start(line) + self.col_from_visual(line, want).clamp(rs, last)
    }

    /// Déplacement vertical par rangées affichées (retour à la ligne actif).
    fn vertical_wrapped(&self, s: Selection, delta: isize) -> (usize, Option<usize>) {
        let (line, k) = self.vrow_of(s.head);
        let goal = s.goal.unwrap_or_else(|| self.screen_col(s.head));
        let target = (self.line_to_vrow(line) + k) as isize + delta;
        if target < 0 {
            return (0, Some(goal));
        }
        if target as usize >= self.visible_vrows() {
            return (self.rope.len_chars(), Some(goal));
        }
        let (tl, tk) = self.vrow_to_line(target as usize);
        (self.pos_in_row(tl, tk, goal), Some(goal))
    }

    /// Début et fin de la rangée affichée d'une position (fin : avant la coupure).
    fn row_bounds(&self, pos: usize) -> (usize, usize) {
        let (line, col) = self.line_col(pos);
        let len = self.line_len(line);
        let b = self.wrap_breaks(line);
        let k = b.row_of(col);
        let end = if k + 1 < b.rows() { b.row_end(k, len) - 1 } else { len };
        (self.line_start(line) + b.row_start(k), self.line_start(line) + end)
    }

    /// Déplie les régions où un curseur se retrouve caché (recherche, aller à, annulation…).
    pub fn reveal_cursors(&mut self) {
        if self.folds.is_empty() {
            return;
        }
        let lines: Vec<usize> = self.sels.iter().map(|s| self.line_of(s.head)).collect();
        self.folds.retain(|&(a, b)| !lines.iter().any(|&l| l > a && l <= b));
    }

    /// Une région repliée compte comme un tout : la fin de sa ligne d'ouverture (juste avant le
    /// résumé « …} ») vaut, en fin de sélection, la fin de la région. Renvoie cette fin, si `pos`
    /// est la fin d'une ligne repliée.
    fn fold_end_at(&self, pos: usize) -> Option<usize> {
        if self.folds.is_empty() {
            return None;
        }
        let line = self.line_of(pos);
        let &(_, b) = self.folds.iter().find(|&&(a, _)| a == line)?;
        (pos == self.line_end(line)).then(|| self.line_end(b))
    }

    /// La plage d'une sélection, une région repliée comprise en entier quand la sélection
    /// s'arrête au bout de sa ligne d'ouverture : ce qu'on voit sélectionné (la ligne jusqu'au
    /// résumé) est ce qui est copié, supprimé ou remplacé, comme si le bloc était déplié.
    pub fn sel_range(&self, s: &Selection) -> Range<usize> {
        let r = s.range();
        match (r.start < r.end).then(|| self.fold_end_at(r.end)).flatten() {
            Some(end) => r.start..end,
            None => r,
        }
    }

    /// Avant une modification : les sélections qui s'arrêtent au bout d'une ligne repliée
    /// s'étendent à toute la région (voir [`Self::sel_range`]).
    fn absorb_folds(&mut self) {
        if self.folds.is_empty() {
            return;
        }
        for i in 0..self.sels.len() {
            let s = self.sels[i];
            let r = self.sel_range(&s);
            if r != s.range() {
                if s.head == s.end() {
                    self.sels[i].head = r.end;
                } else {
                    self.sels[i].anchor = r.end;
                }
            }
        }
    }

    /// Les lignes `lines` étendues aux régions repliées qu'elles ouvrent ou qui les contiennent :
    /// une ligne repliée emporte son bloc (copie, suppression, déplacement de lignes…).
    fn with_folds(&self, lines: Range<usize>) -> Range<usize> {
        let (mut a, mut b) = (lines.start, lines.end);
        for &(fa, fb) in &self.folds {
            if fa < b && fb >= a {
                a = a.min(fa);
                b = b.max(fb + 1);
            }
        }
        a..b.min(self.len_lines())
    }

    /// Texte résumé d'une région repliée : « … » suivi de la ligne de fermeture si c'est
    /// une fermeture (« } », « ]); »…).
    pub fn fold_placeholder(&self, end: usize) -> String {
        let last = self.line_text(end);
        let t = last.trim();
        if t.starts_with(['}', ']', ')']) || t.starts_with("*/") || t.starts_with("</") { format!("…{t}") } else { "…".to_string() }
    }

    /// Erreurs de syntaxe de l'arbre, en positions (caractères).
    /// L'arbre de syntaxe à jour (copie bon marché, pour l'analyser sur un autre fil).
    pub fn tree(&self) -> Option<tree_sitter::Tree> {
        self.syntax.as_ref()?.tree().cloned()
    }

    pub fn syntax_errors(&self) -> Vec<(Range<usize>, String)> {
        // SQL : vérifié par instruction comme le SQL des chaînes (tenet-sql), la grammaire
        // Tree-sitter ne connaissant pas assez les dialectes courants (MySQL…) pour en juger.
        if self.simplified.is_some() || self.language == Language::Sql || self.path.as_deref().is_some_and(Language::syntax_unchecked) {
            return Vec::new();
        }
        let Some(syntax) = self.syntax.as_ref() else {
            return Vec::new();
        };
        // Gros fichier : celles du parcours du fichier entier (la fenêtre a des blocs coupés à
        // ses bords, qui ne sont pas des erreurs).
        let errors = match (syntax.covered(), syntax.tree()) {
            (Some(_), _) => syntax.whole().map(|w| w.errors.clone()).unwrap_or_default(),
            (None, Some(tree)) => crate::fold::syntax_errors(tree, self.language, &self.rope, 200),
            (None, None) => return Vec::new(),
        };
        errors
            .into_iter()
            .map(|(r, m)| {
                let a = self.rope.byte_to_char(r.start.min(self.rope.len_bytes()));
                let b = self.rope.byte_to_char(r.end.min(self.rope.len_bytes()));
                (a..b.max(a + 1).min(self.rope.len_chars().max(a)), m)
            })
            .collect()
    }

    /// Toutes les occurrences d'une expression régulière, en positions (caractères).
    pub fn find_all(&self, re: &regex::Regex, limit: usize) -> Vec<Range<usize>> {
        // Le texte d'un seul tenant (l'expression ne cherche pas à cheval sur les morceaux de la
        // corde), copié dans une mémoire gardée d'une recherche à l'autre : une copie neuve de
        // plusieurs Mo coûtait surtout ses défauts de page (2 ms pour 8 Mo, à chaque lettre de
        // la recherche).
        thread_local! {
            static FLAT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        FLAT.with(|flat| {
            let mut text = flat.borrow_mut();
            text.clear();
            text.reserve(self.rope.len_bytes());
            for chunk in self.rope.chunks() {
                text.push_str(chunk);
            }
            let out = Self::find_in(&text, re, limit);
            // Un petit texte ensuite : la grande mémoire n'est pas gardée pour rien.
            if text.capacity() > 4 * text.len().max(1 << 20) {
                *text = String::new();
            }
            out
        })
    }

    fn find_in(text: &str, re: &regex::Regex, limit: usize) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut last_byte = 0;
        let mut last_char = 0;
        for m in re.find_iter(text) {
            if m.start() == m.end() {
                continue;
            }
            // Conversion octets → caractères incrémentale (les occurrences sont dans l'ordre).
            last_char += text[last_byte..m.start()].chars().count();
            last_byte = m.start();
            let len = m.as_str().chars().count();
            out.push(last_char..last_char + len);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Les requêtes SQL des chaînes : contenu (octets) et zones interpolées.
    pub fn sql_strings(&self) -> Vec<crate::syntax::SqlString> {
        self.syntax.as_ref().map(|s| s.sql_strings(&self.rope)).unwrap_or_default()
    }

    /// Un tableau texte (CSV, TSV) ouvert dans l'éditeur : son séparateur, pour colorer chaque
    /// colonne de sa couleur (lu sur les premiers caractères de la première ligne).
    pub fn table_delimiter(&self) -> Option<u8> {
        if self.language != Language::Plain {
            return None;
        }
        crate::simple::table_delimiter(self.path.as_deref()?, || self.line_slice(0, 0..4096))
    }

    pub fn highlight_lines(&self, lines: Range<usize>) -> Vec<Vec<(usize, usize, Highlight)>> {
        let simple = |lines: Range<usize>| -> Vec<Vec<(usize, usize, Highlight)>> {
            let end = lines.end.min(self.len_lines());
            let delim = self.table_delimiter();
            (lines.start..end.max(lines.start))
                .map(|l| match delim {
                    Some(d) => crate::simple::rainbow_line(&self.line_text(l), d),
                    None => crate::simple::highlight_line(self.language, &self.line_text(l)),
                })
                .collect()
        };
        match &self.syntax {
            // Gros fichier : les lignes hors de la fenêtre (la vue vient d'y sauter, la nouvelle
            // fenêtre s'analyse ailleurs) ont les couleurs du coloriage simple en attendant.
            Some(s) if s.covered().is_some() => {
                let end = lines.end.min(self.len_lines());
                let cover = self.covered_lines();
                let (a, b) = (lines.start.clamp(cover.start, cover.end.max(cover.start)), end.clamp(cover.start, cover.end.max(cover.start)));
                if a >= b {
                    return simple(lines);
                }
                let mut out = simple(lines.start..a);
                out.extend(s.highlight_lines(&self.rope, a..b));
                out.extend(simple(b..end));
                out
            }
            Some(s) => s.highlight_lines(&self.rope, lines.clone()),
            None => simple(lines),
        }
    }

    /// Rainbow brackets sur les tranches de `lines` données par [`Self::highlight_lines`] (voir
    /// `Syntax::rainbow_brackets`) ; sans arbre (coloriage simple), rien ne change.
    pub fn rainbow_brackets(&self, lines: Range<usize>, spans: &mut [Vec<(usize, usize, Highlight)>]) {
        if let Some(s) = &self.syntax {
            s.rainbow_brackets(&self.rope, lines, spans);
        }
    }

    /// Gros fichier : les lignes entières que couvre l'arbre de la fenêtre (voir `window`).
    fn covered_lines(&self) -> Range<usize> {
        match self.syntax.as_ref().and_then(|s| s.covered()) {
            Some(r) if !r.is_empty() => {
                let first = self.rope.byte_to_line(r.start);
                // Le corps finit au début d'une ligne (ou à la fin du texte), exclue.
                let last = if r.end >= self.rope.len_bytes() { self.len_lines() } else { self.rope.byte_to_line(r.end) };
                first..last
            }
            Some(_) => 0..0,
            None => 0..self.len_lines(),
        }
    }

    /// Gros fichier : le texte (octets) que couvre l'arbre de la fenêtre ; None : l'arbre
    /// couvre tout le texte.
    pub fn syntax_covered(&self) -> Option<Range<usize>> {
        self.syntax.as_ref()?.covered()
    }

    /// Les lignes que montre l'éditeur : pour un gros fichier, la fenêtre de l'arbre les suit
    /// (refaite sur un autre fil, voir `poll_syntax`). Sans effet sur un fichier ordinaire.
    pub fn set_view_lines(&mut self, lines: Range<usize>) {
        if self.syntax.as_ref().is_some_and(|s| s.covered().is_some()) {
            self.view_lines = lines.clone();
            let n = self.len_lines();
            let a = self.rope.line_to_byte(lines.start.min(n));
            let b = self.rope.line_to_byte(lines.end.min(n));
            if let Some(s) = &mut self.syntax {
                s.set_view(a..b.max(a));
            }
        }
    }

    /// L'onglet du document est-il affiché ? À dire à chaque image pour chaque onglet : un
    /// fichier de plus de `window::PARK_BYTES` caché depuis `window::PARK_AFTER` est rangé en
    /// fenêtre (son arbre complet, 45 Mo par Mo de PHP, est libéré) ; affiché de nouveau, son
    /// arbre complet se refait sur un autre fil (`poll_syntax`, que `syntax_pending` demande).
    /// Rend le temps qui reste avant de ranger un document caché, s'il doit l'être (l'image qui
    /// le fera est à demander).
    pub fn set_shown(&mut self, shown: bool) -> Option<std::time::Duration> {
        self.set_shown_after(shown, crate::window::PARK_AFTER)
    }

    /// [`Self::set_shown`], rangé après `after` (bancs d'essai et tests : tout de suite).
    pub fn set_shown_after(&mut self, shown: bool, after: std::time::Duration) -> Option<std::time::Duration> {
        // Mode simplifié : l'arbre ne sert qu'aux couleurs des morceaux affichés.
        if self.simplified.is_some() {
            return None;
        }
        // La fenêtre d'un document rangé : autour du curseur (l'éditeur la déplacera vers la
        // vue quand il sera de nouveau affiché).
        let line = self.rope.char_to_line(self.sels.get(self.primary).map_or(0, |s| s.head).min(self.rope.len_chars()));
        let n = self.len_lines();
        let view = self.rope.line_to_byte(line.saturating_sub(40).min(n))..self.rope.line_to_byte((line + 40).min(n));
        let syntax = self.syntax.as_mut()?;
        let left = syntax.set_shown(shown, &self.rope, view, after);
        // Rangé : ce que gardent les analyses d'une version à l'autre tient l'arbre complet en
        // vie (et une copie du texte) ; oublié, il sera refait à la première analyse.
        // (Une analyse en cours sur un autre fil le tient : ce sera à une image suivante.)
        if !shown && self.windowed() {
            self.outline_reuse = None;
            if let Ok(mut reuse) = self.local_reuse.try_lock() {
                *reuse = Default::default();
            }
        }
        left
    }

    /// Gros fichier (voir `window`) : la structure, les erreurs et les fins de blocs viennent
    /// d'un parcours du fichier entier, fait morceau par morceau sur un autre fil.
    pub fn windowed(&self) -> bool {
        self.syntax.as_ref().is_some_and(|s| s.covered().is_some())
    }

    /// Gros fichier PHP : les classes et fonctions que déclare le fichier entier (la fenêtre
    /// n'en voit qu'une partie), pour les inspections. None : à lire dans l'arbre.
    pub fn php_decls(&self) -> Option<&crate::phpcheck::Decls> {
        self.syntax.as_ref()?.whole()?.php.as_ref()
    }

    /// Gros fichier : le dernier parcours du fichier entier, partagé (pour un autre fil).
    pub fn whole_scan(&self) -> Option<std::sync::Arc<crate::window::Whole>> {
        self.syntax.as_ref()?.whole_shared()
    }

    /// Coloration d'une partie d'une ligne (colonnes `cols`) : pour les lignes très longues,
    /// seule la partie visible. Tranches en colonnes de la ligne.
    pub fn highlight_cols(&self, line: usize, cols: Range<usize>) -> Vec<(usize, usize, Highlight)> {
        match &self.syntax {
            Some(s) if self.covered_lines().contains(&line) => s.highlight_cols(&self.rope, line, cols),
            // Hors de la fenêtre d'un gros fichier : le coloriage simple, comme sans analyse.
            _ => match self.table_delimiter() {
                // Les colonnes se comptent depuis le début de la ligne : lue jusqu'à la fin de la
                // partie visible, ses tranches coupées à elle.
                Some(d) => crate::simple::rainbow_line(&self.line_slice(line, 0..cols.end), d)
                    .into_iter()
                    .filter(|&(_, b, _)| b > cols.start)
                    .map(|(a, b, h)| (a.max(cols.start), b.min(cols.end), h))
                    .collect(),
                None => {
                    let text = self.line_slice(line, cols.clone());
                    crate::simple::highlight_line(self.language, &text).into_iter().map(|(a, b, h)| (a + cols.start, b + cols.start, h)).collect()
                }
            },
        }
    }

    /// Le texte des colonnes `cols` d'une ligne (bornées à la ligne), sans copier le reste de
    /// la ligne.
    pub fn line_slice(&self, line: usize, cols: Range<usize>) -> Cow<'_, str> {
        if line >= self.rope.len_lines() {
            return Cow::Borrowed("");
        }
        let (start, len) = (self.line_start(line), self.line_len(line));
        let b = cols.end.min(len);
        let a = cols.start.min(b);
        Cow::from(self.rope.slice(start + a..start + b))
    }

    /// L'aperçu déjà calculé pour cette version, sans le recalculer.
    pub fn outline_cached(&self) -> Option<&[OutlineItem]> {
        if self.windowed() {
            return self.syntax.as_ref()?.whole().map(|w| w.outline.as_slice());
        }
        self.outline.as_ref().filter(|(v, _)| *v == self.version).map(|(_, o)| o.as_slice())
    }

    /// La structure. Pour un gros fichier (ASYNC_OUTLINE_BYTES), elle se recalcule sur un autre
    /// fil : en attendant, celle d'une version précédente (vide au tout début) ; voir
    /// `outline_pending` et `outline_stamp`. `outline_sync` l'attend.
    pub fn outline(&mut self) -> &[OutlineItem] {
        // Mode simplifié : pas de structure (ni séparateurs, ni fil d'Ariane, ni compteurs).
        if self.simplified.is_some() {
            return &[];
        }
        if self.windowed() {
            return self.whole_outline();
        }
        let stale = self.outline.as_ref().is_none_or(|(v, _)| *v != self.version);
        if stale {
            if self.outline_heavy() && self.syntax.is_some() {
                self.poll_outline();
            } else {
                self.outline_job = None;
                let items = self.syntax.as_ref().map(|s| outline::outline_reusing(s, &self.rope, &mut self.outline_reuse)).unwrap_or_default();
                self.outline = Some((self.version, items));
                self.outline_stamp += 1;
            }
        }
        self.outline.as_ref().map_or(&[], |o| o.1.as_slice())
    }

    /// Gros fichier : reprend l'arbre analysé sur un autre fil après des modifications (voir
    /// syntax::ASYNC_REPARSE_BYTES). true : l'arbre a changé, la version avance (tout ce qui en
    /// dépend se recalcule) ; un document enregistré le reste.
    pub fn poll_syntax(&mut self) -> bool {
        let Some(s) = &mut self.syntax else { return false };
        let whole = |s: &Syntax| s.whole().map(|w| w as *const _ as usize);
        let before = whole(s);
        if !s.poll(&self.rope) {
            return false;
        }
        // Gros fichier : le parcours du fichier entier a apporté une nouvelle structure (la
        // fenêtre qui suit la vue, elle, n'y change rien : séparateurs et compteurs restent).
        if whole(s) != before {
            self.outline_stamp += 1;
        }
        let clean = !self.is_dirty();
        self.bump_version();
        self.syntax_bumps += 1;
        if clean {
            self.mark_saved();
        }
        true
    }

    /// Une analyse se fait sur un autre fil : `poll_syntax` à rappeler bientôt.
    pub fn syntax_pending(&self) -> bool {
        self.syntax.as_ref().is_some_and(|s| s.pending())
    }

    /// La structure coûte trop pour la frappe : un gros fichier, ou des milliers de
    /// déclarations (16 000 petites fonctions tiennent en 120 Ko).
    pub fn outline_heavy(&self) -> bool {
        self.windowed()
            || self.rope.len_bytes() > ASYNC_OUTLINE_BYTES
            || self.outline.as_ref().is_some_and(|o| o.1.len() > ASYNC_OUTLINE_ITEMS)
            || self.tree().is_some_and(|t| t.root_node().child_count() as usize > ASYNC_OUTLINE_ITEMS)
    }

    /// La structure de cette version, calculée ici même pour un gros fichier (actions).
    pub fn outline_sync(&mut self) -> &[OutlineItem] {
        if self.simplified.is_some() {
            return &[];
        }
        // Gros fichier : le dernier parcours, même s'il date de quelques modifications (en
        // refaire un ici figerait l'interface des secondes).
        if self.windowed() {
            return self.whole_outline();
        }
        if self.outline.as_ref().is_none_or(|(v, _)| *v != self.version) {
            self.outline_job = None;
            let items = self.syntax.as_ref().map(|s| outline::outline_reusing(s, &self.rope, &mut self.outline_reuse)).unwrap_or_default();
            self.outline = Some((self.version, items));
            self.outline_stamp += 1;
        }
        self.outline.as_ref().map_or(&[], |o| o.1.as_slice())
    }

    /// Une structure se calcule sur un autre fil (gros fichier) : à redemander bientôt.
    pub fn outline_pending(&self) -> bool {
        self.outline_job.is_some() || self.syntax.as_ref().is_some_and(|s| s.scanning())
    }

    /// Change quand la structure peut avoir changé : la version du texte, ou pour un gros
    /// fichier le parcours du fichier entier (la fenêtre qui suit la vue fait avancer la version
    /// sans rien y changer). Clé des caches tirés de la structure (marques d'héritage, compteurs
    /// d'usages, séparateurs).
    pub fn outline_key(&self) -> u64 {
        if self.windowed() { self.outline_stamp | 1 << 63 } else { self.version }
    }

    /// Gros fichier : les lignes autour de la vue (de 4 000 à 6 000) dont les marques tirées de
    /// la structure (héritage, compteurs d'usages) se calculent ; ses dizaines de milliers de
    /// déclarations coûtaient 15 ms à chaque parcours du fichier entier. Change par sauts de
    /// 2 000 lignes. None : tout le fichier.
    pub fn outline_band(&self) -> Option<Range<usize>> {
        const STEP: usize = 2000;
        let v = &self.view_lines;
        self.windowed().then(|| (v.start / STEP).saturating_sub(1) * STEP..(v.end / STEP + 2) * STEP)
    }

    /// Gros fichier : la structure du dernier parcours du fichier entier (vide avant le premier).
    fn whole_outline(&self) -> &[OutlineItem] {
        self.syntax.as_ref().and_then(|s| s.whole()).map_or(&[], |w| w.outline.as_slice())
    }

    /// Change à chaque nouvelle structure (calculée ici ou arrivée d'un autre fil).
    pub fn outline_stamp(&self) -> u64 {
        self.outline_stamp
    }

    /// Reprend la structure calculée sur un autre fil, et en lance une pour cette version.
    fn poll_outline(&mut self) {
        if let Some((v, job)) = &self.outline_job {
            let Some((items, reuse)) = job.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
            self.outline = Some((*v, items));
            self.outline_reuse = reuse;
            self.outline_stamp += 1;
            self.outline_job = None;
        }
        if self.outline.as_ref().is_some_and(|(v, _)| *v == self.version) {
            return;
        }
        let Some(s) = &self.syntax else { return };
        let (config, language, tree, rope) = (s.config, s.language, s.tree().cloned(), self.rope.clone());
        let mut reuse = self.outline_reuse.take();
        let job: OutlineJob = Default::default();
        let out = job.clone();
        std::thread::spawn(move || {
            let items = tree.map(|t| outline::outline_parts(config, language, &t, &rope, &mut reuse)).unwrap_or_default();
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some((items, reuse));
        });
        self.outline_job = Some((self.version, job));
    }

    /// L'appel dont les parenthèses entourent la position (en caractères) : nom, receveur,
    /// argument en cours. Fonctionne sur du code incomplet.
    pub fn call_at(&mut self, pos: usize) -> Option<crate::signature::CallSite> {
        let pos = pos.min(self.rope.len_chars());
        let byte = self.rope.char_to_byte(pos);
        let from = self.rope.byte_to_char(byte.saturating_sub(4000));
        let line = self.line_of(pos);
        let class = self.class_at(line);
        let text = self.rope.slice(from..pos).to_string();
        let mut c = crate::signature::call_at(self.language, &text, text.len(), &class)?;
        c.open = self.rope.byte_to_char(self.rope.char_to_byte(from) + c.open);
        Some(c)
    }

    /// Les appels dont les arguments commencent dans ces lignes (positions en caractères).
    pub fn calls_in_lines(&self, lines: Range<usize>) -> Vec<crate::signature::CallArgs> {
        let Some(tree) = self.syntax.as_ref().and_then(|s| s.tree()) else { return Vec::new() };
        let end_line = lines.end.min(self.len_lines());
        if lines.start >= end_line {
            return Vec::new();
        }
        let (a, b) = (self.rope.line_to_byte(lines.start), self.rope.line_to_byte(end_line));
        // Les noms lus dans la corde : copier tout le texte (10 ms pour 10 Mo) à chaque bande
        // d'indications coûtait une image du défilement d'un gros fichier.
        let mut calls = crate::signature::calls_in(self.language, tree.root_node(), &self.rope, a..b);
        for c in &mut calls {
            for arg in &mut c.args {
                arg.0 = self.rope.byte_to_char(arg.0);
            }
        }
        calls
    }

    /// Variables inutilisées, réaffectées, code inatteignable (en caractères), par version.
    pub fn local_marks(&mut self) -> &crate::locals::LocalMarks {
        if self.local_marks.as_ref().is_none_or(|(v, _)| *v != self.version) {
            // Les sous-arbres que la frappe n'a pas touchés (les autres méthodes) gardent leurs
            // marques de la version précédente : seule la portée modifiée est refaite.
            let marks = match self.tree() {
                Some(tree) => {
                    let src = self.rope.to_string();
                    let mut reuse = self.local_reuse.lock().unwrap_or_else(|e| e.into_inner());
                    let m = crate::locals::analyze_reusing(self.language, &tree, src.as_bytes(), &mut reuse);
                    marks_in_chars(&self.rope, m)
                }
                None => Default::default(),
            };
            self.local_marks = Some((self.version, marks));
        }
        &self.local_marks.as_ref().unwrap().1
    }

    /// Le texte et l'arbre de cette version, à analyser sur un autre fil (copie bon marché :
    /// la corde et l'arbre sont partagés).
    pub fn snapshot(&self) -> Snapshot {
        Snapshot { rope: self.rope.clone(), tree: self.tree(), language: self.language, version: self.version, local_reuse: self.local_reuse.clone() }
    }

    /// La classe qui contient une ligne (la plus interne), ou "".
    pub fn class_at(&mut self, line: usize) -> String {
        self.outline().iter().filter(|i| i.kind == ItemKind::Class && i.top_line <= line && line <= i.end_line).max_by_key(|i| i.top_line).map(|i| i.name.clone()).unwrap_or_default()
    }

    /// Ce que désigne la position, pour la documentation rapide et le survol.
    pub fn doc_target(&self, pos: usize) -> Option<crate::signature::DocTarget> {
        let tree = self.syntax.as_ref()?.tree()?;
        let src = self.rope.to_string();
        let byte = self.rope.char_to_byte(pos.min(self.rope.len_chars()));
        crate::signature::doc_target(self.language, tree.root_node(), src.as_bytes(), byte)
    }

    /// Les signatures du fichier tel qu'il est (modifications non enregistrées comprises).
    pub fn signatures(&self) -> Vec<crate::signature::Signature> {
        match &self.syntax {
            Some(_) if self.simplified.is_some() => Vec::new(),
            Some(s) => crate::signature::signatures(s, &self.rope, self.language),
            None => Vec::new(),
        }
    }

    /// La méthode ou fonction la plus interne qui contient `line` : (première ligne, commentaire
    /// de doc compris, dernière ligne).
    pub fn member_at(&mut self, line: usize) -> Option<(usize, usize)> {
        self.outline().iter().filter(|i| i.kind != ItemKind::Class && i.top_line <= line && line <= i.end_line).max_by_key(|i| i.top_line).map(|i| (i.top_line, i.end_line))
    }

    /// Lignes qui reçoivent un séparateur : au-dessus de chaque méthode ou fonction, sauf la
    /// première d'un bloc (juste après l'accolade ou les deux-points qui l'ouvrent).
    pub fn separator_lines(&mut self) -> Vec<usize> {
        self.separator_lines_in(0..usize::MAX)
    }

    /// [`Self::separator_lines`] parmi `lines` seulement : un gros fichier a des dizaines de
    /// milliers de déclarations, dont la vue ne montre que quelques-unes (le texte au-dessus de
    /// chacune coûtait 30 ms pour 40 000).
    pub fn separator_lines_in(&mut self, lines: Range<usize>) -> Vec<usize> {
        let mut tops: Vec<usize> = self.outline().iter().filter(|i| i.kind != ItemKind::Class && lines.contains(&i.top_line)).map(|i| i.top_line).collect();
        // Plusieurs déclarations sur une ligne (minifié) : la ligne une fois.
        tops.sort_unstable();
        tops.dedup();
        tops.into_iter()
            .filter(|&top| {
                let mut l = top;
                while l > 0 {
                    l -= 1;
                    // Sans copier la ligne (un minifié en a de plusieurs Mo) : son premier et
                    // son dernier caractère non blancs.
                    let line = self.rope.line(l);
                    let Some(first) = line.chars().position(|c| !c.is_whitespace()) else { continue };
                    let mut back = line.chars_at(line.len_chars());
                    let last = std::iter::from_fn(|| back.prev()).find(|c| !c.is_whitespace());
                    let php = line.slice(first..(first + 5).min(line.len_chars())) == "<?php";
                    return !(matches!(last, Some('{' | ':')) || php);
                }
                false
            })
            .collect()
    }

    // ---------------------------------------------------------------- modifications

    fn point_at_char(&self, pos: usize) -> Point {
        let line = self.rope.char_to_line(pos);
        let col_bytes = self.rope.char_to_byte(pos) - self.rope.line_to_byte(line);
        Point::new(line, col_bytes)
    }

    /// Le remplacement de `range` par `text` laisse-t-il le nombre de lignes et l'indentation de
    /// chacune ? Oui s'il ne touche à aucun saut de ligne et qu'un caractère autre qu'une
    /// espace ou une tabulation le précède sur sa ligne (la frappe dans le code, presque
    /// toujours).
    fn keeps_indents(&self, range: Range<usize>, text: &str) -> bool {
        // Les fins de ligne que la corde reconnaît.
        let breaks = |c: char| matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let n = self.rope.len_chars();
        let (start, end) = (range.start.min(n), range.end.min(n));
        if text.chars().any(breaks) || self.rope.slice(start..end).chars().any(breaks) {
            return false;
        }
        let line_start = self.rope.line_to_char(self.rope.char_to_line(start));
        self.rope.slice(line_start..start).chars().any(|c| c != ' ' && c != '\t')
    }

    /// Aucune modification depuis la version `v` n'a changé le nombre de lignes ni
    /// l'indentation d'une ligne : ce qui ne dépend que d'elles (le bloc du curseur) reste vrai.
    pub fn indents_same_since(&self, v: u64) -> bool {
        v == self.version || (self.same_indents.1 == self.version && self.same_indents.0 <= v && v < self.version)
    }

    /// Applique des remplacements (plages en caractères du texte actuel, triées, disjointes).
    /// Les sélections sont reportées : une position dans une plage remplacée passe après le
    /// nouveau texte. Renvoie la table de report, pour qui veut placer les curseurs autrement.
    pub fn apply(&mut self, mut edits: Vec<(Range<usize>, String)>, kind: Kind) -> Vec<(Range<usize>, usize)> {
        edits.retain(|(r, s)| !(r.is_empty() && s.is_empty()));
        if edits.is_empty() {
            return Vec::new();
        }
        let started = Instant::now();
        edits.sort_by_key(|(r, _)| r.start);
        let same_indents = edits.iter().all(|(r, t)| self.keeps_indents(r.clone(), t));
        let before = self.sels.clone();
        if !self.folds.is_empty() {
            let line_edits: Vec<(usize, usize, isize)> = edits
                .iter()
                .map(|(r, t)| {
                    let (a, b) = (self.line_of(r.start.min(self.rope.len_chars())), self.line_of(r.end.min(self.rope.len_chars())));
                    (a, b, t.matches('\n').count() as isize - (b - a) as isize)
                })
                .collect();
            self.shift_folds(&line_edits);
        }
        let mut changes = Vec::with_capacity(edits.len());
        // De la fin vers le début : les positions des plages précédentes restent valables.
        for (range, text) in edits.iter().rev() {
            let (start, end) = (range.start.min(self.rope.len_chars()), range.end.min(self.rope.len_chars()));
            let start_byte = self.rope.char_to_byte(start);
            let old_end_byte = self.rope.char_to_byte(end);
            let start_position = self.point_at_char(start);
            let old_end_position = self.point_at_char(end);
            let old: String = self.rope.slice(start..end).into();
            let lines_before = self.wraps_any().then(|| (self.line_of(start), self.line_of(end)));
            self.rope.remove(start..end);
            self.rope.insert(start, text);
            let new_end = start + text.chars().count();
            if let Some((a, b)) = lines_before {
                let last = self.rope.char_to_line(new_end);
                for w in self.wraps_mut() {
                    w.replace_lines(a, b, last);
                }
            }
            self.map_tracked(start, end, new_end);
            let edit = InputEdit { start_byte, old_end_byte, new_end_byte: start_byte + text.len(), start_position, old_end_position, new_end_position: self.point_at_char(new_end) };
            if let Some(s) = &mut self.syntax {
                s.edit(&edit);
            }
            changes.push(Change { start, old, new: text.clone() });
        }
        // Report des sélections.
        let mapping: Vec<(Range<usize>, usize)> = edits.iter().map(|(r, s)| (r.clone(), s.chars().count())).collect();
        // Des milliers de curseurs (toutes les occurrences d'un mot) : chaque report en
        // O(log n) plutôt qu'un parcours des modifications par sélection (quadratique : une
        // frappe sur 100 000 occurrences prenait des minutes).
        let fast = Mapper::new(&mapping);
        for s in &mut self.sels {
            // Une sélection remplacée par le texte saisi devient un curseur après ce texte.
            let range = s.range();
            let from = edits.partition_point(|(r, _)| r.start < range.start);
            if !s.is_empty() && edits[from..].iter().take_while(|(r, _)| r.start == range.start).any(|(r, _)| *r == range) {
                s.anchor = fast.map(&mapping, s.end());
                s.head = s.anchor;
            } else {
                s.anchor = fast.map(&mapping, s.anchor);
                s.head = fast.map(&mapping, s.head);
            }
            s.goal = None;
        }
        self.primary = selection::normalize(&mut self.sels, self.primary);
        // Les autres vues : leurs curseurs restent devant un texte inséré à leur place.
        for (_, v) in &mut self.views {
            for s in &mut v.sels {
                s.anchor = map_pos_before(&mapping, s.anchor);
                s.head = map_pos_before(&mapping, s.head);
                s.goal = None;
            }
            v.primary = selection::normalize(&mut v.sels, v.primary);
        }
        let rope = &self.rope;
        for w in self.wrap.iter_mut().chain(self.views.iter_mut().filter_map(|v| v.1.wrap.as_mut())) {
            w.refresh(rope);
        }
        if let Some(s) = &mut self.syntax {
            s.reparse(&self.rope);
        }
        self.bump_version();
        if same_indents {
            // La suite continue si la version précédente en faisait partie.
            if self.same_indents.1 != self.version - 1 {
                self.same_indents.0 = self.version - 1;
            }
            self.same_indents.1 = self.version;
        }
        self.history.record(changes, before, self.sels.clone(), kind);
        self.last_edit_us = started.elapsed().as_micros() as u64;
        mapping
    }

    fn replay(&mut self, changes: &[Change], inverse: bool) {
        let started = Instant::now();
        let list: Vec<&Change> = if inverse { changes.iter().rev().collect() } else { changes.iter().collect() };
        for c in list {
            let (remove, insert) = if inverse { (&c.new, &c.old) } else { (&c.old, &c.new) };
            let start = c.start.min(self.rope.len_chars());
            let end = (start + remove.chars().count()).min(self.rope.len_chars());
            let start_byte = self.rope.char_to_byte(start);
            let old_end_byte = self.rope.char_to_byte(end);
            let start_position = self.point_at_char(start);
            let old_end_position = self.point_at_char(end);
            if !self.folds.is_empty() {
                let (la, lb) = (self.line_of(start), self.line_of(end));
                self.shift_folds(&[(la, lb, insert.matches('\n').count() as isize - (lb - la) as isize)]);
            }
            let lines_before = self.wraps_any().then(|| (self.line_of(start), self.line_of(end)));
            self.rope.remove(start..end);
            self.rope.insert(start, insert);
            self.map_tracked(start, end, start + insert.chars().count());
            if !self.views.is_empty() {
                let mapping = [(start..end, insert.chars().count())];
                for (_, v) in &mut self.views {
                    for s in &mut v.sels {
                        s.anchor = map_pos_before(&mapping, s.anchor);
                        s.head = map_pos_before(&mapping, s.head);
                    }
                }
            }
            if let Some((a, b)) = lines_before {
                let last = self.rope.char_to_line(start + insert.chars().count());
                for w in self.wraps_mut() {
                    w.replace_lines(a, b, last);
                }
            }
            let edit =
                InputEdit { start_byte, old_end_byte, new_end_byte: start_byte + insert.len(), start_position, old_end_position, new_end_position: self.point_at_char(start + insert.chars().count()) };
            if let Some(s) = &mut self.syntax {
                s.edit(&edit);
            }
        }
        let rope = &self.rope;
        for w in self.wrap.iter_mut().chain(self.views.iter_mut().filter_map(|v| v.1.wrap.as_mut())) {
            w.refresh(rope);
        }
        if let Some(s) = &mut self.syntax {
            s.reparse(&self.rope);
        }
        self.bump_version();
        self.last_edit_us = started.elapsed().as_micros() as u64;
    }

    pub fn undo(&mut self) -> bool {
        let Some(t) = self.history.pop_undo() else {
            return false;
        };
        self.replay(&t.changes, true);
        self.sels = t.before;
        self.clamp_sels();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(t) = self.history.pop_redo() else {
            return false;
        };
        self.replay(&t.changes, false);
        self.sels = t.after;
        self.clamp_sels();
        true
    }

    fn clamp_sels(&mut self) {
        let len = self.rope.len_chars();
        for s in &mut self.sels {
            s.anchor = s.anchor.min(len);
            s.head = s.head.min(len);
        }
        self.primary = selection::normalize(&mut self.sels, self.primary);
    }

    /// Reporte les plages suivies après le remplacement de `start..end` par un texte qui finit
    /// à `new_end`.
    fn map_tracked(&mut self, start: usize, end: usize, new_end: usize) {
        if let Some(p) = self.pin.filter(|&p| start <= p) {
            self.pin = Some(if end <= p { p - end + new_end } else { start });
        }
        if self.tracked.is_empty() {
            return;
        }
        let delta = new_end as isize - end as isize;
        let shift = |p: usize| (p as isize + delta).max(start as isize) as usize;
        for r in &mut self.tracked {
            if end < r.start || (end == r.start && start < r.start) {
                // Avant la plage.
                *r = shift(r.start)..shift(r.end);
            } else if start > r.end {
                // Après : rien.
            } else if start >= r.start && end <= r.end {
                // Dedans, ou à un bord : la plage suit le texte.
                r.end = (r.end as isize + delta) as usize;
            } else {
                // À cheval : la plage est ramenée à ce qui reste.
                let s = if start < r.start { new_end } else { r.start };
                let e = if end > r.end { new_end.max(s) } else { shift(r.end) };
                *r = s..e.max(s);
            }
        }
    }

    /// Coupe le regroupement des frappes (le curseur a bougé, le fichier a été enregistré…).
    pub fn seal_history(&mut self) {
        self.history.seal();
    }

    // ---------------------------------------------------------------- saisie

    /// Saisie d'un texte à chaque sélection. Un retour à la ligne reprend l'indentation, et
    /// l'augmente après une ligne qui ouvre un bloc ; entre deux accolades, il ouvre le bloc.
    pub fn type_text(&mut self, text: &str) {
        self.absorb_folds();
        if text.is_empty() {
            return;
        }
        // Fermant tapé devant le même fermant : on passe par-dessus.
        if text.chars().count() == 1 {
            let c = text.chars().next().unwrap();
            if matches!(c, ')' | ']' | '}' | '"' | '\'') && self.sels.iter().all(|s| s.is_empty() && self.char_at(s.head) == Some(c)) {
                self.move_sels(Move::Right, false);
                return;
            }
        }
        if text == "\n" {
            return self.newline();
        }
        if self.surround && self.sels.iter().all(|s| !s.is_empty()) && self.surround_selection(text) {
            return;
        }
        // Ouvrant tapé : le fermant aussi, mais seulement quand c'est sûr (voir auto_close).
        if let Some(close) = self.auto_close(text) {
            let edits = self.sels.iter().map(|s| (s.range(), format!("{text}{close}"))).collect();
            self.apply(edits, Kind::Typing);
            self.move_sels(Move::Left, false);
            return;
        }
        let edits = self.sels.iter().map(|s| (s.range(), text.to_string())).collect();
        self.apply(edits, Kind::Typing);
    }

    /// Le fermant à ajouter après l'ouvrant `text` (« ( », « [ », « { »), comme IntelliJ, mais
    /// prudemment : à chaque curseur, rien ne suit sinon des espaces ou une ponctuation de
    /// fin (`) ] } ; ,`), aucun fermant de ce type n'est déjà sur la suite de la ligne, et on
    /// n'est ni dans une chaîne ni dans un commentaire.
    fn auto_close(&self, text: &str) -> Option<char> {
        let mut it = text.chars();
        let (Some(open), None) = (it.next(), it.next()) else { return None };
        let close = match open {
            '(' => ')',
            '[' => ']',
            '{' => '}',
            _ => return None,
        };
        if !self.language.is_code() || self.language.is_markup() || self.sels.iter().any(|s| !s.is_empty()) {
            return None;
        }
        let tree = self.syntax.as_ref().and_then(|s| s.tree());
        let safe = |p: usize| {
            let line = self.line_of(p);
            let end = self.line_start(line) + self.line_text(line).trim_end_matches(['\n', '\r']).chars().count();
            let rest: String = self.rope.slice(p..end.max(p)).into();
            if rest.contains(close) {
                return false;
            }
            if !rest.chars().next().is_none_or(|c| c.is_whitespace() || matches!(c, ')' | ']' | '}' | ';' | ',')) {
                return false;
            }
            // Dans une chaîne ou un commentaire : on n'ajoute rien.
            let Some(tree) = tree else { return false };
            let b = self.rope.char_to_byte(p);
            let mut node = tree.root_node().descendant_for_byte_range(b.saturating_sub(1), b);
            while let Some(n) = node {
                let k = n.kind();
                // Un commentaire de ligne finit au bout de la ligne : sa fin en fait partie.
                let inside = n.start_byte() < b && (b < n.end_byte() || k.contains("comment") && b == n.end_byte());
                if (k.contains("string") || k.contains("comment") || k.contains("heredoc") || k.contains("nowdoc") || k == "template_string") && inside {
                    return false;
                }
                node = n.parent();
            }
            true
        };
        self.sels.iter().all(|s| safe(s.head)).then_some(close)
    }

    /// Un guillemet ou une parenthèse tapé sur une sélection l'encadre au lieu de la
    /// remplacer. Une sélection déjà entre guillemets en change ; « { » sur des lignes entières
    /// en fait un bloc indenté. La sélection reste sur le texte encadré.
    fn surround_selection(&mut self, text: &str) -> bool {
        let mut it = text.chars();
        let (Some(c), None) = (it.next(), it.next()) else { return false };
        let markup = matches!(self.language, Language::Html | Language::Markdown);
        let (open, close) = match c {
            '"' | '\'' | '`' => (c, c),
            '(' | ')' => ('(', ')'),
            '[' | ']' => ('[', ']'),
            '{' | '}' => ('{', '}'),
            '<' if markup => ('<', '>'),
            '*' | '_' | '~' if self.language == Language::Markdown => (c, c),
            _ => return false,
        };
        let quote = open == close && matches!(c, '"' | '\'' | '`');
        let mut edits = Vec::new();
        let mut sels = Vec::new(); // (début, longueur) du texte encadré, avant décalage
        for s in &self.sels {
            let (a, b) = (s.start(), s.end());
            let sel: String = self.rope.slice(a..b).into();
            let first = sel.chars().next().unwrap();
            let last = sel.chars().last().unwrap();
            let n = sel.chars().count();
            // Déjà entre guillemets : on change de guillemets (et d'échappements).
            if quote && n >= 2 && first == last && matches!(first, '"' | '\'' | '`') {
                let inner: String = sel.chars().skip(1).take(n - 2).collect();
                let inner = if first == c { inner } else { requote(&inner, first, c) };
                let len = inner.chars().count();
                edits.push((a..b, format!("{c}{inner}{c}")));
                sels.push((a, len + 2, 0));
                continue;
            }
            let (la, lb) = (self.line_of(a), self.line_of(b));
            let whole_lines = lb > la
                && a <= self.line_start(la) + self.indent_of(la).chars().count()
                && (b == self.line_start(lb) || b >= self.line_start(lb) + self.line_text(lb).trim_end_matches(['\n', '\r']).chars().count());
            if open == '{' && whole_lines && !self.language.is_markup() {
                let last_line = if b == self.line_start(lb) { lb - 1 } else { lb };
                let indent = self.indent_of(la);
                let unit = if indent.starts_with('\t') { "\t".to_string() } else { " ".repeat(TAB) };
                let start = self.line_start(la);
                let end = self.line_start(last_line) + self.line_text(last_line).trim_end_matches(['\n', '\r']).chars().count();
                let body: Vec<String> = (la..=last_line)
                    .map(|l| {
                        let t = self.line_text(l);
                        let t = t.trim_end_matches(['\n', '\r']);
                        if t.trim().is_empty() { String::new() } else { format!("{unit}{t}") }
                    })
                    .collect();
                let new = format!("{indent}{{\n{}\n{indent}}}", body.join("\n"));
                let skip = indent.chars().count() + 2;
                let len = new.chars().count() - skip - 1 - indent.chars().count() - 1;
                edits.push((start..end, new));
                sels.push((start, len, skip));
                continue;
            }
            // Guillemets autour d'un texte qui en contient : on échappe ceux qui ne le sont pas.
            let inner = if quote && !sel.contains('\n') && self.language.is_code() { escape_quote(&sel, c) } else { sel.clone() };
            let len = inner.chars().count();
            edits.push((a..b, format!("{open}{inner}{close}")));
            sels.push((a, len, 1));
        }
        // Positions finales : les remplacements précédents décalent les suivants.
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&i| edits[i].0.start);
        let mut delta: isize = 0;
        let mut new_sels = vec![Selection::cursor(0); edits.len()];
        for &i in &order {
            let (start, len, skip) = sels[i];
            let s = (start as isize + delta) as usize + skip;
            new_sels[i] = Selection::new(s, s + len);
            delta += edits[i].1.chars().count() as isize - (edits[i].0.end - edits[i].0.start) as isize;
        }
        self.seal_history();
        self.apply(edits, Kind::Other);
        self.seal_history();
        self.sels = new_sels;
        let primary = self.primary.min(self.sels.len().saturating_sub(1));
        self.primary = selection::normalize(&mut self.sels, primary);
        true
    }

    fn newline(&mut self) {
        let mut edits = Vec::new();
        let mut middles = Vec::new(); // (indice, décalage du curseur dans le texte inséré)
        for (i, s) in self.sels.iter().enumerate() {
            let line = self.line_of(s.start());
            let indent = self.indent_of(line);
            let unit = if indent.starts_with('\t') { "\t".to_string() } else { " ".repeat(TAB) };
            // Seul le dernier caractère non blanc compte : la fin de la ligne suffit.
            let before: String = self.rope.slice(self.line_start(line).max(s.start().saturating_sub(1024))..s.start()).into();
            let opens = self.language.opens_block(before.trim_end());
            let next = self.char_at(s.end());
            let closes = opens && matches!((before.trim_end().chars().last(), next), (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']')));
            let inner = if opens { format!("{indent}{unit}") } else { indent.clone() };
            let text = if closes { format!("\n{inner}\n{indent}") } else { format!("\n{inner}") };
            if closes {
                middles.push((i, 1 + inner.chars().count()));
            }
            edits.push((s.range(), text));
        }
        let starts: Vec<usize> = self.sels.iter().map(|s| s.start()).collect();
        let mapping = self.apply(edits, Kind::Typing);
        if !middles.is_empty() {
            // Le curseur va sur la ligne du milieu, pas après l'accolade fermante.
            for (i, offset) in middles {
                let new_start = map_pos_before(&mapping, starts[i]);
                if let Some(s) = self.sels.get_mut(i) {
                    *s = Selection::cursor(new_start + offset);
                }
            }
            self.primary = selection::normalize(&mut self.sels, self.primary);
        }
    }

    pub fn backspace(&mut self, word: bool) {
        self.absorb_folds();
        let mut edits = Vec::new();
        for s in &self.sels {
            if !s.is_empty() {
                edits.push((s.range(), String::new()));
                continue;
            }
            let p = s.head;
            if p == 0 {
                continue;
            }
            let start = if word {
                self.word_boundary_left(p)
            } else {
                let (line, col) = self.line_col(p);
                let before: String = self.rope.slice(self.line_start(line)..p).into();
                if col > 0 && before.chars().all(|c| c == ' ' || c == '\t') && line > 0 {
                    // Après l'indentation seule : on remonte d'une ligne. Ligne du dessus vide :
                    // elle disparaît (on garde son niveau d'indentation) ; sinon, la ligne
                    // rejoint la fin de celle du dessus.
                    let prev = line - 1;
                    if self.line_text(prev).trim().is_empty() {
                        edits.push((self.line_start(prev)..self.line_start(line), String::new()));
                        continue;
                    }
                    let text = self.line_text(prev);
                    self.line_start(prev) + text.trim_end().chars().count()
                } else if col > 0 && before.chars().all(|c| c == ' ') {
                    // Indentation de la première ligne : retour au cran de tabulation précédent.
                    p - (((col - 1) % TAB) + 1)
                } else if self.char_at(p - 1) == Some('\n') && p >= 2 && self.char_at(p - 2) == Some('\r') {
                    p - 2
                } else {
                    p - 1
                }
            };
            // Entre une paire vide « () », « [] », « {} » : les deux partent ensemble.
            let pair = !word && matches!((self.char_at(p - 1), self.char_at(p)), (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}')));
            if pair && start == p - 1 {
                edits.push((start..p + 1, String::new()));
                continue;
            }
            edits.push((start..p, String::new()));
        }
        dedup_ranges(&mut edits);
        self.apply(edits, Kind::Deleting);
    }

    pub fn delete(&mut self, word: bool) {
        self.absorb_folds();
        let len = self.rope.len_chars();
        let mut edits = Vec::new();
        for s in &self.sels {
            if !s.is_empty() {
                edits.push((s.range(), String::new()));
            } else if s.head < len {
                let end = if word {
                    self.word_boundary_right(s.head)
                } else if self.char_at(s.head) == Some('\r') && self.char_at(s.head + 1) == Some('\n') {
                    s.head + 2
                } else {
                    s.head + 1
                };
                edits.push((s.head..end, String::new()));
            }
        }
        dedup_ranges(&mut edits);
        self.apply(edits, Kind::Deleting);
    }

    // ---------------------------------------------------------------- déplacements

    fn word_boundary_left(&self, pos: usize) -> usize {
        let mut p = pos;
        while p > 0 && class_of(self.rope.char(p - 1)) == CharClass::Space {
            p -= 1;
        }
        if p > 0 {
            let cls = class_of(self.rope.char(p - 1));
            if cls == CharClass::Newline {
                return p - 1;
            }
            while p > 0 && class_of(self.rope.char(p - 1)) == cls {
                p -= 1;
            }
        }
        p
    }

    fn word_boundary_right(&self, pos: usize) -> usize {
        let len = self.rope.len_chars();
        let mut p = pos;
        if p < len && class_of(self.rope.char(p)) == CharClass::Newline {
            return p + 1;
        }
        if p < len {
            let cls = class_of(self.rope.char(p));
            while p < len && class_of(self.rope.char(p)) == cls && cls != CharClass::Newline {
                p += 1;
            }
        }
        while p < len && class_of(self.rope.char(p)) == CharClass::Space {
            p += 1;
        }
        p
    }

    fn target(&self, s: Selection, m: Move, extend: bool) -> (usize, Option<usize>) {
        let len = self.rope.len_chars();
        let p = s.head;
        let vertical = |doc: &Self, delta: isize| {
            let (line, col) = doc.line_col(p);
            let goal = s.goal.unwrap_or_else(|| doc.visual_col(line, col));
            let target = line as isize + delta;
            if target < 0 {
                return (0, Some(goal));
            }
            if target as usize >= doc.len_lines() {
                return (len, Some(goal));
            }
            let t = doc.step_visible(line, delta).min(doc.len_lines() - 1);
            let _ = target;
            (doc.line_start(t) + doc.col_from_visual(t, goal), Some(goal))
        };
        match m {
            Move::Left if !extend && !s.is_empty() => (s.start(), None),
            Move::Right if !extend && !s.is_empty() => (s.end(), None),
            Move::Left => (p.saturating_sub(if p >= 2 && self.char_at(p - 1) == Some('\n') && self.char_at(p - 2) == Some('\r') { 2 } else { 1 }), None),
            Move::Right => ((p + if self.char_at(p) == Some('\r') && self.char_at(p + 1) == Some('\n') { 2 } else { 1 }).min(len), None),
            Move::Up if self.wrap.is_some() => self.vertical_wrapped(s, -1),
            Move::Down if self.wrap.is_some() => self.vertical_wrapped(s, 1),
            Move::PageUp(n) if self.wrap.is_some() => self.vertical_wrapped(s, -(n as isize)),
            Move::PageDown(n) if self.wrap.is_some() => self.vertical_wrapped(s, n as isize),
            Move::Up => vertical(self, -1),
            Move::Down => vertical(self, 1),
            Move::PageUp(n) => vertical(self, -(n as isize)),
            Move::PageDown(n) => vertical(self, n as isize),
            // Rangée coupée : d'abord le début (la fin) de la rangée affichée, puis de la ligne.
            Move::Home if self.wrap.is_some() && self.row_bounds(p).0 != self.line_start(self.line_of(p)) && self.row_bounds(p).0 != p => (self.row_bounds(p).0, None),
            Move::End if self.wrap.is_some() && self.row_bounds(p).1 != p => (self.row_bounds(p).1, None),
            Move::WordLeft => (self.word_boundary_left(p), None),
            Move::WordRight => (self.word_boundary_right(p), None),
            Move::Home => {
                // Début « intelligent » : d'abord après l'indentation, puis colonne 0.
                let (line, col) = self.line_col(p);
                let indent = self.indent_of(line).chars().count();
                (self.line_start(line) + if col == indent { 0 } else { indent }, None)
            }
            Move::End => (self.line_end(self.line_of(p)), None),
            Move::DocStart => (0, None),
            Move::DocEnd => (len, None),
        }
    }

    pub fn move_sels(&mut self, m: Move, extend: bool) {
        for i in 0..self.sels.len() {
            let s = self.sels[i];
            let (head, goal) = self.target(s, m, extend);
            self.sels[i] = Selection { anchor: if extend { s.anchor } else { head }, head, goal };
        }
        self.primary = selection::normalize(&mut self.sels, self.primary);
        self.history.seal();
    }

    pub fn set_cursor(&mut self, pos: usize, extend: bool) {
        let pos = pos.min(self.rope.len_chars());
        let anchor = if extend { self.primary().anchor } else { pos };
        self.sels = vec![Selection::new(anchor, pos)];
        self.primary = 0;
        self.history.seal();
    }

    /// Alt-clic : ajoute un curseur, ou retire celui qui est déjà là.
    pub fn toggle_cursor(&mut self, pos: usize) {
        if self.sels.len() > 1
            && let Some(i) = self.sels.iter().position(|s| s.is_empty() && s.head == pos)
        {
            self.sels.remove(i);
            self.primary = self.primary.min(self.sels.len() - 1);
            return;
        }
        self.sels.push(Selection::cursor(pos));
        self.primary = self.sels.len() - 1;
        self.primary = selection::normalize(&mut self.sels, self.primary);
    }

    /// Ajoute une sélection, qui devient la principale.
    pub fn add_selection(&mut self, range: Range<usize>) {
        self.sels.push(Selection::new(range.start, range.end));
        let last = self.sels.len() - 1;
        self.primary = selection::normalize(&mut self.sels, last);
    }

    /// Nombre d'étapes annulables (l'annulation commune de plusieurs documents s'y repère).
    pub fn undo_depth(&self) -> usize {
        self.history.depth()
    }

    pub fn select_all(&mut self) {
        self.sels = vec![Selection::new(0, self.rope.len_chars())];
        self.primary = 0;
    }

    pub fn word_at(&self, pos: usize) -> Range<usize> {
        self.word_at_most(pos, usize::MAX - 1).unwrap_or(pos..pos)
    }

    /// [`Self::word_at`], si le mot fait au plus `max` caractères (sinon None) : le coût reste
    /// borné sur un « mot » de plusieurs Mo (ligne sans espace).
    pub fn word_at_most(&self, pos: usize, max: usize) -> Option<Range<usize>> {
        let len = self.rope.len_chars();
        let word = |c: char| class_of(c) == CharClass::Word;
        let at = |p: usize| p < len && word(self.rope.char(p));
        let mut start = pos;
        if !at(pos) && pos > 0 && at(pos - 1) {
            start = pos - 1;
        }
        if !at(start) {
            return Some(pos..pos);
        }
        // Vers l'arrière, puis vers l'avant, au plus `max` + 1 caractères chacun.
        let mut back = self.rope.chars_at(start);
        let mut a = start;
        while let Some(c) = back.prev() {
            if !word(c) {
                break;
            }
            a -= 1;
            if start - a > max {
                return None;
            }
        }
        let mut b = start;
        for c in self.rope.chars_at(start) {
            if !word(c) {
                break;
            }
            b += 1;
            if b - a > max {
                return None;
            }
        }
        Some(a..b)
    }

    /// Alt-↑ / Alt-↓ : un curseur de plus sur la ligne au-dessus ou au-dessous.
    pub fn add_cursor_vertical(&mut self, down: bool) {
        let edge = if down { *self.sels.iter().max_by_key(|s| s.head).unwrap() } else { *self.sels.iter().min_by_key(|s| s.head).unwrap() };
        let (line, col) = self.line_col(edge.head);
        let goal = edge.goal.unwrap_or_else(|| self.visual_col(line, col));
        let target = if down { line + 1 } else { line.wrapping_sub(1) };
        if target >= self.len_lines() {
            return;
        }
        let pos = self.line_start(target) + self.col_from_visual(target, goal);
        self.sels.push(Selection { anchor: pos, head: pos, goal: Some(goal) });
        self.primary = self.sels.len() - 1;
        self.primary = selection::normalize(&mut self.sels, self.primary);
    }

    /// Sélection en colonne (rectangle) : de (ligne, colonne visuelle) d'ancrage jusqu'à
    /// (ligne, colonne visuelle) de la tête, une sélection par ligne affichée. Une ligne trop
    /// courte a son curseur en fin de ligne (pas d'espace virtuel, comme IntelliJ). La sélection
    /// principale est celle de la ligne de la tête.
    pub fn select_column(&mut self, anchor: (usize, usize), head: (usize, usize)) {
        let last = self.len_lines().saturating_sub(1);
        let (al, hl) = (anchor.0.min(last), head.0.min(last));
        let (from, to) = (al.min(hl), al.max(hl));
        let mut sels = Vec::with_capacity(to - from + 1);
        let mut primary = 0;
        for line in from..=to {
            if self.is_hidden(line) {
                continue;
            }
            let start = self.line_start(line);
            let a = start + self.col_from_visual(line, anchor.1);
            let h = start + self.col_from_visual(line, head.1);
            if line == hl {
                primary = sels.len();
            }
            sels.push(Selection { anchor: a, head: h, goal: Some(head.1) });
        }
        if sels.is_empty() {
            return;
        }
        self.sels = sels;
        self.primary = selection::normalize(&mut self.sels, primary);
        self.history.seal();
    }

    fn selected_text(&self, s: Selection) -> String {
        self.rope.slice(self.sel_range(&s)).into()
    }

    /// F4 / Alt-J : sélectionne le mot sous le curseur, puis ajoute l'occurrence suivante.
    pub fn select_next_occurrence(&mut self) {
        let p = self.primary();
        if p.is_empty() {
            let w = self.word_at(p.head);
            if !w.is_empty() {
                self.sels[self.primary] = Selection::new(w.start, w.end);
            }
            return;
        }
        let needle = self.selected_text(p);
        let from = self.sels.iter().map(|s| s.end()).max().unwrap_or(0);
        let hit = self.find(&needle, from, true).filter(|r| !self.sels.iter().any(|s| s.range() == *r));
        if let Some(r) = hit {
            self.sels.push(Selection::new(r.start, r.end));
            self.primary = self.sels.len() - 1;
            self.primary = selection::normalize(&mut self.sels, self.primary);
        }
    }

    /// Ctrl-J / Maj-F4 : toutes les occurrences du texte sélectionné (ou du mot sous le curseur).
    pub fn select_all_occurrences(&mut self) {
        let p = self.primary();
        let range = if p.is_empty() { self.word_at(p.head) } else { p.range() };
        if range.is_empty() {
            return;
        }
        let needle: String = self.rope.slice(range.clone()).into();
        let text: String = self.rope.to_string();
        let mut sels = Vec::new();
        let mut char_pos = 0;
        let mut last_byte = 0;
        for (byte, _) in text.match_indices(needle.as_str()) {
            char_pos += text[last_byte..byte].chars().count();
            last_byte = byte;
            sels.push(Selection::new(char_pos, char_pos + needle.chars().count()));
        }
        if !sels.is_empty() {
            self.primary = sels.iter().position(|s| s.start() == range.start).unwrap_or(0);
            self.sels = sels;
            self.primary = selection::normalize(&mut self.sels, self.primary);
        }
    }

    /// Recherche simple (sensible à la casse), en avant ou en arrière, avec retour au début.
    pub fn find(&self, needle: &str, from: usize, forward: bool) -> Option<Range<usize>> {
        if needle.is_empty() {
            return None;
        }
        let text: String = self.rope.to_string();
        let from_byte = self.rope.char_to_byte(from.min(self.rope.len_chars()));
        let hit = if forward { text[from_byte..].find(needle).map(|b| b + from_byte).or_else(|| text.find(needle)) } else { text[..from_byte].rfind(needle).or_else(|| text.rfind(needle)) }?;
        let start = self.rope.byte_to_char(hit);
        Some(start..start + needle.chars().count())
    }

    // ---------------------------------------------------------------- lignes entières

    /// Lignes couvertes par les sélections (une sélection qui finit en colonne 0 n'inclut pas
    /// cette ligne), regroupées en blocs disjoints.
    fn line_blocks(&self) -> Vec<Range<usize>> {
        let mut blocks: Vec<Range<usize>> = Vec::new();
        for s in &self.sels {
            let first = self.line_of(s.start());
            let (end_line, end_col) = self.line_col(s.end());
            let last = if !s.is_empty() && end_col == 0 && end_line > first { end_line - 1 } else { end_line };
            let lines = self.with_folds(first..last + 1);
            match blocks.last_mut() {
                Some(b) if lines.start <= b.end => b.end = b.end.max(lines.end),
                _ => blocks.push(lines),
            }
        }
        blocks
    }

    /// Plage en caractères de lignes entières, saut de ligne final compris.
    fn lines_range(&self, lines: &Range<usize>) -> Range<usize> {
        self.line_start(lines.start)..self.line_start(lines.end).max(self.line_end(lines.end.saturating_sub(1)))
    }

    /// Ctrl-D : duplique la ligne (ou la sélection).
    pub fn duplicate(&mut self) {
        if self.sels.iter().all(|s| !s.is_empty()) {
            let edits = self.sels.iter().map(|s| (self.sel_range(s).end..self.sel_range(s).end, self.selected_text(*s))).collect();
            self.apply(edits, Kind::Other);
            return;
        }
        let blocks = self.line_blocks();
        let mut edits = Vec::new();
        for b in &blocks {
            let r = self.lines_range(b);
            let mut text: String = self.rope.slice(r.clone()).into();
            let at = if text.ends_with('\n') {
                r.end
            } else {
                text.insert(0, '\n');
                r.end
            };
            if !text.ends_with('\n') && at != r.end {
                text.push('\n');
            }
            edits.push((at..at, text));
        }
        let before: Vec<(usize, usize)> = self.sels.iter().map(|s| self.line_col(s.head)).collect();
        let lines_per_block: Vec<(Range<usize>, usize)> = blocks.iter().map(|b| (b.clone(), b.len())).collect();
        self.apply(edits, Kind::Other);
        // Les curseurs descendent sur la copie, à la même colonne.
        let mut shift = 0;
        let mut new = Vec::new();
        for (b, n) in &lines_per_block {
            shift += n;
            for &(line, col) in &before {
                if b.contains(&line) {
                    let p = self.pos(line + shift, col);
                    new.push(Selection::cursor(p));
                }
            }
        }
        if !new.is_empty() {
            self.sels = new;
            self.primary = selection::normalize(&mut self.sels, 0);
        }
    }

    /// Ctrl-Y : supprime les lignes des sélections.
    pub fn delete_lines(&mut self) {
        let blocks = self.line_blocks();
        let len = self.rope.len_chars();
        let mut edits = Vec::new();
        for b in &blocks {
            let mut r = self.lines_range(b);
            // Tous les sauts de ligne que la Rope reconnaît (\r seul compris : sur un fichier
            // en \r, ne voir que \n effaçait le premier caractère de la ligne suivante).
            let is_break = |c: Option<char>| matches!(c, Some('\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'));
            if r.end == len && r.start > 0 && !is_break(self.char_at(r.end.saturating_sub(1)).filter(|_| r.end > r.start)) {
                // Dernière ligne : on retire le saut de ligne qui la précède (\r\n entier).
                r.start -= 1;
                if r.start > 0 && self.char_at(r.start) == Some('\n') && self.char_at(r.start - 1) == Some('\r') {
                    r.start -= 1;
                }
            } else if r.end < len && !is_break(self.char_at(r.end.saturating_sub(1))) {
                r.end += 1;
            }
            edits.push((r, String::new()));
        }
        self.apply(edits, Kind::Other);
    }

    /// Ctrl-W : étend chaque sélection au mot, puis au nœud de syntaxe qui l'englobe
    /// (chaîne sans ses guillemets, puis la chaîne, l'argument, l'appel, l'instruction, le
    /// bloc…). Renvoie faux si rien ne s'étend.
    pub fn expand_selection(&mut self) -> bool {
        let mut changed = false;
        let mut sels = self.sels.clone();
        for sel in &mut sels {
            let (a, b) = (sel.start(), sel.end());
            let w = self.word_at(sel.head);
            let next = if a == b && w.end > w.start { Some(w) } else { self.syntax_range_around(a..b) };
            if let Some(r) = next.filter(|r| r.start <= a && r.end >= b && (r.start < a || r.end > b)) {
                *sel = Selection::new(r.start, r.end);
                changed = true;
            }
        }
        if changed {
            self.sels = sels;
            self.primary = selection::normalize(&mut self.sels, self.primary);
        }
        changed
    }

    /// La plus petite plage de syntaxe (caractères) qui contient strictement `range` : le
    /// contenu d'un nœud entre ses délimiteurs compte comme une étape.
    pub fn syntax_range_around(&self, range: Range<usize>) -> Option<Range<usize>> {
        let tree = self.syntax.as_ref()?.tree()?;
        let (ab, bb) = (self.rope.char_to_byte(range.start), self.rope.char_to_byte(range.end));
        let mut node = tree.root_node().descendant_for_byte_range(ab, bb)?;
        loop {
            let (s, e) = (node.start_byte(), node.end_byte());
            // Intérieur : entre le premier et le dernier enfant quand ce sont des délimiteurs.
            if node.child_count() >= 2 {
                let (first, last) = (node.child(0)?, node.child(node.child_count() - 1)?);
                let delim = |n: tree_sitter::Node| !n.is_named() && n.end_byte() - n.start_byte() <= 3;
                if delim(first) && delim(last) {
                    let (is, ie) = (first.end_byte(), last.start_byte());
                    if is <= ab && ie >= bb && (is < ab || ie > bb) && is < ie {
                        return Some(self.rope.byte_to_char(is)..self.rope.byte_to_char(ie));
                    }
                }
            }
            if s <= ab && e >= bb && (s < ab || e > bb) {
                // Une instruction s'étend à ses lignes entières si elle les occupe seule.
                return Some(self.rope.byte_to_char(s)..self.rope.byte_to_char(e));
            }
            node = node.parent()?;
        }
    }

    /// Ctrl-Maj-J : joint chaque ligne des sélections à la suivante (un espace, sauf devant
    /// une fermeture ou après une ouverture).
    pub fn join_lines(&mut self) {
        let mut lines: Vec<usize> = Vec::new();
        for s in &self.sels {
            let (a, b) = (self.line_of(s.start()), self.line_of(s.end()));
            let last = if b > a { b - 1 } else { a };
            for l in a..=last {
                if l + 1 < self.len_lines() {
                    lines.push(l);
                }
            }
        }
        // Trié puis dédoublonné (un `contains` par ligne était quadratique : tout
        // sélectionner sur 200 000 lignes figeait l'éditeur).
        lines.sort_unstable();
        lines.dedup();
        let edits: Vec<(Range<usize>, String)> = lines
            .iter()
            .map(|&l| {
                let text = self.line_text(l);
                let kept = text.trim_end().chars().count();
                let next = self.line_text(l + 1);
                let lead = next.chars().take_while(|c| c.is_whitespace()).count();
                let start = self.line_start(l) + kept;
                let end = self.line_start(l + 1) + lead;
                let after = next.trim_start();
                let before = text.trim_end();
                let glue = if after.is_empty() || before.is_empty() || after.starts_with([')', ']', '}', ',', ';', '.']) && !after.starts_with("..") || before.ends_with(['(', '[']) { "" } else { " " };
                (start..end, glue.to_string())
            })
            .collect();
        self.apply(edits, Kind::Other);
    }

    /// Ctrl-Alt-L (sans formateur externe) : réindente les lignes (toutes, ou celles des
    /// sélections) d'après la profondeur des accolades, crochets et parenthèses. Les chaînes,
    /// commentaires et le HTML d'un fichier PHP ne comptent pas, et une ligne qui commence dans
    /// une chaîne ou un commentaire de plusieurs lignes n'est pas touchée. Les lignes de
    /// continuation (« -> », « . », « && »…) prennent un cran de plus. Renvoie le nombre de
    /// lignes changées, ou None si le langage ne s'y prête pas.
    pub fn reindent(&mut self, only_selection: bool) -> Option<usize> {
        const MAX_REINDENT_LEVEL: i64 = 200;
        use Language as L;
        if !matches!(self.language, L::Php | L::JavaScript | L::TypeScript | L::Tsx | L::Css | L::Json | L::Rust) {
            return None;
        }
        let tree = self.syntax.as_ref()?.tree()?.clone();
        let src = self.rope.to_string();
        // Plages ignorées pour le comptage, et celles (sur plusieurs lignes) qu'on ne touche pas.
        let mut skip: Vec<(usize, usize)> = Vec::new();
        let mut keep: Vec<(usize, usize)> = Vec::new();
        let mut stack = vec![(tree.root_node(), 0usize)];
        let (mut depth, mut widest) = (0, 0);
        while let Some((n, d)) = stack.pop() {
            depth = depth.max(d);
            widest = widest.max(n.child_count());
            let k = n.kind();
            let opaque = k.contains("string") || k.contains("comment") || k.contains("heredoc") || k.contains("nowdoc") || k == "template_string" || k == "regex" || (self.language == L::Php && k == "text");
            if opaque {
                skip.push((n.start_byte(), n.end_byte()));
                if n.start_position().row != n.end_position().row {
                    keep.push((n.start_byte(), n.end_byte()));
                }
                continue;
            }
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                stack.push((ch, d + 1));
            }
        }
        // Arbre de milliers de niveaux, ou nœud de milliers d'enfants (erreur qui avale un
        // fichier, tableau JSON géant) : les ancêtres de chaque ligne coûteraient la profondeur
        // ou la largeur (quadratique : 100 000 « [1, » non refermés, deux minutes) ; on se passe
        // alors des crans des « case » et des corps sans accolades.
        let shallow = depth <= 1000 && widest <= 5000;
        skip.sort_unstable();
        keep.sort_unstable();
        let inside = |list: &[(usize, usize)], b: usize| {
            let i = list.partition_point(|r| r.0 <= b);
            i > 0 && list[..i].iter().rev().take(64).any(|r| r.0 < b && b < r.1)
        };
        let lines: Vec<usize> = if only_selection && self.sels.iter().any(|s| !s.is_empty()) {
            let mut v: Vec<usize> = self.sels.iter().flat_map(|s| self.line_of(s.start())..=self.line_of(s.end())).collect();
            v.sort_unstable();
            v.dedup();
            v
        } else {
            (0..self.len_lines()).collect()
        };
        // Unité : tabulation, ou le plus petit retrait en espaces courant dans le fichier.
        let sample: Vec<String> = (0..self.len_lines().min(600)).map(|l| self.line_text(l).into_owned()).filter(|t| !t.trim().is_empty() && !t.trim_start().starts_with('*')).collect();
        let tabs = sample.iter().filter(|t| t.starts_with('\t')).count();
        let widths: Vec<usize> = sample.iter().map(|t| t.chars().take_while(|c| *c == ' ').count()).filter(|&w| w > 0).collect();
        let spaces = widths.len();
        // La plus grande unité qui divise au moins 90 % des retraits (les chaînes SQL sur
        // plusieurs lignes ont les leurs).
        let step = [8, 4, 3, 2].into_iter().find(|&u| widths.iter().filter(|&&w| w % u == 0).count() * 10 >= widths.len() * 9 && widths.contains(&u)).unwrap_or(TAB);
        let unit = if tabs > spaces { "\t".to_string() } else { " ".repeat(step) };
        let bytes = src.as_bytes();
        // Ouvertures en attente, par ligne d'ouverture : plusieurs sur une même ligne
        // (« (function () { ») ne valent qu'un cran.
        // (ligne, cran supplémentaire de cette ligne : continuation, corps sans accolades)
        let mut open: Vec<(usize, i64)> = Vec::new();
        // runs[i] : lignes distinctes de open[..=i] (les crans), tenu à jour à chaque ouverture :
        // le recompter à chaque ligne était quadratique (100 000 crochets jamais refermés :
        // deux minutes).
        let mut runs: Vec<i64> = Vec::new();
        let levels = |runs: &[i64], cut: usize| cut.checked_sub(1).map_or(0, |i| runs[i]);
        let mut edits = Vec::new();
        let wanted: std::collections::HashSet<usize> = lines.iter().copied().collect();
        let last = *lines.last().unwrap_or(&0);
        for l in 0..=last.min(self.len_lines().saturating_sub(1)) {
            let start = self.rope.line_to_byte(l);
            let end = if l + 1 < self.len_lines() { self.rope.line_to_byte(l + 1) } else { bytes.len() };
            let line = &src[start..end];
            let body = line.trim_start_matches([' ', '\t']);
            let lead = line.len() - body.len();
            let content = body.trim_end_matches(['\n', '\r']);
            // Profondeur de la ligne : les fermetures en tête la ramènent d'un cran chacune.
            let closers = content.bytes().take_while(|b| matches!(b, b'}' | b')' | b']')).count() as i64;
            let continuation = ["->", "?->", "&&", "||", "? ", ": "].iter().any(|p| content.starts_with(p)) || (content.starts_with('.') && !content.starts_with("..") && !content.starts_with(".="));
            // Crans propres à la ligne : continuation, corps d'un « case », corps d'un if/for/while
            // sans accolades.
            let (case_n, flow) = {
                let mut case_n = 0;
                let mut n = i64::from(continuation);
                // Les ancêtres par une descente du curseur, sans `parent()` : sur un nœud vide
                // (point-virgule implicite) au fond d'une imbrication à gauche de 10 000 niveaux
                // (`a.b().b()…`), `ts_node_parent` récurse à chaque niveau et dépassait la pile ;
                // et chaque appel coûte la profondeur.
                let path = if shallow { crate::syntax::path_at(tree.root_node(), start + lead) } else { Vec::new() };
                for (i, &x) in path.iter().enumerate().rev() {
                    let parent = i.checked_sub(1).map(|j| path[j]);
                    if matches!(x.kind(), "case_statement" | "default_statement" | "switch_case" | "switch_default") && x.start_position().row < l {
                        case_n += 1;
                    }
                    if let Some(p) = parent
                        && x.start_position().row == l
                        && p.start_position().row < l
                        && matches!(p.kind(), "if_statement" | "else_clause" | "else_if_clause" | "for_statement" | "foreach_statement" | "while_statement" | "for_in_statement" | "do_statement")
                        && !matches!(x.kind(), "compound_statement" | "statement_block" | "else_clause" | "else_if_clause" | "colon_block" | "parenthesized_expression" | "comment")
                        && !content.starts_with(['{', '}'])
                    {
                        n += 1;
                    }
                }
                (case_n, n)
            };
            let base_extra = open.last().map_or(0, |o| o.1);
            // Code commenté collé à gauche : laissé tel quel.
            let column0_comment = lead == 0 && (content.starts_with("//") || content.starts_with('#'));
            if wanted.contains(&l) && !column0_comment && !inside(&keep, start + lead) && !inside(&skip, start + lead) {
                // Une fermeture en tête reprend le niveau de la ligne qui l'avait ouverte.
                let mut cut = open.len().saturating_sub(closers as usize);
                let mut inherited = cut.checked_sub(1).map_or(0, |i| open[i].1);
                if closers > 0 && cut < open.len() {
                    let opener_line = open[cut].0;
                    inherited = open[cut].1;
                    // `open` est trié par ligne.
                    cut = open.partition_point(|x| x.0 < opener_line);
                }
                let level = levels(&runs, cut) + case_n + flow + inherited;
                // Au-delà de MAX_REINDENT_LEVEL crans (parenthèses jamais refermées sur des
                // milliers de lignes), la ligne reste telle quelle : le retrait voulu grandissait
                // avec chaque ligne, une mémoire quadratique (des dizaines de Go pour un JSON de
                // 30 Mo déséquilibré).
                let want = if content.is_empty() { String::new() } else { unit.repeat(level.clamp(0, MAX_REINDENT_LEVEL) as usize) };
                if level <= MAX_REINDENT_LEVEL && line[..lead] != want {
                    let a = self.rope.byte_to_char(start);
                    edits.push((a..a + line[..lead].chars().count(), want));
                }
            }
            // Comptage, hors chaînes et commentaires.
            for (i, b) in content.bytes().enumerate() {
                let at = start + lead + i;
                match b {
                    b'{' | b'(' | b'[' if !inside(&skip, at) => {
                        runs.push(runs.last().copied().unwrap_or(0) + i64::from(open.last().is_none_or(|o| o.0 != l)));
                        open.push((l, base_extra + flow));
                    }
                    b'}' | b')' | b']' if !inside(&skip, at) => {
                        open.pop();
                        runs.pop();
                    }
                    _ => {}
                }
            }
        }
        let n = edits.len();
        self.apply(edits, Kind::Other);
        Some(n)
    }

    /// L'alignement du reformatage : les `=` des affectations qui se suivent et, en PHP, les
    /// `=>` des clés d'un tableau, mis en colonne (voir `align`). Rend le nombre de lignes
    /// changées ; `None` pour un langage sans cet alignement.
    pub fn align_operators(&mut self, only_selection: bool) -> Option<usize> {
        use Language as L;
        let arrows = match self.language {
            L::Php => true,
            L::JavaScript | L::TypeScript | L::Tsx => false,
            _ => return None,
        };
        // Les lignes dans une chaîne ou un commentaire sur plusieurs lignes (après la première).
        let mut frozen = vec![false; self.len_lines()];
        if let Some(tree) = self.syntax.as_ref().and_then(|s| s.tree()) {
            let mut stack = vec![tree.root_node()];
            while let Some(n) = stack.pop() {
                let (a, b) = (n.start_position().row, n.end_position().row);
                if a == b {
                    continue;
                }
                let k = n.kind();
                if k.contains("string") || k.contains("comment") || k.contains("heredoc") || k.contains("nowdoc") || k == "text" {
                    for f in frozen.iter_mut().take(b + 1).skip(a + 1) {
                        *f = true;
                    }
                    continue;
                }
                let mut c = n.walk();
                stack.extend(n.children(&mut c));
            }
        }
        let (from, to) = match self.sels.iter().find(|s| !s.is_empty()).filter(|_| only_selection) {
            Some(_) => (self.sels.iter().map(|s| self.line_of(s.start())).min().unwrap_or(0), self.sels.iter().map(|s| self.line_of(s.end())).max().unwrap_or(0) + 1),
            None => (0, self.len_lines()),
        };
        let texts: Vec<String> = (0..self.len_lines()).map(|l| self.line_text(l).trim_end_matches(['\n', '\r']).to_string()).collect();
        let lines: Vec<&str> = texts.iter().map(String::as_str).collect();
        let changes = crate::align::align(&lines, from, to, arrows, &|l| frozen.get(l).copied().unwrap_or(false));
        let n = changes.len();
        let edits: Vec<(std::ops::Range<usize>, String)> = changes
            .into_iter()
            .map(|(l, text)| {
                let a = self.line_start(l);
                (a..a + lines[l].chars().count(), text)
            })
            .collect();
        if !edits.is_empty() {
            self.apply(edits, Kind::Other);
        }
        Some(n)
    }

    /// Manipulation de texte (Alt-M) : sur chaque sélection, ou à défaut le mot (styles de
    /// nommage, casse) ou la ligne (encodages) du curseur ; sur les lignes des sélections ou
    /// tout le fichier (tri, doublons, alignement) ; sur les nombres des curseurs (incrément,
    /// suite). Le résultat reste sélectionné. Renvoie faux si rien n'a changé.
    pub fn string_op(&mut self, op: crate::strmanip::Op, seed: u64) -> bool {
        use crate::strmanip::{self as sm, Scope};
        match op.scope() {
            Scope::Word | Scope::Text => {
                let mut ranges: Vec<Range<usize>> = self
                    .sels
                    .iter()
                    .map(|s| {
                        if !s.is_empty() {
                            s.start()..s.end()
                        } else if op.scope() == Scope::Word {
                            self.word_at(s.head)
                        } else {
                            let l = self.line_of(s.head);
                            let text = self.line_text(l);
                            let lead = text.chars().take_while(|c| c.is_whitespace()).count();
                            let len = text.trim_end().chars().count();
                            self.line_start(l) + lead.min(len)..self.line_start(l) + len
                        }
                    })
                    .filter(|r| r.end > r.start)
                    .collect();
                ranges.sort_by_key(|r| r.start);
                ranges.dedup_by(|b, a| b.start < a.end);
                let mut edits = Vec::new();
                for r in ranges {
                    let text: String = self.rope.slice(r.clone()).into();
                    if let Some(new) = sm::transform(op, &text).filter(|n| *n != text) {
                        edits.push((r, new));
                    }
                }
                self.apply_selecting(edits)
            }
            Scope::Lines => {
                let (a, b) = if self.sels.iter().any(|s| !s.is_empty()) {
                    let a = self.sels.iter().map(|s| self.line_of(s.start())).min().unwrap_or(0);
                    let end = self.sels.iter().map(|s| s.end()).max().unwrap_or(0);
                    let mut b = self.line_of(end);
                    if b > a && end == self.line_start(b) {
                        b -= 1;
                    }
                    (a, b)
                } else {
                    (0, self.len_lines().saturating_sub(1))
                };
                let mut lines: Vec<String> = (a..=b).map(|l| self.line_text(l).trim_end_matches(['\n', '\r']).to_string()).collect();
                // Dernière ligne vide d'un fichier qui finit par un saut de ligne : hors du lot.
                let mut b = b;
                if lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) && b + 1 == self.len_lines() {
                    lines.pop();
                    b -= 1;
                }
                let new = sm::transform_lines(op, lines.clone(), seed);
                if new == lines {
                    return false;
                }
                let range = self.line_start(a)..self.line_start(b) + self.line_text(b).trim_end_matches(['\n', '\r']).chars().count();
                self.apply_selecting(vec![(range, new.join("\n"))])
            }
            Scope::Numbers => {
                let re = regex::Regex::new(r"0[xX][0-9a-fA-F]+|\d+(?:\.\d+)?").expect("motif");
                let mut found: Vec<(Range<usize>, String)> = Vec::new();
                for s in &self.sels {
                    let l = self.line_of(s.head);
                    let ls = self.line_start(l);
                    let text = self.line_text(l).into_owned();
                    let to_char = |b: usize| text[..b].chars().count();
                    let mut nums: Vec<(usize, usize, String)> = re
                        .find_iter(&text)
                        .map(|m| {
                            // Signe moins devant un nombre qui n'est pas une soustraction.
                            let neg = m.start() > 0 && text[..m.start()].ends_with('-') && !text[..m.start() - 1].trim_end().ends_with(|c: char| c.is_alphanumeric() || c == ')' || c == '_' || c == ']');
                            let st = if neg { m.start() - 1 } else { m.start() };
                            (ls + to_char(st), ls + to_char(m.end()), text[st..m.end()].to_string())
                        })
                        .collect();
                    if s.is_empty() {
                        let col = s.head;
                        // Le nombre sous le curseur, sinon le premier à sa droite.
                        let pick = nums.iter().position(|n| n.0 <= col && col <= n.1).or_else(|| nums.iter().position(|n| n.0 >= col));
                        nums = pick.map(|i| vec![nums[i].clone()]).unwrap_or_default();
                    } else {
                        nums.retain(|n| n.0 >= s.start() && n.1 <= s.end());
                    }
                    found.extend(nums.into_iter().map(|(a, b, t)| (a..b, t)));
                }
                found.sort_by_key(|f| f.0.start);
                found.dedup_by(|b, a| b.0.start < a.0.end);
                let first = found.first().map(|f| f.1.clone());
                let edits: Vec<(Range<usize>, String)> = found
                    .into_iter()
                    .enumerate()
                    .filter_map(|(k, (r, t))| {
                        let new = match op {
                            sm::Op::Increment => sm::add_to_number(&t, 1),
                            sm::Op::Decrement => sm::add_to_number(&t, -1),
                            _ => sm::add_to_number(first.as_deref()?, k as i64),
                        }?;
                        (new != t).then_some((r, new))
                    })
                    .collect();
                self.apply_selecting(edits)
            }
        }
    }

    /// Alt-Entrée : les actions contextuelles au curseur principal.
    pub fn intentions(&self) -> Vec<crate::intentions::Intention> {
        let Some(tree) = self.syntax.as_ref().and_then(|s| s.tree()) else { return Vec::new() };
        let src = self.rope.to_string();
        let pos = self.rope.char_to_byte(self.primary().head);
        crate::intentions::available(self.language, tree.root_node(), src.as_bytes(), pos)
    }

    /// Applique une action d'Alt-Entrée (calculée sur la version actuelle).
    pub fn apply_intention(&mut self, it: &crate::intentions::Intention) {
        let edits: Vec<(Range<usize>, String)> = it
            .edits
            .iter()
            .map(|(r, t)| (self.rope.byte_to_char(r.start)..self.rope.byte_to_char(r.end), t.clone()))
            .collect();
        // Début de chaque remplacement une fois les précédents faits (positions en caractères).
        let mut delta: isize = 0;
        let mut starts = Vec::new();
        for (r, t) in &edits {
            starts.push((r.start as isize + delta) as usize);
            delta += t.chars().count() as isize - (r.end - r.start) as isize;
        }
        let first = edits.first().map(|e| e.0.start);
        self.seal_history();
        self.apply(edits, Kind::Other);
        self.seal_history();
        let caret = match it.caret {
            Some((i, off)) => it.edits.get(i).map(|(_, t)| starts[i] + t[..off.min(t.len())].chars().count()),
            None => first.map(|f| f.min(self.rope.len_chars())).filter(|_| false),
        };
        if let Some(c) = caret {
            self.sels = vec![Selection::cursor(c)];
            self.primary = 0;
        }
    }

    /// Applique des remplacements et sélectionne chacun des textes insérés.
    fn apply_selecting(&mut self, mut edits: Vec<(Range<usize>, String)>) -> bool {
        if edits.is_empty() {
            return false;
        }
        edits.sort_by_key(|e| e.0.start);
        let mut delta: isize = 0;
        let mut sels = Vec::with_capacity(edits.len());
        for (r, t) in &edits {
            let start = (r.start as isize + delta) as usize;
            let n = t.chars().count();
            sels.push(Selection::new(start, start + n));
            delta += n as isize - (r.end - r.start) as isize;
        }
        self.apply(edits, Kind::Other);
        self.sels = sels;
        self.primary = 0;
        true
    }

    /// Ctrl-Maj-U : majuscules ↔ minuscules, sur la sélection ou le mot du curseur.
    pub fn toggle_case(&mut self) {
        let ranges: Vec<Range<usize>> = self.sels.iter().map(|s| if s.is_empty() { self.word_at(s.head) } else { s.start()..s.end() }).filter(|r| r.end > r.start).collect();
        let sels = self.sels.clone();
        let edits: Vec<(Range<usize>, String)> = ranges
            .into_iter()
            .map(|r| {
                let t: String = self.rope.slice(r.clone()).into();
                let to = if t.chars().any(char::is_lowercase) { t.to_uppercase() } else { t.to_lowercase() };
                (r, to)
            })
            .collect();
        self.apply(edits, Kind::Other);
        // Même longueur : les sélections restent en place.
        if self.sels.len() == sels.len() {
            self.sels = sels;
        }
    }

    /// Alt-Maj-↑ / Alt-Maj-↓ : déplace les lignes des sélections. Une région repliée se déplace
    /// en entier, et se saute d'un coup : elle compte comme une seule ligne, et reste repliée.
    pub fn move_lines(&mut self, down: bool) {
        let blocks = self.line_blocks();
        if blocks.iter().any(|b| if down { b.end >= self.len_lines() } else { b.start == 0 }) {
            return;
        }
        // La « ligne » voisine échangée avec chaque bloc : une région repliée entière.
        let others: Vec<Range<usize>> = blocks.iter().map(|b| if down { self.with_folds(b.end..b.end + 1) } else { self.with_folds(b.start - 1..b.start) }).collect();
        // Des blocs dont les voisins se chevauchent : pas de déplacement (comme deux blocs collés
        // qui avancent ensemble, ils sont déjà fusionnés par line_blocks).
        if others.iter().zip(blocks.iter().skip(1)).any(|(o, b)| down && o.end > b.start) || others.iter().skip(1).zip(blocks.iter()).any(|(o, b)| !down && o.start < b.end) {
            return;
        }
        let sels_before: Vec<(usize, usize, usize, usize)> = self
            .sels
            .iter()
            .map(|s| {
                let (al, ac) = self.line_col(s.anchor);
                let (hl, hc) = self.line_col(s.head);
                (al, ac, hl, hc)
            })
            .collect();
        // Les replis, et de combien de lignes chacun se déplace.
        let mut moved_folds: Vec<(usize, usize, isize)> = Vec::new();
        for &(fa, fb) in &self.folds {
            let mut d = 0isize;
            for (b, o) in blocks.iter().zip(&others) {
                if b.contains(&fa) {
                    d = if down { o.len() as isize } else { -(o.len() as isize) };
                } else if o.contains(&fa) {
                    d = if down { -(b.len() as isize) } else { b.len() as isize };
                }
            }
            moved_folds.push((fa, fb, d));
        }
        let mut edits = Vec::new();
        for (b, o) in blocks.iter().zip(&others) {
            let swap = if down { b.start..o.end } else { o.start..b.end };
            let r = self.line_start(swap.start)..self.line_end(swap.end - 1);
            let mut lines: Vec<String> = (swap.start..swap.end).map(|l| self.line_text(l).into_owned()).collect();
            let eol = if self.rope.slice(r.clone()).to_string().contains("\r\n") { "\r\n" } else { "\n" };
            if down {
                lines.rotate_right(o.len());
            } else {
                lines.rotate_left(o.len());
            }
            edits.push((r, lines.join(eol)));
        }
        self.apply(edits, Kind::Other);
        // Les replis suivent leurs lignes (la modification les a dépliés).
        self.folds = moved_folds.into_iter().map(|(a, b, d)| ((a as isize + d) as usize, (b as isize + d) as usize)).filter(|&(a, b)| a < b && b < self.len_lines()).collect();
        self.folds.sort_unstable();
        // Chaque sélection suit son bloc.
        self.sels = sels_before
            .into_iter()
            .map(|(al, ac, hl, hc)| {
                let d = blocks.iter().zip(&others).find(|(b, _)| b.contains(&hl)).map_or(0, |(_, o)| if down { o.len() as isize } else { -(o.len() as isize) });
                let a = self.pos((al as isize + d) as usize, ac);
                let h = self.pos((hl as isize + d) as usize, hc);
                Selection::new(a, h)
            })
            .collect();
        self.primary = selection::normalize(&mut self.sels, self.primary);
    }

    /// Ctrl-/ : commente ou décommente les lignes des sélections.
    pub fn toggle_comment(&mut self) {
        let Some((open, close)) = self.language.line_comment() else {
            return;
        };
        let blocks = self.line_blocks();
        let lines: Vec<usize> = blocks.iter().flat_map(|b| b.clone()).filter(|&l| !self.line_text(l).trim().is_empty()).collect();
        if lines.is_empty() {
            return;
        }
        let commented = lines.iter().all(|&l| {
            let t = self.line_text(l);
            let t = t.trim();
            t.starts_with(open) && (close.is_empty() || t.ends_with(close))
        });
        let min_indent = lines.iter().map(|&l| self.indent_of(l).chars().count()).min().unwrap_or(0);
        let mut edits = Vec::new();
        for &l in &lines {
            let start = self.line_start(l);
            let text = self.line_text(l).into_owned();
            if commented {
                let indent = text.chars().take_while(|c| c.is_whitespace()).count();
                let rest: String = text.chars().skip(indent).collect();
                let mut body = rest.strip_prefix(open).unwrap_or(&rest).to_string();
                if body.starts_with(' ') {
                    body.remove(0);
                }
                if !close.is_empty() {
                    body = body.trim_end().strip_suffix(close).unwrap_or(&body).trim_end().to_string();
                }
                let from = start + indent;
                edits.push((from..start + text.chars().count(), body));
            } else {
                let at = start + min_indent;
                if close.is_empty() {
                    edits.push((at..at, format!("{open} ")));
                } else {
                    let end = start + text.chars().count();
                    let body: String = text.chars().skip(min_indent).collect();
                    edits.push((at..end, format!("{open} {body} {close}")));
                }
            }
        }
        // Mêmes lignes, autrement préfixées : les replis restent.
        let folds = self.folds.clone();
        self.apply(edits, Kind::Other);
        self.folds = folds;
    }

    /// Tab / Maj-Tab sur une sélection de plusieurs lignes : indente ou désindente.
    pub fn indent(&mut self, outdent: bool) {
        let multi = self.sels.iter().any(|s| self.line_of(s.start()) != self.line_of(s.end()));
        if !outdent && !multi {
            // Simple tabulation : des espaces jusqu'au cran suivant.
            let edits = self
                .sels
                .iter()
                .map(|s| {
                    let (line, col) = self.line_col(s.start());
                    let v = self.visual_col(line, col);
                    (s.range(), " ".repeat(TAB - v % TAB))
                })
                .collect();
            self.apply(edits, Kind::Typing);
            return;
        }
        let mut edits = Vec::new();
        for b in self.line_blocks() {
            for l in b {
                let start = self.line_start(l);
                if outdent {
                    let text = self.line_text(l);
                    let n = if text.starts_with('\t') { 1 } else { text.chars().take(TAB).take_while(|c| *c == ' ').count() };
                    if n > 0 {
                        edits.push((start..start + n, String::new()));
                    }
                } else if !self.line_text(l).trim().is_empty() {
                    edits.push((start..start, " ".repeat(TAB)));
                }
            }
        }
        let before: Vec<Selection> = self.sels.clone();
        let folds = self.folds.clone();
        self.apply(edits, Kind::Other);
        self.folds = folds;
        if !outdent {
            // L'ancre en début de ligne ne doit pas glisser après l'indentation ajoutée.
            for (s, b) in self.sels.iter_mut().zip(before) {
                if b.start() == self.rope.line_to_char(self.rope.char_to_line(b.start().min(self.rope.len_chars()))) && !b.is_empty() {
                    let line = self.rope.char_to_line(s.start());
                    let ls = self.rope.line_to_char(line);
                    if s.anchor < s.head {
                        s.anchor = ls;
                    } else {
                        s.head = ls;
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- presse-papiers

    /// Texte à copier. Sans sélection, les lignes entières des curseurs (comme IntelliJ) :
    /// le booléen l'indique, pour que le collage insère des lignes.
    pub fn copy(&self) -> (String, bool) {
        if self.sels.iter().all(|s| s.is_empty()) {
            let mut out = String::new();
            for b in self.line_blocks() {
                let mut t: String = self.rope.slice(self.lines_range(&b)).into();
                if !t.ends_with('\n') {
                    t.push('\n');
                }
                out.push_str(&t);
            }
            return (out, true);
        }
        // Plusieurs sélections (en colonne…) : une ligne chacune, vides comprises, pour que le
        // collage redonne une ligne par curseur.
        let parts: Vec<String> = self.sels.iter().map(|s| self.selected_text(*s)).collect();
        (parts.join("\n"), false)
    }

    pub fn cut(&mut self) -> String {
        self.absorb_folds();
        let (text, whole_lines) = self.copy();
        if whole_lines {
            self.delete_lines();
        } else {
            let edits = self.sels.iter().filter(|s| !s.is_empty()).map(|s| (s.range(), String::new())).collect();
            self.apply(edits, Kind::Other);
        }
        text
    }

    /// Collage : autant de lignes que de curseurs → une ligne par curseur ; une ligne entière
    /// copiée sans sélection → insérée au-dessus de la ligne du curseur.
    pub fn paste(&mut self, text: &str) {
        self.absorb_folds();
        let text = text.replace("\r\n", "\n");
        let pieces: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        let edits: Vec<(Range<usize>, String)> = if self.sels.len() > 1 && pieces.len() == self.sels.len() {
            self.sels.iter().zip(&pieces).map(|(s, p)| (s.range(), p.to_string())).collect()
        } else if text.ends_with('\n') && self.sels.iter().all(|s| s.is_empty()) && pieces.len() == text.matches('\n').count() {
            self.sels
                .iter()
                .map(|s| {
                    let at = self.line_start(self.line_of(s.head));
                    (at..at, text.clone())
                })
                .collect()
        } else {
            self.sels.iter().map(|s| (s.range(), text.clone())).collect()
        };
        self.apply(edits, Kind::Other);
    }

    // ---------------------------------------------------------------- structure

    /// Ctrl-Alt-↑/↓ : méthode précédente ou suivante.
    pub fn goto_member(&mut self, down: bool) {
        let line = self.line_of(self.primary().head);
        let target = {
            let items = self.outline_sync();
            if down { items.iter().find(|i| i.line > line).map(|i| i.line) } else { items.iter().rev().find(|i| i.line < line).map(|i| i.line) }
        };
        if let Some(l) = target {
            let col = self.indent_of(l).chars().count();
            let p = self.line_start(l) + col;
            self.set_cursor(p, false);
        }
    }
}

/// Report d'une position à travers des remplacements (plages d'origine, longueur insérée).
/// [`map_pos`] en O(log n) quand les plages sont triées et disjointes (fins croissantes, le
/// cas des modifications de plusieurs curseurs) : sommes des décalages précalculées.
struct Mapper {
    /// Décalage cumulé avant chaque plage ; vide si les plages ne s'y prêtent pas.
    prefix: Vec<isize>,
}

impl Mapper {
    fn new(mapping: &[(Range<usize>, usize)]) -> Self {
        let sorted = mapping.windows(2).all(|w| w[0].0.end <= w[1].0.start && w[0].0.start <= w[0].0.end);
        if !sorted || mapping.len() < 16 {
            return Self { prefix: Vec::new() };
        }
        let mut prefix = Vec::with_capacity(mapping.len() + 1);
        let mut delta = 0isize;
        prefix.push(0);
        for (r, n) in mapping {
            delta += *n as isize - r.len() as isize;
            prefix.push(delta);
        }
        Self { prefix }
    }

    fn map(&self, mapping: &[(Range<usize>, usize)], pos: usize) -> usize {
        if self.prefix.is_empty() {
            return map_pos(mapping, pos);
        }
        // Comme map_pos : les plages finies avant `pos` décalent ; la suivante, si elle
        // contient `pos`, y renvoie après son nouveau texte.
        let k = mapping.partition_point(|(r, _)| r.end <= pos);
        let delta = self.prefix[k];
        if let Some((r, new_len)) = mapping.get(k)
            && r.start < pos
        {
            return (r.start as isize + delta) as usize + new_len;
        }
        (pos as isize + delta).max(0) as usize
    }
}

fn map_pos(mapping: &[(Range<usize>, usize)], pos: usize) -> usize {
    let mut delta: isize = 0;
    for (r, new_len) in mapping {
        if r.end <= pos && !(r.is_empty() && r.start == pos && false) {
            delta += *new_len as isize - r.len() as isize;
        } else if r.start < pos {
            // À l'intérieur d'une plage remplacée : après le nouveau texte.
            return (r.start as isize + delta) as usize + new_len;
        } else {
            break;
        }
    }
    (pos as isize + delta).max(0) as usize
}

/// Position d'origine `pos` → nouvelle position, en restant avant un texte inséré à `pos`.
fn map_pos_before(mapping: &[(Range<usize>, usize)], pos: usize) -> usize {
    let mut delta: isize = 0;
    for (r, new_len) in mapping {
        if r.end <= pos && r.start < pos {
            delta += *new_len as isize - r.len() as isize;
        } else {
            break;
        }
    }
    (pos as isize + delta).max(0) as usize
}

/// Change le délimiteur d'un contenu de chaîne : `\'` perd sa barre si l'apostrophe n'est
/// plus le délimiteur, le nouveau délimiteur est échappé.
fn requote(inner: &str, from: char, to: char) -> String {
    let mut o = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some(q) if q == from && q != to => o.push(q),
                Some(x) => {
                    o.push('\\');
                    o.push(x);
                }
                None => o.push('\\'),
            }
        } else if c == to {
            o.push('\\');
            o.push(c);
        } else {
            o.push(c);
        }
    }
    o
}

/// Échappe les guillemets `q` qui ne le sont pas encore.
fn escape_quote(s: &str, q: char) -> String {
    let mut o = String::new();
    let mut backslashes = 0;
    for c in s.chars() {
        if c == q && backslashes % 2 == 0 {
            o.push('\\');
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        o.push(c);
    }
    o
}

fn dedup_ranges(edits: &mut Vec<(Range<usize>, String)>) {
    edits.sort_by_key(|(r, _)| r.start);
    let mut out: Vec<(Range<usize>, String)> = Vec::with_capacity(edits.len());
    for (r, s) in edits.drain(..) {
        if let Some((last, _)) = out.last_mut()
            && r.start < last.end
        {
            last.end = last.end.max(r.end);
            continue;
        }
        out.push((r, s));
    }
    *edits = out;
}

/// Une version figée d'un document : de quoi faire les analyses lourdes hors du fil de
/// l'interface (voir `Document::snapshot`).
#[derive(Clone)]
pub struct Snapshot {
    pub rope: Rope,
    pub tree: Option<tree_sitter::Tree>,
    pub language: Language,
    pub version: u64,
    /// Ce que l'analyse des variables locales du document garde d'une version à la suivante
    /// (voir `locals::analyze_reusing`), partagé avec lui.
    local_reuse: std::sync::Arc<std::sync::Mutex<crate::locals::Reuse>>,
}

/// Les marques de `locals` (en octets) en caractères de `rope`.
fn marks_in_chars(rope: &Rope, mut m: crate::locals::LocalMarks) -> crate::locals::LocalMarks {
    for list in [&mut m.unused, &mut m.reassigned, &mut m.unreachable] {
        for r in list.iter_mut() {
            *r = rope.byte_to_char(r.start)..rope.byte_to_char(r.end);
        }
    }
    m
}

impl Snapshot {
    /// Comme `Document::local_marks` (positions en caractères), en reprenant les marques des
    /// portées que les modifications n'ont pas touchées (le même travail que le document : une
    /// frappe dans un fichier de 10 Mo ne refait que sa méthode, au lieu d'un relevé de tout
    /// l'arbre, 620 ms et 240 Mo).
    pub fn local_marks(&self) -> crate::locals::LocalMarks {
        let Some(tree) = &self.tree else { return Default::default() };
        let src = self.rope.to_string();
        let mut reuse = self.local_reuse.lock().unwrap_or_else(|e| e.into_inner());
        marks_in_chars(&self.rope, crate::locals::analyze_reusing(self.language, tree, src.as_bytes(), &mut reuse))
    }

    /// Comme `Document::signatures`.
    pub fn signatures(&self) -> Vec<crate::signature::Signature> {
        let Some(tree) = &self.tree else { return Vec::new() };
        let src = self.rope.to_string();
        crate::signature::signatures_in(self.language, tree.root_node(), src.as_bytes())
    }

    /// Comme `Document::sql_strings`.
    pub fn sql_strings(&self) -> Vec<crate::syntax::SqlString> {
        match (&self.tree, crate::syntax::config(self.language)) {
            (Some(tree), Some(config)) => crate::syntax::sql_strings_in(config, tree, &self.rope),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tracked_tests {
    use super::*;

    #[test]
    fn tracked_ranges_follow_typing() {
        let mut d = Document::new("for ($i = 0; $i < $n; $i++) {}", Language::Php);
        d.tracked = vec![5..7, 13..15, 22..24, 18..20];
        // Taper dans les trois `$i` à la fois (fin de chaque plage) : elles grandissent.
        d.sels = vec![Selection::cursor(7), Selection::cursor(15), Selection::cursor(24)];
        d.type_text("dx");
        assert_eq!(d.rope.to_string(), "for ($idx = 0; $idx < $n; $idx++) {}");
        assert_eq!(d.tracked, vec![5..9, 15..19, 26..30, 22..24]);
        // Remplacer une plage sélectionnée.
        d.sels = vec![Selection::new(22, 24)];
        d.type_text("$len");
        assert_eq!(d.tracked[3], 22..26);
        d.undo();
        assert_eq!(d.tracked[3], 22..24);
    }
}

/// Ce qui change de `rope` à `text` (le fichier relu sur le disque) : la plage du document à
/// remplacer (en caractères) et son remplaçant, préfixe et suffixe communs exclus ; None si
/// les deux sont identiques. Sans copie du document : se calcule sur un autre fil, sur un
/// clone de la corde (partagé, gratuit).
pub fn reload_edit(rope: &Rope, text: &str) -> Option<(Range<usize>, String)> {
    let pre = rope.chars().zip(text.chars()).take_while(|(a, b)| a == b).count();
    let (na, nb) = (rope.len_chars(), text.chars().count());
    if pre == na && pre == nb {
        return None;
    }
    let suf = rope.chars_at(na).reversed().zip(text.chars().rev()).take((na - pre).min(nb - pre)).take_while(|(a, b)| a == b).count();
    let middle: String = text.chars().skip(pre).take(nb - pre - suf).collect();
    Some((pre..na - suf, middle))
}

#[cfg(test)]
mod tests {
    /// Le mode simplifié, cherché par recherche vectorisée : le même qu'octet par octet
    /// (imbrications profondes, fermants en trop, lignes longues, fichiers ordinaires).
    #[test]
    fn simplified_reason_matches_bytewise() {
        let mut seed = 0x9E3779B97F4A7C15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let alphabet = b"{[()]}\nab ";
        let mut cases: Vec<String> = Vec::new();
        for _ in 0..300 {
            let len = 4096 + rnd(30_000) as usize;
            // Des proportions variées d'ouvrants, de fermants et de sauts de ligne.
            let bias = rnd(5);
            let s: String = (0..len)
                .map(|_| {
                    let k = rnd(alphabet.len() as u64 + bias * 3) as usize;
                    if k >= alphabet.len() { if bias % 2 == 0 { '{' } else { 'x' } } else { alphabet[k] as char }
                })
                .collect();
            cases.push(s);
        }
        cases.push("[".repeat(600) + &"]".repeat(600));
        cases.push("]".repeat(5000) + &"[".repeat(501));
        cases.push(format!("{}\n{}", "x".repeat(10_001), "y".repeat(5000)));
        // Aux bords de la ligne trop longue (10 000 octets saut de ligne compris).
        for n in [9_998, 9_999, 10_000, 10_001, 10_002] {
            let line = "x".repeat(n);
            cases.push(format!("ab\n{line}\ncd\n{}", "e\n".repeat(3000)));
            cases.push(format!("{}{line}", "e\n".repeat(3000)));
            cases.push(format!("{}{line}\n", "e\n".repeat(3000)));
            cases.push(format!("{line}\n{}", "e\n".repeat(3000)));
        }
        cases.push("<?php\nfunction f() { return [1, (2)]; }\n".repeat(200));
        for c in &cases {
            assert_eq!(super::simplified_reason(c), super::simplified_reason_bytewise(c), "{}", &c[..40]);
        }
        assert!(cases.iter().any(|c| super::simplified_reason(c) == Some(super::Simplified::DeepNesting)));
        assert!(cases.iter().any(|c| super::simplified_reason(c).is_none()));
    }

    /// Texte et longueur d'une ligne : les mêmes lus dans un morceau de la corde ou caractère
    /// par caractère (lignes à cheval sur deux morceaux, longues, `\r\n`, `\r` seul, accents).
    #[test]
    fn line_text_and_len_match_char_by_char() {
        use crate::Language;
        let mut text = String::new();
        for k in 0..2000 {
            text.push_str(&"é".repeat(k % 13));
            text.push_str(&"x".repeat((k * 7) % 900));
            text.push_str(["\n", "\r\n", "\r", "\n"][k % 4]);
        }
        let doc = super::Document::new(&text, Language::Php);
        for l in 0..doc.len_lines() + 1 {
            let slice = if l < doc.len_lines() { doc.rope.line(l) } else { doc.rope.slice(0..0) };
            let mut n = slice.len_chars();
            if n > 0 && slice.char(n - 1) == '\n' {
                n -= 1;
                if n > 0 && slice.char(n - 1) == '\r' {
                    n -= 1;
                }
            }
            assert_eq!(doc.line_len(l), n, "ligne {l}");
            assert_eq!(doc.line_text(l), slice.slice(..n).to_string(), "ligne {l}");
        }
    }

    /// La frappe dans le code laisse les indentations ; un saut de ligne, une frappe dans
    /// l'indentation ou sur une ligne vide, une annulation, non.
    #[test]
    fn indents_same_since_typing_in_code() {
        use crate::Language;
        let mut doc = super::Document::new("<?php\nfunction f() {\n    $a = 1;\n\n}\n", Language::Php);
        let v0 = doc.version();
        let at = doc.pos(2, 8);
        doc.set_cursor(at, false);
        doc.type_text("2");
        doc.type_text("3");
        assert!(doc.indents_same_since(v0));
        doc.backspace(false);
        assert!(doc.indents_same_since(v0));
        let v1 = doc.version();
        // Dans l'indentation : elle change.
        let at = doc.pos(2, 2);
        doc.set_cursor(at, false);
        doc.type_text("x");
        assert!(!doc.indents_same_since(v0) && !doc.indents_same_since(v1));
        let v2 = doc.version();
        assert!(doc.indents_same_since(v2));
        // Une ligne vide qui ne l'est plus.
        let at = doc.pos(3, 0);
        doc.set_cursor(at, false);
        doc.type_text("y");
        assert!(!doc.indents_same_since(v2));
        let v3 = doc.version();
        // Un saut de ligne.
        let at = doc.pos(2, 6);
        doc.set_cursor(at, false);
        doc.type_text("\n");
        assert!(!doc.indents_same_since(v3));
        let v4 = doc.version();
        // Annuler : par prudence, tout est à revoir.
        doc.undo();
        assert!(!doc.indents_same_since(v4));
    }

    #[test]
    fn mapper_matches_map_pos() {
        use super::{Mapper, map_pos};
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..300 {
            let mut mapping = Vec::new();
            let mut at = 0;
            for _ in 0..rnd(60) {
                at += rnd(4);
                let len = rnd(3);
                mapping.push((at..at + len, rnd(4)));
                at += len;
            }
            let m = Mapper::new(&mapping);
            for pos in 0..at + 3 {
                assert_eq!(m.map(&mapping, pos), map_pos(&mapping, pos), "{mapping:?} @ {pos}");
            }
        }
    }

    use super::*;

    fn doc(text: &str) -> Document {
        Document::new(text, Language::Php)
    }

    /// Un mot borné : le même que word_at quand il est court, None quand il est trop long.
    #[test]
    fn word_at_most_bounds_long_words() {
        let d = Document::new("foo bar_baz.qux", Language::Plain);
        for pos in 0..=d.rope.len_chars() {
            assert_eq!(d.word_at_most(pos, 80), Some(d.word_at(pos)), "{pos}");
        }
        assert_eq!(d.word_at(5), 4..11);
        assert_eq!(d.word_at(3), 0..3);
        let long = Document::new(&"x".repeat(100_000), Language::Plain);
        assert_eq!(long.word_at_most(50_000, 80), None);
        assert_eq!(long.word_at(50_000), 0..100_000);
    }

    /// La coloration d'une partie de ligne est celle de la ligne entière, coupée.
    #[test]
    fn highlight_cols_matches_whole_line() {
        let d = Document::new("<?php $a = \"héllo\"; /* c */ foo($a, 42); $b = 'x';", Language::Php);
        let whole = d.highlight_lines(0..1).pop().unwrap();
        let len = d.line_len(0);
        for (a, b) in [(0, len), (6, 20), (13, 30), (0, 5), (len - 3, len + 10)] {
            let part = d.highlight_cols(0, a..b);
            let want: Vec<_> = whole.iter().filter(|s| s.1 > a && s.0 < b.min(len)).map(|s| (s.0.max(a), s.1.min(b.min(len)), s.2)).collect();
            assert_eq!(part, want, "{a}..{b}");
        }
        assert_eq!(d.line_slice(0, 6..8), "$a");
        assert_eq!(d.line_slice(0, len - 2..len + 50), "';");
        assert_eq!(d.line_slice(9, 0..5), "");
    }

    /// Déplacements, sélection, frappe et annulation sur des lignes de graphèmes difficiles
    /// (zalgo, droite-à-gauche, emoji composés, combinants) et sur une ligne de 2 Mo : jamais de
    /// coupure au milieu d'un caractère.
    #[test]
    fn editing_odd_unicode_and_huge_lines() {
        let zalgo = "Z\u{334}\u{321}\u{322}a\u{337}l עברית ومرحبا 👩\u{200d}👩\u{200d}👧 🇫🇷 e\u{301}\u{302} 日本 \u{200b}\u{202e}x\u{202c}\t\u{7}";
        let text = format!("{zalgo}\n{zalgo}\r\n{}\n", "x".repeat(2 << 20));
        let mut d = Document::new(&text, Language::Plain);
        d.set_wrap(Some(120));
        for line in 0..d.len_lines() {
            let len = d.line_len(line);
            for col in [0, 1, 2, 3, 5, 8, 13, len / 2, len.saturating_sub(1), len] {
                let v = d.visual_col(line, col);
                assert!(d.col_from_visual(line, v) <= len);
                let pos = d.pos(line, col);
                d.set_cursor(pos, false);
                for m in [Move::Right, Move::WordRight, Move::Down, Move::End, Move::Left, Move::WordLeft, Move::Up, Move::Home] {
                    d.move_sels(m, false);
                    d.move_sels(m, true);
                }
            }
        }
        d.set_cursor(d.pos(0, 7), false);
        d.type_text("é👍");
        d.backspace(false);
        d.set_cursor(d.pos(2, 1 << 20), false);
        d.type_text("abc");
        d.select_all();
        d.type_text("z");
        assert_eq!(d.rope.to_string(), "z");
        while d.undo() {}
        assert_eq!(d.rope.to_string(), text);
    }

    /// Fichier pathologique : ouvert en texte brut, sans analyse ; édition, annulation et
    /// enregistrement rendent les octets tels quels (la coupure n'est qu'un affichage).
    #[test]
    fn pathological_files_open_simplified() {
        assert_eq!(simplified_reason("short"), None);
        let normal: String = (0..2000).map(|i| format!("function f{i}() {{ return [{i}]; }}\n")).collect();
        assert_eq!(simplified_reason(&normal), None);
        let minified = format!("var a={};", "x".repeat(20_000));
        assert_eq!(simplified_reason(&minified), Some(Simplified::LongLines));
        let deep = format!("{}{}", "[\n".repeat(3000), "]\n".repeat(3000));
        assert_eq!(simplified_reason(&deep), Some(Simplified::DeepNesting));

        let dir = std::env::temp_dir().join(format!("tenet-simplified-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.min.js");
        let text = format!("{minified}\r\nfunction(){{}}\n");
        std::fs::write(&path, &text).unwrap();
        for mut d in [Document::open(&path).unwrap(), Document::open_plain(&path).unwrap()] {
            assert_eq!(d.simplified, Some(Simplified::LongLines));
            assert!(d.outline().is_empty() && d.fold_range(0).is_none() && d.syntax_errors().is_empty());
            d.set_wrap(Some(120));
            assert!(d.line_rows(0) > 100);
            d.set_cursor(d.pos(0, 10_000), false);
            d.type_text("ab");
            d.move_sels(Move::Down, false);
            d.type_text("c");
            while d.undo() {}
            assert_eq!(d.rope.to_string(), text);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Le texte seul, puis l'analyse faite ailleurs : même résultat qu'une ouverture complète,
    /// le document reste enregistré ; tapé entre-temps, il est réanalysé tel quel.
    #[test]
    fn plain_document_adopts_syntax_parsed_elsewhere() {
        let dir = std::env::temp_dir().join(format!("tenet-adopt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.php");
        std::fs::write(&path, "<?php\nclass A {\n    function f() {}\n}\n").unwrap();
        let mut plain = Document::open_plain(&path).unwrap();
        assert!(plain.awaits_syntax() && plain.tree().is_none() && plain.outline().is_empty());
        assert_eq!(plain.language, Language::Php);
        let mut parsed = Document::open(&path).unwrap();
        parsed.outline();
        let v = plain.version();
        plain.adopt_syntax(parsed);
        assert!(!plain.awaits_syntax() && plain.tree().is_some() && !plain.is_dirty());
        assert!(plain.version() > v);
        assert_eq!(plain.outline().len(), Document::open(&path).unwrap().outline().len());
        // Une frappe avant l'arrivée de l'analyse : réanalysé avec le texte tapé.
        let mut typed = Document::open_plain(&path).unwrap();
        typed.set_cursor(typed.rope.len_chars(), false);
        typed.type_text("function g() {}\n");
        typed.adopt_syntax(Document::open(&path).unwrap());
        assert!(typed.is_dirty() && typed.outline().iter().any(|i| i.name == "g"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wrapped_rows_follow_edits_and_folds() {
        // Ligne 1 : 19 caractères coupés en 2 rangées à 12 colonnes.
        let mut d = Document::new("a\naaaa bbbb cccc dddd\nb\nc\n", Language::Plain);
        assert_eq!(d.visible_vrows(), d.visible_lines());
        d.set_wrap(Some(12));
        assert_eq!(d.line_rows(1), 2);
        assert_eq!(d.visible_vrows(), 6);
        assert_eq!(d.line_to_vrow(2), 3);
        assert_eq!(d.vrow_to_line(2), (1, 1));
        assert_eq!(d.vrow_to_line(3), (2, 0));
        // Une saisie qui allonge la ligne 0 n'invalide qu'elle.
        d.set_cursor(1, false);
        d.type_text(" xxxx yyyy zzzz");
        assert_eq!(d.line_rows(0), 2);
        assert_eq!(d.visible_vrows(), 7);
        // Annuler retire les rangées.
        d.undo();
        assert_eq!(d.line_rows(0), 1);
        assert_eq!(d.visible_vrows(), 6);
        // Un repli cache les rangées de ses lignes.
        d.folds = vec![(0, 1)];
        assert_eq!(d.visible_vrows(), 4);
        assert_eq!(d.line_to_vrow(2), 1);
        assert_eq!(d.line_to_vrow(1), 0);
        assert_eq!(d.vrow_to_line(1), (2, 0));
        d.folds.clear();
        d.set_wrap(None);
        assert_eq!(d.line_rows(1), 1);
        assert_eq!(d.vrow_to_line(2), (2, 0));
    }

    #[test]
    fn moves_by_visual_rows_when_wrapped() {
        let mut d = Document::new("aaaa bbbb cccc dddd\nxy\n", Language::Plain);
        d.set_wrap(Some(12));
        // Colonne 2 de la rangée 0 → rangée 1 (retrait 2) : colonne d'écran 2 = début de « cccc ».
        d.set_cursor(2, false);
        d.move_sels(Move::Down, false);
        assert_eq!(d.primary().head, 10);
        d.move_sels(Move::Down, false);
        assert_eq!(d.line_col(d.primary().head).0, 1);
        d.move_sels(Move::Up, false);
        d.move_sels(Move::Up, false);
        assert_eq!(d.primary().head, 2);
        // Fin : d'abord la fin de la rangée affichée (avant la coupure), puis de la ligne.
        d.move_sels(Move::End, false);
        assert_eq!(d.primary().head, 9);
        d.move_sels(Move::End, false);
        assert_eq!(d.primary().head, 19);
        d.set_cursor(13, false);
        d.move_sels(Move::Home, false);
        assert_eq!(d.primary().head, 10);
        d.move_sels(Move::Home, false);
        assert_eq!(d.primary().head, 0);
        d.set_cursor(13, false);
        d.move_sels(Move::End, false);
        assert_eq!(d.primary().head, 19);
        // Sans retour à la ligne : par lignes, comme avant.
        d.set_wrap(None);
        d.set_cursor(2, false);
        d.move_sels(Move::Down, false);
        assert_eq!(d.line_col(d.primary().head), (1, 2));
    }

    #[test]
    fn column_selection_clamps_short_lines() {
        let mut d = doc("abcdef\nab\n\tcdef\nabcdef");
        // Colonnes visuelles 1 à 4 sur les lignes 0 à 3.
        d.select_column((0, 1), (3, 4));
        assert_eq!(d.sels.len(), 4);
        let texts: Vec<String> = d.sels.iter().map(|s| d.rope.slice(s.range()).to_string()).collect();
        // Ligne courte : de la colonne 1 à sa fin ; la tabulation (colonnes 0 à 3) est prise.
        assert_eq!(texts, vec!["bcd", "b", "\t", "bcd"]);
        assert_eq!(d.line_of(d.primary().head), 3);
        // Copier donne une ligne par sélection ; coller la redistribue.
        let (copied, whole) = d.copy();
        assert!(!whole);
        assert_eq!(copied, "bcd\nb\n\t\nbcd");
        d.type_text("X");
        assert_eq!(d.rope.to_string(), "aXef\naX\nXcdef\naXef");
        d.undo();
        d.select_column((0, 1), (3, 4));
        d.paste("1\n2\n3\n4\n");
        assert_eq!(d.rope.to_string(), "a1ef\na2\n3cdef\na4ef");
        // Tout au-delà des lignes courtes : un curseur en fin de chacune.
        let mut d = doc("abcdef\nab\nabcdef");
        d.select_column((0, 4), (2, 4));
        assert_eq!(d.sels.iter().map(|s| s.head).collect::<Vec<_>>(), vec![4, 9, 14]);
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "abcef\na\nabcef");
        // Vers le haut : la principale reste sur la ligne de la tête.
        let mut d = doc("abc\nabc\nabc");
        d.select_column((2, 0), (0, 2));
        assert_eq!(d.line_of(d.primary().head), 0);
    }

    #[test]
    fn typing_over_a_selection_replaces_it_once() {
        for back in [false, true] {
            let mut d = doc("hello world");
            d.sels = vec![if back { Selection { anchor: 5, head: 0, goal: None } } else { Selection { anchor: 0, head: 5, goal: None } }];
            for c in ["b", "o", "n"] {
                d.type_text(c);
            }
            assert_eq!(d.rope.to_string(), "bon world");
            assert!(d.sels[0].is_empty() && d.sels[0].head == 3);
        }
        let mut d = doc("abc");
        d.sels = vec![Selection { anchor: 0, head: 3, goal: None }];
        d.paste("xy");
        assert_eq!(d.rope.to_string(), "xy");
        d.type_text("z");
        assert_eq!(d.rope.to_string(), "xyz");
    }

    #[test]
    fn typing_run_undoes_at_once() {
        let mut d = Document::new("", Language::Php);
        for c in ["a", "b", " ", "c", "\n", "d"] {
            d.type_text(c);
        }
        assert_eq!(d.rope.to_string(), "ab c\nd");
        d.undo();
        assert_eq!(d.rope.to_string(), "");
        d.redo();
        d.move_sels(Move::Left, false);
        d.type_text("x");
        d.undo();
        assert_eq!(d.rope.to_string(), "ab c\nd");
    }

    /// Un bloc replié se manipule comme s'il était déplié et sélectionné avec sa ligne :
    /// supprimer, copier, dupliquer, déplacer la ligne emporte le bloc ; une ligne voisine le
    /// saute d'un coup ; il reste replié.
    #[test]
    fn folded_block_moves_and_deletes_as_a_whole() {
        let src = "<?php\n$a = 1;\nfunction f() {\n    return 1;\n}\n$b = 2;\n";
        let fold = |d: &mut Document| {
            assert!(d.fold_line(2));
            assert_eq!(d.folds, vec![(2, 4)]);
        };
        let text = |d: &Document| d.rope.to_string();

        // Ctrl-Y sur la ligne repliée : le bloc part avec elle.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2) + 3, false);
        d.delete_lines();
        assert_eq!(text(&d), "<?php\n$a = 1;\n$b = 2;\n");

        // Copier sans sélection : la ligne et son bloc.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2), false);
        assert_eq!(d.copy(), ("function f() {\n    return 1;\n}\n".to_string(), true));

        // La ligne sélectionnée jusqu'au bout (devant le résumé), puis Suppr : le bloc aussi.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2), false);
        d.move_sels(Move::End, true);
        assert_eq!(d.copy().0, "function f() {\n    return 1;\n}");
        d.delete(false);
        assert_eq!(text(&d), "<?php\n$a = 1;\n\n$b = 2;\n");

        // Une sélection qui s'arrête avant la fin de la ligne ne prend pas le bloc.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2), false);
        d.set_cursor(d.line_start(2) + 8, true);
        assert_eq!(d.copy().0, "function");

        // Ctrl-D : le bloc est dupliqué, l'original reste replié.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2), false);
        d.duplicate();
        assert_eq!(text(&d), "<?php\n$a = 1;\nfunction f() {\n    return 1;\n}\nfunction f() {\n    return 1;\n}\n$b = 2;\n");
        assert_eq!(d.folds, vec![(2, 4)]);

        // Alt-Maj-↓ sur la ligne du dessus : elle saute tout le bloc, qui reste replié.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(1), false);
        d.move_lines(true);
        assert_eq!(text(&d), "<?php\nfunction f() {\n    return 1;\n}\n$a = 1;\n$b = 2;\n");
        assert_eq!(d.folds, vec![(1, 3)]);
        assert_eq!(d.line_of(d.primary().head), 4);

        // Alt-Maj-↓ sur le bloc replié : il descend en entier, toujours replié, le curseur avec.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2) + 4, false);
        d.move_lines(true);
        assert_eq!(text(&d), "<?php\n$a = 1;\n$b = 2;\nfunction f() {\n    return 1;\n}\n");
        assert_eq!(d.folds, vec![(3, 5)]);
        assert_eq!(d.line_col(d.primary().head), (3, 4));
        // Et remonte.
        d.move_lines(false);
        d.move_lines(false);
        assert_eq!(text(&d), "<?php\nfunction f() {\n    return 1;\n}\n$a = 1;\n$b = 2;\n");
        assert_eq!(d.folds, vec![(1, 3)]);

        // Alt-Maj-↑ sur la ligne du dessous : elle remonte au-dessus du bloc entier.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(5), false);
        d.move_lines(false);
        assert_eq!(text(&d), "<?php\n$a = 1;\n$b = 2;\nfunction f() {\n    return 1;\n}\n");
        assert_eq!(d.folds, vec![(3, 5)]);

        // Commenter la ligne repliée : tout le bloc, qui reste replié.
        let mut d = doc(src);
        fold(&mut d);
        d.set_cursor(d.line_start(2), false);
        d.toggle_comment();
        assert_eq!(text(&d), "<?php\n$a = 1;\n// function f() {\n//     return 1;\n// }\n$b = 2;\n");
        assert_eq!(d.folds, vec![(2, 4)]);
    }

    #[test]
    fn folding_hides_lines_and_follows_edits() {
        let src = "<?php\nclass A {\n    function f() {\n        a();\n        b();\n    }\n    function g() {\n        c();\n    }\n}\n";
        let mut d = Document::new(src, Language::Php);
        assert_eq!(d.fold_range(2), Some((2, 5)));
        assert!(d.fold_line(2));
        assert_eq!(d.visible_lines(), d.len_lines() - 3);
        assert_eq!(d.row_to_line(3), 6);
        assert_eq!(d.line_to_row(6), 3);
        assert_eq!(d.fold_placeholder(5), "…}");
        // Une ligne ajoutée au-dessus décale la région.
        d.set_cursor(d.line_end(1), false);
        d.type_text("\n");
        assert_eq!(d.folds, vec![(3, 6)]);
        // ↓ depuis l'en-tête saute la région.
        let p = d.line_start(3);
        d.set_cursor(p, false);
        d.move_sels(Move::Down, false);
        assert_eq!(d.line_of(d.primary().head), 7);
        d.unfold_all();
        d.fold_all();
        assert_eq!(d.folds.len(), 2);
        assert!(d.syntax_errors().is_empty());
        let bad = Document::new("<?php\nfunction f( {\n", Language::Php);
        assert!(!bad.syntax_errors().is_empty());
    }

    #[test]
    fn python_blocks_fold_from_header() {
        let d = Document::new("def f():\n    a = 1\n    return a\n\nx = 2\n", Language::Python);
        assert_eq!(d.fold_range(0), Some((0, 2)));
    }

    #[test]
    fn index_finds_symbols_and_defines() {
        let src = "<?php\ndefine('A_B', 'x');\ndefine('N', 3);\ndefine('P', ROOT . '/p');\ndefine('F', getenv('F'));\nclass K { function m() {} }\nfunction top() {}\n";
        let idx = crate::index::index_text(Language::Php, src);
        let names: Vec<_> = idx.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"K") && names.contains(&"m") && names.contains(&"top") && names.contains(&"A_B"));
        assert_eq!(idx.symbols.iter().find(|s| s.name == "m").unwrap().container.as_deref(), Some("K"));
        let d: Vec<_> = idx.defines.iter().map(|d| (d.name.as_str(), d.literal.clone(), d.guess)).collect();
        assert_eq!(d, vec![("A_B", Some("'x'".into()), ""), ("N", Some("3".into()), ""), ("P", None, "string"), ("F", None, "mixed")]);
    }

    #[test]
    fn brackets_pair_through_the_tree() {
        let d = Document::new("<?php\nif ($a) {\n    echo '{';\n}\n", Language::Php);
        let text = d.rope.to_string();
        let open = text.find('{').unwrap();
        let close = text.rfind('}').unwrap();
        assert_eq!(d.matching_pair(open), Some((open, close)));
        assert_eq!(d.matching_pair(close + 1), Some((open, close)));
        let q = text.find('\'').unwrap();
        assert_eq!(d.matching_pair(q), Some((q, q + 2)));
        let paren = text.find('(').unwrap();
        assert_eq!(d.matching_pair(paren), Some((paren, paren + 3)));
    }

    #[test]
    fn typing_with_multiple_cursors() {
        let mut d = doc("ab\ncd\nef");
        d.sels = vec![Selection::cursor(0), Selection::cursor(3), Selection::cursor(6)];
        d.type_text("x");
        assert_eq!(d.rope.to_string(), "xab\nxcd\nxef");
        assert_eq!(d.sels.iter().map(|s| s.head).collect::<Vec<_>>(), vec![1, 5, 9]);
        d.undo();
        assert_eq!(d.rope.to_string(), "ab\ncd\nef");
        d.redo();
        assert_eq!(d.rope.to_string(), "xab\nxcd\nxef");
    }

    #[test]
    fn newline_between_braces_opens_block() {
        let mut d = doc("<?php\nfunction f() {}");
        let p = d.rope.to_string().find('}').unwrap();
        d.set_cursor(p, false);
        d.type_text("\n");
        assert_eq!(d.rope.to_string(), "<?php\nfunction f() {\n    \n}");
        assert_eq!(d.line_col(d.primary().head), (2, 4));
    }

    #[test]
    fn auto_closes_brackets_only_when_safe() {
        let typed = |src: &str, at: usize, c: &str| {
            let mut d = Document::new(src, Language::Php);
            d.set_cursor(at, false);
            d.type_text(c);
            (d.rope.to_string(), d.primary().head)
        };
        // Fin de ligne : la paire, le curseur au milieu.
        let src = "<?php\n$a = foo\n";
        let at = src.find("foo").unwrap() + 3;
        assert_eq!(typed(src, at, "("), ("<?php\n$a = foo()\n".to_string(), at + 1));
        // Un fermant existe plus loin sur la ligne : rien n'est ajouté.
        let src = "<?php\nif (foo$x)) {\n";
        let at = src.find("$x").unwrap();
        assert_eq!(typed(src, at, "(").0, "<?php\nif (foo($x)) {\n");
        // Devant un identifiant : rien.
        let src = "<?php\n$a = $b;\n";
        let at = src.find("$b").unwrap();
        assert_eq!(typed(src, at, "[").0, "<?php\n$a = [$b;\n");
        // Devant « ; » : la paire.
        let at = src.find(";").unwrap();
        assert_eq!(typed(src, at, "[").0, "<?php\n$a = $b[];\n");
        // Dans une chaîne ou un commentaire : rien.
        let src = "<?php\n$a = 'x ';\n// note \n";
        let at = src.find("x ").unwrap() + 2;
        assert_eq!(typed(src, at, "(").0, "<?php\n$a = 'x (';\n// note \n");
        let at = src.find("note ").unwrap() + 5;
        assert_eq!(typed(src, at, "{").0, "<?php\n$a = 'x ';\n// note {\n");
        // Retour arrière entre la paire vide : les deux partent.
        let mut d = Document::new("<?php\n$a = foo\n", Language::Php);
        d.set_cursor(15, false);
        d.type_text("(");
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "<?php\n$a = foo\n");
    }

    #[test]
    fn backspace_in_indent_removes_a_tab_stop() {
        let mut d = doc("        x");
        d.set_cursor(8, false);
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "    x");
    }

    #[test]
    fn backspace_after_indent_goes_up_a_line() {
        // Ligne du dessus non vide : on rejoint sa fin.
        let mut d = doc("    a();\n    b();");
        d.set_cursor(13, false);
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "    a();b();");
        assert_eq!(d.primary().head, 8);
        // Ligne vide (indentée seulement) : on rejoint sa fin, curseur à la fin de « a(); ».
        let mut d = doc("    a();\n    ");
        d.set_cursor(13, false);
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "    a();");
        // Ligne du dessus vide : elle disparaît, l'indentation reste.
        let mut d = doc("{\n\n    b();");
        d.set_cursor(7, false);
        d.backspace(false);
        assert_eq!(d.rope.to_string(), "{\n    b();");
        assert_eq!(d.primary().head, 6);
    }

    #[test]
    fn select_next_and_all_occurrences() {
        let mut d = doc("$a = $a + $a;");
        d.set_cursor(1, false);
        d.select_next_occurrence();
        assert_eq!(d.sels.len(), 1);
        d.select_next_occurrence();
        assert_eq!(d.sels.len(), 2);
        d.select_all_occurrences();
        assert_eq!(d.sels.len(), 3);
        // En PHP, le mot sous le curseur inclut le $ de la variable.
        d.type_text("$b");
        assert_eq!(d.rope.to_string(), "$b = $b + $b;");
    }

    #[test]
    fn duplicate_and_move_lines() {
        let mut d = doc("one\ntwo\nthree");
        d.set_cursor(4, false); // « two »
        d.duplicate();
        assert_eq!(d.rope.to_string(), "one\ntwo\ntwo\nthree");
        assert_eq!(d.line_of(d.primary().head), 2);
        d.move_lines(false);
        assert_eq!(d.rope.to_string(), "one\ntwo\ntwo\nthree");
        d.set_cursor(0, false);
        d.move_lines(true);
        assert_eq!(d.rope.to_string(), "two\none\ntwo\nthree");
    }

    #[test]
    fn comment_toggle() {
        let mut d = Document::new("a();\n  b();", Language::JavaScript);
        d.select_all();
        d.toggle_comment();
        assert_eq!(d.rope.to_string(), "// a();\n//   b();");
        d.select_all();
        d.toggle_comment();
        assert_eq!(d.rope.to_string(), "a();\n  b();");
    }

    #[test]
    fn php_outline_and_separators() {
        let src = "<?php\nclass A {\n    public function one() {}\n\n    /** doc */\n    public function two() {}\n}\nfunction three() {}\n";
        let mut d = doc(src);
        let names: Vec<String> = d.outline().iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["A", "one", "two", "three"]);
        // Pas de séparateur au-dessus de one (première du bloc) ; au-dessus du doc de two.
        assert_eq!(d.separator_lines(), vec![4, 7]);
    }

    /// La structure recalculée en reprenant le parcours précédent est celle d'un calcul neuf,
    /// modification après modification (ajouts, suppressions, méthodes créées ou cassées) : sur
    /// le même arbre et, si `fresh_parse`, sur celui d'une analyse neuve du texte (sur un vrai
    /// fichier, la reprise sur erreur d'une analyse incrémentale peut donner un autre arbre
    /// qu'une analyse neuve : seule la première comparaison y vaut).
    fn incremental_outline_matches(src: &str, lang: Language, steps: usize) {
        incremental_outline_matches_with(src, lang, steps, true);
    }

    fn incremental_outline_matches_with(src: &str, lang: Language, steps: usize, fresh_parse: bool) {
        let key = |d: &mut Document| d.outline().iter().map(|i| (i.kind, i.name.clone(), i.line, i.top_line, i.end_line, i.depth)).collect::<Vec<_>>();
        let mut d = Document::new(src, lang);
        key(&mut d);
        let inserts = ["x", "\n", "}", "{", "function f() {}\n", "/** c */\n", "class K { function m() {} }\n", "  ", "'", "/*", "*/", "def g():\n    pass\n"];
        // Pseudo-hasard reproductible.
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        for _ in 0..steps {
            let len = d.rope.len_chars();
            let at = next(len + 1);
            if next(3) == 0 && len > 0 {
                let end = (at + 1 + next(40)).min(len);
                d.apply(vec![(at.min(end)..end, String::new())], Kind::Other);
            } else {
                let text = inserts[next(inserts.len())];
                d.apply(vec![(at..at, text.to_string())], Kind::Other);
            }
            let got = key(&mut d);
            let same_tree: Vec<_> = {
                let mut items = crate::outline::outline(d.syntax.as_ref().unwrap(), &d.rope);
                items.sort_by_key(|i| i.line);
                items.into_iter().map(|i| (i.kind, i.name, i.line, i.top_line, i.end_line, i.depth)).collect()
            };
            assert_eq!(got, same_tree, "même arbre, après modification :\n{}", d.rope);
            if fresh_parse {
                let fresh = key(&mut Document::new(&d.rope.to_string(), lang));
                assert_eq!(got, fresh, "après modification :\n{}", d.rope);
            }
        }
    }

    #[test]
    fn incremental_outline() {
        let mut php = String::from("<?php\n");
        for c in 0..3 {
            php.push_str(&format!("/** doc */\nclass C{c} {{\n"));
            for m in 0..6 {
                php.push_str(&format!("    // m\n    public function m{m}($a) {{\n        if ($a) {{ foreach ($a as $x) {{ echo $x . 'abc'; $y = [1, 2, 3]; }} }}\n        return function () {{ return 1; }};\n    }}\n\n"));
            }
            php.push_str("}\n");
        }
        incremental_outline_matches(&php, Language::Php, 300);
        let mut py = String::new();
        for c in 0..3 {
            py.push_str(&format!("class C{c}:\n"));
            for m in 0..5 {
                py.push_str(&format!("    @dec\n    def m{m}(self, a):\n        for x in a:\n            print(x, [1, 2, 3])\n        return a\n\n"));
            }
        }
        incremental_outline_matches(&py, Language::Python, 200);
    }

    /// Même vérification sur un vrai fichier : TENET_OUTLINE_FILE=a.php cargo test -p
    /// tenet-core incremental_outline_real -- --ignored
    #[test]
    #[ignore]
    fn incremental_outline_real() {
        let Ok(path) = std::env::var("TENET_OUTLINE_FILE") else { return };
        let text = std::fs::read_to_string(&path).unwrap();
        // Au-delà, la structure se calcule sur un autre fil : celle rendue date d'avant.
        assert!(text.len() <= ASYNC_OUTLINE_BYTES, "fichier trop gros pour ce test");
        incremental_outline_matches_with(&text, Language::from_path(std::path::Path::new(&path)), 150, false);
    }

    #[test]
    fn surround_selection() {
        let mut d = Document::new("a = foo;\n", Language::JavaScript);
        d.sels = vec![Selection::new(4, 7)];
        d.type_text("\"");
        assert_eq!(d.rope.to_string(), "a = \"foo\";\n");
        assert_eq!((d.sels[0].start(), d.sels[0].end()), (5, 8));
        d.type_text("(");
        assert_eq!(d.rope.to_string(), "a = \"(foo)\";\n");
        // Une sélection déjà entre guillemets en change.
        let mut d = Document::new("x('it\\'s');", Language::JavaScript);
        d.sels = vec![Selection::new(2, 9)];
        d.type_text("\"");
        assert_eq!(d.rope.to_string(), "x(\"it's\");");
        // « { » sur des lignes entières : un bloc.
        let mut d = Document::new("if (a)\n    f();\n    g();\n", Language::Php);
        d.sels = vec![Selection::new(7, 25)];
        d.type_text("{");
        assert_eq!(d.rope.to_string(), "if (a)\n    {\n        f();\n        g();\n    }\n");
        assert_eq!(d.rope.slice(d.sels[0].start()..d.sels[0].end()).to_string(), "        f();\n        g();");
        // Désactivé : la sélection est remplacée.
        let mut d = Document::new("abc", Language::Plain);
        d.surround = false;
        d.sels = vec![Selection::new(0, 3)];
        d.type_text("(");
        assert_eq!(d.rope.to_string(), "(");
    }

    #[test]
    fn string_manipulation_on_selections() {
        use crate::strmanip::Op;
        let mut d = Document::new("$userName = 1;\n$b = 7;\n", Language::Php);
        d.set_cursor(3, false);
        assert!(d.string_op(Op::Snake, 0));
        assert_eq!(d.rope.to_string(), "$user_name = 1;\n$b = 7;\n");
        // Une suite sur deux curseurs.
        let a = d.rope.to_string().find('1').unwrap();
        let b = d.rope.to_string().find('7').unwrap();
        d.sels = vec![Selection::new(a, a), Selection::new(b, b)];
        assert!(d.string_op(Op::Sequence, 0));
        assert_eq!(d.rope.to_string(), "$user_name = 1;\n$b = 2;\n");
        // Trier tout le fichier (la dernière ligne vide reste en place).
        let mut d = Document::new("b\na\nc\n", Language::Plain);
        assert!(d.string_op(Op::SortAsc, 0));
        assert_eq!(d.rope.to_string(), "a\nb\nc\n");
        // Décrémenter un nombre négatif sous le curseur, pas une soustraction.
        let mut d = Document::new("x = -3; y = a-3;", Language::Plain);
        d.set_cursor(5, false);
        d.string_op(Op::Decrement, 0);
        assert_eq!(d.rope.to_string(), "x = -4; y = a-3;");
    }

    #[test]
    fn reindent_braces() {
        let src = "<?php\nfunction f($a) {\nif ($a) {\n$s = 'x {';\n/* {\n   } */\nreturn $this\n->foo(1,\n2);\n}\n}\n?>\n<div>\n  <p>{x}</p>\n</div>\n";
        let mut d = Document::new(src, Language::Php);
        d.reindent(false).unwrap();
        assert_eq!(
            d.rope.to_string(),
            "<?php\nfunction f($a) {\n    if ($a) {\n        $s = 'x {';\n        /* {\n   } */\n        return $this\n            ->foo(1,\n                2);\n    }\n}\n?>\n<div>\n  <p>{x}</p>\n</div>\n"
        );
    }

    #[test]
    fn expand_join_and_case() {
        let mut d = Document::new("<?php\nfoo('abc', $x + 1);\n", Language::Php);
        d.set_cursor(12, false); // dans abc
        let steps: Vec<String> = (0..4)
            .map(|_| {
                d.expand_selection();
                d.rope.slice(d.primary().start()..d.primary().end()).to_string()
            })
            .collect();
        assert_eq!(steps[0], "abc");
        assert_eq!(steps[1], "'abc'");
        assert!(steps[2] == "'abc', $x + 1" || steps[2] == "('abc', $x + 1)", "{steps:?}");
        let mut d = Document::new("a = [\n    1,\n    2\n];\n", Language::Plain);
        d.set_cursor(0, false);
        d.sels = vec![Selection::new(0, d.line_start(3))];
        d.join_lines();
        assert_eq!(d.rope.to_string(), "a = [1, 2];\n");
        let mut d = Document::new("hello World", Language::Plain);
        d.set_cursor(1, false);
        d.toggle_case();
        assert_eq!(d.rope.to_string(), "HELLO World");
    }

    #[test]
    fn member_around_the_cursor() {
        let mut d = doc("<?php\nclass A {\n    /** doc */\n    public function one() {\n        return 1;\n    }\n\n    public function two() {}\n}\n");
        assert_eq!(d.member_at(4), Some((2, 5)));
        assert_eq!(d.member_at(2), Some((2, 5)));
        assert_eq!(d.member_at(6), None);
        assert_eq!(d.member_at(7), Some((7, 7)));
        assert_eq!(d.member_at(1), None);
    }

    #[test]
    fn highlight_after_incremental_edit() {
        let mut d = doc("<?php\n$x = 1;\n");
        d.set_cursor(d.rope.len_chars(), false);
        d.type_text("// note\n");
        let hl = d.highlight_lines(0..d.len_lines());
        assert!(hl[2].iter().any(|(_, _, h)| *h == Highlight::Comment));
        // La variable entière, `$` compris, d'une seule couleur.
        assert!(hl[1].contains(&(0, 2, Highlight::PhpVariable)), "{:?}", hl[1]);
    }

    #[test]
    fn php_tag_interpolation_and_sql_in_strings() {
        let d = doc("<?php\n$sql = \"SELECT id FROM clients WHERE name = '$name'\";\n$s = \"bonjour $name\";\n");
        let hl = d.highlight_lines(0..d.len_lines());
        assert_eq!(hl[0], vec![(0, 5, Highlight::PhpTag)]);
        let at = |line: usize, col: usize| hl[line].iter().find(|(a, b, _)| *a <= col && col < *b).map(|s| s.2);
        // « SELECT » et « FROM » en mots-clés SQL, « clients » reste une chaîne.
        assert_eq!(at(1, 8), Some(Highlight::SqlKeyword));
        assert_eq!(at(1, 18), Some(Highlight::SqlKeyword));
        assert_eq!(at(1, 24), Some(Highlight::SqlString));
        // Variable interpolée : en entier, dans les deux chaînes.
        let line2 = "$s = \"bonjour $name\";";
        let dollar = line2.rfind('$').unwrap();
        assert_eq!(at(2, dollar), Some(Highlight::PhpVariable));
        assert_eq!(at(2, dollar + 3), Some(Highlight::PhpVariable));
        // Une chaîne qui n'est pas une requête : pas de SQL.
        assert_eq!(at(2, 9), Some(Highlight::String));
        // Littéral et paramètre dans la requête : leurs propres couleurs.
        let l1 = "$sql = \"SELECT id FROM clients WHERE name = '$name'\";";
        assert_eq!(at(1, l1.find("= '").unwrap() + 2), Some(Highlight::SqlLiteral));
        assert_eq!(at(1, l1.find("$name").unwrap() + 1), Some(Highlight::PhpVariable));
        // Les requêtes du fichier, et leurs interpolations à masquer.
        let found = d.sql_strings();
        assert_eq!(found.len(), 1);
        let src = d.rope.to_string();
        assert_eq!(&src[found[0].content.clone()], "SELECT id FROM clients WHERE name = '$name'");
        assert_eq!(found[0].holes.iter().map(|h| &src[h.clone()]).collect::<Vec<_>>(), vec!["$name"]);
        assert!(found[0].partial);
        // Heredoc : COUNT() est une fonction, :id un paramètre.
        let d = doc("<?php\n$q = <<<SQL\n    SELECT COUNT(*) FROM t\n    WHERE id = :id\nSQL;\n");
        let hl = d.highlight_lines(0..d.len_lines());
        let at = |line: usize, col: usize| hl[line].iter().find(|(a, b, _)| *a <= col && col < *b).map(|s| s.2);
        assert_eq!(at(2, 4), Some(Highlight::SqlKeyword));
        assert_eq!(at(2, 11), Some(Highlight::SqlFunction));
        assert_eq!(at(3, 15), Some(Highlight::SqlParam));
        let found = d.sql_strings();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(d.rope.to_string()[found[0].content.clone()].trim().starts_with("SELECT COUNT(*)"));
        assert!(!found[0].partial);
        // Concaténée : partielle.
        let d = doc("<?php\n$q = \"SELECT * FROM t WHERE \" . $cond;\n$q .= \" AND x = 1\";\n");
        let found = d.sql_strings();
        assert!(found.iter().all(|f| f.partial), "{found:?}");
    }
}

#[cfg(test)]
mod reindent_real {
    /// `TENET_REINDENT=a.php:b.js cargo test -p tenet-core reindent_real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn reindent_real_files() {
        let Ok(paths) = std::env::var("TENET_REINDENT") else { return };
        for p in paths.split(':') {
            let src = std::fs::read_to_string(p).unwrap();
            let mut d = super::Document::new(&src, crate::Language::from_path(std::path::Path::new(p)));
            let n = d.reindent(false);
            let after = d.rope.to_string();
            let changed: Vec<(usize, &str, &str)> = src.lines().zip(after.lines()).enumerate().filter(|(_, (a, b))| a != b).map(|(i, (a, b))| (i + 1, a, b)).take(6).collect();
            println!("{p}: {n:?} lignes changées sur {}", src.lines().count());
            for (i, a, b) in changed {
                println!("  {i}: {a:?}\n   → {b:?}");
            }
        }
    }
}

#[cfg(test)]
mod reload_tests {
    use super::*;

    /// Annuler jusqu'au texte ouvert : le document n'est plus modifié ; refaire : il l'est.
    #[test]
    fn undoing_back_to_the_saved_text_is_clean() {
        let mut d = Document::new("abc\n", Language::Plain);
        d.set_cursor(3, false);
        d.type_text("d");
        d.seal_history();
        d.type_text("e");
        assert!(d.is_dirty());
        while d.undo() {}
        assert_eq!(d.rope.to_string(), "abc\n");
        assert!(!d.is_dirty());
        d.redo();
        assert!(d.is_dirty());
        // Même longueur, autre texte : modifié.
        let mut d = Document::new("abc", Language::Plain);
        d.set_cursor(0, false);
        d.type_text("x");
        d.set_cursor(4, false);
        d.backspace(false);
        assert_eq!(d.rope.len_bytes(), 3);
        assert!(d.is_dirty());
    }

    #[test]
    fn reload_replaces_only_the_changed_middle() {
        let mut d = Document::new("un\ndeux\ntrois\n", Language::Plain);
        let end = d.rope.len_chars();
        d.set_cursor(end, false);
        assert!(d.reload_from("un\nDEUX!\ntrois\n"));
        assert_eq!(d.rope.to_string(), "un\nDEUX!\ntrois\n");
        assert!(!d.is_dirty());
        assert!(!d.reload_from("un\nDEUX!\ntrois\n"));
    }

    #[test]
    fn reload_edit_bounds() {
        let r = Rope::from_str("aéb");
        assert_eq!(reload_edit(&r, "aéb"), None);
        assert_eq!(reload_edit(&r, "aéXb"), Some((2..2, "X".into())));
        assert_eq!(reload_edit(&r, "ab"), Some((1..2, String::new())));
        assert_eq!(reload_edit(&r, ""), Some((0..3, String::new())));
        assert_eq!(reload_edit(&Rope::from_str(""), "xy"), Some((0..0, "xy".into())));
        // Préfixe et suffixe qui se chevaucheraient : « aa » → « aaa ».
        assert_eq!(reload_edit(&Rope::from_str("aa"), "aaa"), Some((2..2, "a".into())));
    }

    #[test]
    fn replace_with_keeps_cursor_and_advances_version() {
        let mut d = Document::new("un\ndeux\ntrois\n", Language::Plain);
        d.path = Some(PathBuf::from("/x/a.txt"));
        d.set_cursor(9, false);
        d.type_text("!");
        let v = d.version();
        d.replace_with(Document::new("court", Language::Plain));
        assert_eq!(d.rope.to_string(), "court");
        assert!(d.version() > v);
        assert!(!d.is_dirty());
        assert_eq!(d.path.as_deref(), Some(Path::new("/x/a.txt")));
        assert!(d.primary().head <= 5);
        assert!(!d.undo());
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    /// Deux vues du même texte : une frappe dans l'une décale les curseurs et les replis de
    /// l'autre ; l'échange rend à chacune les siens.
    #[test]
    fn other_views_follow_edits() {
        let mut d = Document::new("a\nb\nc\nd\ne\n", Language::Plain);
        d.set_cursor(4, false); // début de « c »
        d.add_view(7);
        d.folds = vec![(3, 4)];
        d.set_cursor(0, false);
        d.type_text("xy\n");
        // La vue rangée : son curseur a suivi (3 caractères insérés avant lui).
        assert!(d.swap_view(7));
        assert_eq!(d.primary().head, 7);
        assert!(d.folds.is_empty());
        // Retour : la vue active retrouve son curseur et son repli (décalé d'une ligne).
        assert!(d.swap_view(7));
        assert_eq!(d.primary().head, 3);
        assert_eq!(d.folds, vec![(4, 5)]);
        // Annuler décale aussi l'autre vue.
        d.undo();
        d.swap_view(7);
        assert_eq!(d.primary().head, 4);
        d.remove_view(7);
        assert!(!d.swap_view(7));
    }

    /// Chaque vue garde ses rangées (sa largeur), tenues à jour par les modifications de l'autre.
    #[test]
    fn other_views_keep_their_wrap() {
        let line = "mot ".repeat(30);
        let mut d = Document::new(&format!("{line}\n{line}\n"), Language::Plain);
        d.set_wrap(Some(40));
        d.add_view(1);
        d.swap_view(1);
        d.set_wrap(Some(60));
        d.swap_view(1);
        assert_eq!(d.wrap_width(), Some(40));
        d.set_cursor(0, false);
        d.type_text(&format!("{line}\n"));
        d.swap_view(1);
        assert_eq!(d.wrap_width(), Some(60));
        let rows = d.visible_vrows();
        d.set_wrap(None);
        d.set_wrap(Some(60));
        assert_eq!(d.visible_vrows(), rows);
    }

    #[test]
    fn rainbow_brackets_follow_depth() {
        use crate::syntax::Highlight as H;
        let levels = |src: &str, lang: Language, line: usize| -> Vec<(char, H)> {
            let doc = Document::new(src, lang);
            let mut spans = doc.highlight_lines(line..line + 1);
            doc.rainbow_brackets(line..line + 1, &mut spans);
            let text = doc.line_text(line);
            spans[0].iter().filter(|s| matches!(s.2, H::Bracket1 | H::Bracket2 | H::Bracket3 | H::Bracket4)).map(|s| (text.chars().nth(s.0).unwrap(), s.2)).collect()
        };
        // PHP : la fonction (1), son corps (1), l'appel (2), le tableau (3)… ; la chaîne non.
        let src = "<?php\nfunction f($a) { g([1, h(2)], '(x)'); }\n";
        assert_eq!(
            levels(src, Language::Php, 1),
            vec![('(', H::Bracket1), (')', H::Bracket1), ('{', H::Bracket1), ('(', H::Bracket2), ('[', H::Bracket3), ('(', H::Bracket4), (')', H::Bracket4), (']', H::Bracket3), (')', H::Bracket2), ('}', H::Bracket1)]
        );
        // Le cinquième niveau reprend la première couleur.
        let deep = levels("x = ((((((1))))))\n", Language::Python, 0);
        assert_eq!(deep[4], ('(', H::Bracket1));
        assert_eq!(deep.len(), 12);
        // JavaScript : `${…}` n'est pas une paire, son `}` reste sans couleur de profondeur.
        let js = levels("const s = `a${(b)}`;\n", Language::JavaScript, 0);
        assert_eq!(js, vec![('(', H::Bracket1), (')', H::Bracket1)]);
    }
}
