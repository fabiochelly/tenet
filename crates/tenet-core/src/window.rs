//! Gros fichiers : l'arbre syntaxique d'une fenêtre seulement.
//!
//! Un arbre Tree-sitter complet coûte environ 45 octets par octet de source (PHP : 450 à 540 Mo
//! pour un fichier de 10 Mo, surtout des nœuds cachés à un seul enfant de la grammaire). La
//! syntaxe d'un éditeur ne garde alors que l'arbre d'une fenêtre autour de ce que montre
//! l'éditeur : quelques centaines de Ko, analysés avec `Parser::set_included_ranges`, si bien que
//! les nœuds gardent leurs positions dans le fichier et que tout ce qui lit l'arbre (couleurs,
//! appariement, sélection étendue, actions…) marche tel quel dans la fenêtre. C'est le cas :
//!
//! - au-delà de [`WINDOW_BYTES`], toujours ;
//! - d'un fichier de plus de [`PARK_BYTES`] dont l'onglet est caché depuis un moment (rangé :
//!   voir `Syntax::set_shown`) ; affiché de nouveau, son arbre complet se refait sur un autre fil
//!   pendant que la fenêtre sert ;
//! - à l'ouverture d'un fichier de plus de [`FULL_OPEN_BYTES`] : la fenêtre donne les couleurs
//!   tout de suite, l'arbre complet suit de la même façon.
//!
//! En deçà de [`WINDOW_BYTES`], l'onglet affiché a donc toujours, à terme, l'arbre complet et
//! toutes les analyses du fichier entier ; seuls les onglets cachés n'en gardent qu'une fenêtre.
//!
//! **Reprendre l'analyse au milieu d'un fichier.** Une fenêtre qui commence au milieu d'une
//! classe n'est pas du PHP valable : ni `<?php`, ni `class X {`. Elle commence donc à un
//! [`Restart`] : le début d'une ligne où commence un élément d'une liste (instruction, membre de
//! classe, élément de tableau, paire JSON…), avec les **en-têtes** des blocs qui l'englobent :
//! `<?php`, `class X extends Y {`, `public function f() {`… et les déclarations d'en-tête du
//! fichier (`namespace`, `use`, `import`). L'analyseur lit ces en-têtes puis saute à la fenêtre :
//! il y est dans l'état exact de l'analyse complète, les nœuds de la fenêtre sont les mêmes, et
//! les blocs englobants y figurent, à leurs vraies lignes (défilement collant, classe courante).
//! La règle ne dépend d'aucune grammaire : les points de reprise se lisent dans les arbres.
//!
//! **Le fichier entier** (structure, erreurs de syntaxe, fins des blocs qui débordent de la
//! fenêtre, déclarations PHP) se calcule sur un autre fil morceau par morceau ([`scan`]) :
//! chaque morceau (environ [`CHUNK`]) est analysé depuis le point de reprise trouvé dans le
//! précédent, ce qu'il apprend est relevé, puis son arbre est libéré. Le pic de mémoire reste
//! celui d'un morceau ; jamais l'arbre complet n'est construit, ni à l'ouverture, ni après un
//! remplacement de tout le texte (la fenêtre se reconstruit alors depuis le dernier point de
//! reprise sûr).

use std::ops::Range;
use std::sync::Arc;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, Parser, Point, Tree};

use crate::Language;
use crate::outline::{DeclKey, OutlineItem};

/// Au-delà (octets), la syntaxe n'analyse qu'une fenêtre. 10 Mo, c'est un arbre complet
/// d'environ 450 Mo (45 à 51 octets par octet de PHP ; 4 octets pour les stubs, faits de
/// commentaires), accepté pour l'onglet affiché seulement (voir [`PARK_BYTES`]) afin d'y garder
/// toutes les analyses qui lisent l'arbre entier ; au-dessus, l'arbre complet dépasse de loin la
/// mémoire du reste de l'application, quand la fenêtre (voir [`MARGIN`]) reste vers 15 à 40 Mo.
pub const WINDOW_BYTES: usize = 10 << 20;

/// Au-delà (octets), un fichier caché depuis [`PARK_AFTER`] est rangé en fenêtre : son arbre
/// complet (45 Mo pour 1 Mo de PHP) est libéré, et refait sur un autre fil quand il revient à
/// l'écran. Dix fichiers d'1 Mo ouverts gardaient 510 Mo d'arbres.
pub const PARK_BYTES: usize = 1 << 20;

/// Le temps qu'un onglet reste caché avant d'être rangé : un aller-retour rapide entre deux
/// onglets ne refait pas l'arbre complet (une seconde de calcul pour 10 Mo).
pub const PARK_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

/// Texte (octets) des arbres complets gardés ensemble au-delà de [`PARK_BYTES`] (environ 600 Mo
/// d'arbres) : au-delà, un onglet caché est rangé sans attendre [`PARK_AFTER`].
pub const FULL_BUDGET: usize = 12 << 20;

/// Au-delà (octets), un fichier s'ouvre en fenêtre, et son arbre complet s'analyse ensuite sur
/// un autre fil : la fenêtre donne les couleurs du premier écran en quelques dizaines de ms,
/// quand l'analyse de 10 Mo prend une seconde.
pub const FULL_OPEN_BYTES: usize = 5 << 20;

#[cfg(test)]
thread_local! {
    /// Tests : un autre seuil pour ce fil (des fichiers de 3 Mo, analysés en entier bien plus
    /// vite que 6 Mo pour comparer).
    pub(crate) static TEST_WINDOW_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Le seuil [`WINDOW_BYTES`] (en test, celui que fixe le test pour son fil).
pub(crate) fn window_bytes() -> usize {
    #[cfg(test)]
    if let Some(v) = TEST_WINDOW_BYTES.with(|c| c.get()) {
        return v;
    }
    WINDOW_BYTES
}

#[cfg(test)]
thread_local! {
    /// Tests : d'autres seuils [`PARK_BYTES`] et [`FULL_OPEN_BYTES`] pour ce fil.
    pub(crate) static TEST_PARK_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(crate) static TEST_FULL_OPEN_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Le seuil [`PARK_BYTES`] (en test, celui du fil).
pub(crate) fn park_bytes() -> usize {
    #[cfg(test)]
    if let Some(v) = TEST_PARK_BYTES.with(|c| c.get()) {
        return v;
    }
    PARK_BYTES
}

/// Le seuil [`FULL_OPEN_BYTES`] (en test, celui du fil), jamais au-delà de [`window_bytes`].
pub(crate) fn full_open_bytes() -> usize {
    #[cfg(test)]
    if let Some(v) = TEST_FULL_OPEN_BYTES.with(|c| c.get()) {
        return v.min(window_bytes());
    }
    FULL_OPEN_BYTES.min(window_bytes())
}

/// Taille visée d'un morceau d'analyse (et donc l'écart entre deux points de reprise) :
/// environ 6 Mo d'arbre, libéré aussitôt. Plus petit, la fenêtre suivrait la vue de plus près,
/// mais chaque morceau relit les en-têtes de ses blocs.
pub const CHUNK: usize = 128 << 10;

/// Marge de texte analysé de part et d'autre de la vue : la fenêtre va du point de reprise qui
/// précède `vue - MARGIN` à celui qui suit `vue + MARGIN`, soit 300 à 600 Ko autour d'un écran
/// (15 à 30 Mo d'arbre). Elle est refaite, sur un autre fil, quand la vue s'approche à moins de
/// `MARGIN / 2` d'un bord : un défilement continu ne voit jamais de texte sans couleurs.
pub const MARGIN: usize = 160 << 10;

/// Corps de fenêtre au-delà duquel elle est abandonnée (un collage de plusieurs Mo y a été
/// fait) : la suivante se reconstruit autour de la vue plutôt que de réanalyser tout le collage.
/// Indépendant de [`WINDOW_BYTES`] : une fenêtre ordinaire fait 250 à 520 Ko.
pub const MAX_BODY: usize = 2 << 20;

/// Un point où l'analyse peut reprendre : un début de ligne, les en-têtes des blocs qui
/// l'englobent (plages d'octets, dans l'ordre du texte, avant `at`), et les fermants qui leur
/// manquent à cet endroit.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Restart {
    pub at: usize,
    /// Fin du texte à analyser avant `at` pour s'y arrêter : `at`, ou le début d'un séparateur
    /// qui finit la ligne précédente (`,` : une liste JSON n'admet pas de virgule finale).
    pub cut: usize,
    pub ctx: Vec<Range<usize>>,
    /// Les fermants des blocs ouverts à `at` (`}`, `]`, `)`), du plus intérieur au plus
    /// extérieur : une analyse qui s'arrête à `at` les reçoit (voir [`Span`]).
    pub closers: String,
    /// Empreinte du texte des en-têtes au moment où le point a été trouvé.
    sum: u64,
}

impl Restart {
    /// Le début du fichier.
    pub fn origin() -> Self {
        Self::default()
    }

    /// La fin du texte (`len`) : rien n'y reste ouvert.
    fn end(len: usize) -> Self {
        Self { at: len, cut: len, ..Self::default() }
    }

    /// Les plages à donner à l'analyseur pour le texte `at..end` : les en-têtes, puis ce texte.
    pub fn ranges(&self, end: usize) -> Vec<Range<usize>> {
        let mut out = self.ctx.clone();
        if end > self.at {
            out.push(self.at..end);
        }
        out
    }

    /// Le même point après une modification ; None s'il n'est plus sûr (la modification touche
    /// ses en-têtes ou sa ligne).
    pub(crate) fn shifted(&self, e: &InputEdit) -> Option<Self> {
        if self.at == 0 {
            return Some(self.clone());
        }
        if e.start_byte <= self.at && self.cut <= e.old_end_byte {
            return None;
        }
        if self.ctx.iter().any(|r| e.start_byte <= r.end && r.start <= e.old_end_byte) {
            return None;
        }
        let (at, cut) = (shift_byte(self.at, e), shift_byte(self.cut, e));
        let ctx = self.ctx.iter().map(|r| shift_byte(r.start, e)..shift_byte(r.end, e)).collect();
        Some(Self { at, cut, ctx, closers: self.closers.clone(), sum: self.sum })
    }
}

/// Un octet après une modification qui ne le contient pas (avant elle, ou après sa fin).
fn shift_byte(b: usize, e: &InputEdit) -> usize {
    if b < e.start_byte { b } else { b.max(e.old_end_byte) - e.old_end_byte + e.new_end_byte }
}

/// Une plage analysée après une modification : décalée si la modification la précède, agrandie
/// si elle la touche (le texte tapé dans la fenêtre en fait partie).
pub(crate) fn shift_range(r: &Range<usize>, e: &InputEdit) -> Range<usize> {
    if e.old_end_byte < r.start {
        return shift_byte(r.start, e)..shift_byte(r.end, e);
    }
    if e.start_byte > r.end {
        return r.clone();
    }
    let start = r.start.min(e.start_byte);
    let end = if r.end >= e.old_end_byte { shift_byte(r.end, e) } else { e.new_end_byte };
    start..end.max(start)
}

/// Trie et fusionne des plages qui se touchent.
fn merge(mut v: Vec<Range<usize>>) -> Vec<Range<usize>> {
    v.retain(|r| r.start < r.end);
    v.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// Le texte qu'analyse une fenêtre : les en-têtes de son point de départ, son corps, puis les
/// fermants qui manquent à la fin du corps, empruntés au texte qui suit.
///
/// Pourquoi emprunter : arrêtée au milieu d'un bloc, l'analyse finit sur une fin de texte
/// inattendue, et la reprise d'erreur de Tree-sitter ne sait insérer qu'un jeton manquant ;
/// dès deux blocs ouverts (une méthode dans une classe ; en JSON, dès un tableau), elle fait de
/// toute la racine un nœud ERROR, classe et blocs perdus. Avec ses fermants, la fenêtre est un
/// texte complet. Ils sont pris un octet à la fois là où ces caractères apparaissent après le
/// corps (`}` d'une méthode suivante…) : les nœuds restent dans le texte réel (on peut toujours
/// en extraire le texte), seule la fin des blocs coupés est fausse (voir `Syntax::end_of`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Span {
    pub ctx: Vec<Range<usize>>,
    pub body: Range<usize>,
    /// Octets de la fin du corps laissés hors de l'analyse (voir `Restart::cut`).
    pub trim: usize,
    pub tail: Vec<Range<usize>>,
}

impl Span {
    pub fn ranges(&self) -> Vec<Range<usize>> {
        let mut out = self.ctx.clone();
        out.push(self.body.start..self.body.end - self.trim);
        out.extend(self.tail.iter().cloned());
        out
    }

    /// Après une modification : la fenêtre décalée, si elle touche son texte (à réanalyser), et
    /// si elle est cassée (un fermant emprunté a changé : à refaire).
    pub fn shifted(&self, e: &InputEdit) -> (Span, bool, bool) {
        let hits = |r: &Range<usize>| e.start_byte <= r.end && r.start <= e.old_end_byte;
        let touched = self.ctx.iter().any(hits) || hits(&self.body);
        let trimmed = self.body.end - self.trim..self.body.end;
        let broken = self.tail.iter().chain(Some(&trimmed).filter(|r| !r.is_empty())).any(|r| e.start_byte < r.end && r.start < e.old_end_byte.max(e.start_byte + 1));
        let ctx = merge(self.ctx.iter().map(|r| shift_range(r, e)).collect());
        let body = shift_range(&self.body, e);
        let tail = self.tail.iter().map(|r| if broken { r.clone() } else { shift_byte(r.start, e)..shift_byte(r.end, e) }).collect();
        let broken = broken || ctx.last().is_some_and(|c| c.end > body.start);
        (Span { ctx, body, trim: self.trim, tail }, touched, broken)
    }
}

fn point(rope: &Rope, b: usize) -> Point {
    let b = b.min(rope.len_bytes());
    let row = rope.byte_to_line(b);
    Point::new(row, b - rope.line_to_byte(row))
}

/// Les plages en octets, comme les veut `Parser::set_included_ranges`.
pub(crate) fn ts_ranges(rope: &Rope, v: &[Range<usize>]) -> Vec<tree_sitter::Range> {
    v.iter().map(|r| tree_sitter::Range { start_byte: r.start, end_byte: r.end, start_point: point(rope, r.start), end_point: point(rope, r.end) }).collect()
}

/// Le début de la ligne de `b`, si rien d'autre que des blancs ne le précède sur sa ligne.
fn blank_line_start(rope: &Rope, b: usize) -> Option<usize> {
    let line = rope.byte_to_line(b);
    let start = rope.line_to_byte(line);
    rope.byte_slice(start..b).chars().all(|c| c == ' ' || c == '\t').then_some(start)
}

/// Les déclarations d'en-tête d'un fichier, gardées avec le contexte d'un point de reprise :
/// les analyses de la fenêtre (types, imports, inspections) y retrouvent les noms importés.
const PRELUDE: &[&str] = &["namespace_definition", "namespace_use_declaration", "import_statement", "import_from_statement", "use_declaration"];

/// Combien d'enfants d'un bloc parcourir à la recherche de déclarations d'en-tête : elles sont
/// en tête de fichier, et un fichier de 100 000 fonctions à plat n'a pas à être relu à chaque
/// point de reprise.
const PRELUDE_SCAN: usize = 64;

/// Un enfant d'en-tête d'un bloc : jeton (`{`, `[`, `<?php`, mot-clé) ou balise ouvrante.
fn header_child(n: Node) -> bool {
    (n.child_count() == 0 && !n.is_extra() && !n.is_missing()) || n.kind().ends_with("start_tag") || n.kind() == "STag"
}

/// Les plages d'en-tête de `parent` pour reprendre à son enfant de rang `ci` (qui commence à
/// `child_start` ; `ci` peut être le nombre d'enfants : reprise après le dernier).
fn header(parent: Node, ci: usize, child_start: usize, out: &mut Vec<Range<usize>>) {
    let n = parent.child_count() as usize;
    let mut lead = 0;
    while lead < n.min(ci) && parent.child(lead as u32).is_some_and(header_child) {
        lead += 1;
    }
    // Enfant désigné par un champ (le corps d'une classe) ou premier élément de la liste : tout
    // ce qui le précède dans le bloc en est l'en-tête.
    if (ci < n && parent.field_name_for_child(ci as u32).is_some()) || ci <= lead {
        out.push(parent.start_byte()..child_start);
    } else if lead > 0
        && let Some(last) = parent.child(lead as u32 - 1)
    {
        out.push(parent.start_byte()..last.end_byte());
    }
    for k in lead..ci.min(lead + PRELUDE_SCAN) {
        if let Some(c) = parent.child(k as u32)
            && PRELUDE.contains(&c.kind())
            && c.child_by_field_name("body").is_none()
            && !c.has_error()
        {
            out.push(c.byte_range());
        }
    }
}

/// Un point de reprise à `at` (début de ligne) lu dans `tree`, analysé sur `included` : les
/// en-têtes des nœuds qui contiennent `at`, restreints au texte analysé et à ce qui précède
/// `at`. `strict` : None si le chemin jusque-là passe par une erreur ou si la coupe ne se
/// referme pas proprement (l'analyse n'y est pas sûre) ; sinon, ce qui s'en lit au mieux.
fn restart_at(tree: &Tree, rope: &Rope, included: &[Range<usize>], at: usize, cut: usize, closers: String, strict: bool) -> Option<Restart> {
    let mut levels: Vec<(Node, usize, usize)> = Vec::new();
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            if strict || levels.is_empty() {
                return None;
            }
            break;
        }
        match cursor.goto_first_child_for_byte(at) {
            Some(i) => {
                let c = cursor.node();
                if c.start_byte() < at {
                    levels.push((node, i, c.start_byte()));
                    continue;
                }
                levels.push((node, i, c.start_byte()));
            }
            None => levels.push((node, node.child_count() as usize, at)),
        }
        break;
    }
    // La coupe est juste si tout se referme proprement : l'élément qui la précède est sans
    // erreur (une méthode coupée avant son corps deviendrait une déclaration sans corps, à
    // laquelle manque un `;`), et chaque bloc ouvert finit par un vrai fermant.
    let &(deepest, ci, _) = levels.last()?;
    if strict && ci > 0 && deepest.child(ci as u32 - 1).is_some_and(|p| p.has_error()) {
        return None;
    }
    for &(node, _, _) in levels.iter().skip(1).filter(|_| strict) {
        if node.child(node.child_count().saturating_sub(1) as u32).is_none_or(|last| last.is_missing() || last.is_error()) {
            return None;
        }
    }
    let mut raw = Vec::new();
    for &(node, ci, cs) in &levels {
        header(node, ci, cs, &mut raw);
    }
    let mut clipped = Vec::new();
    for r in raw {
        for inc in included {
            let (a, b) = (r.start.max(inc.start), r.end.min(inc.end).min(at));
            if a < b {
                clipped.push(a..b);
            }
        }
    }
    // Les blancs en fin d'en-tête sont ôtés jusqu'au saut de ligne : la ligne reprise apporte
    // son propre retrait (les grammaires à indentation le comptent).
    let ctx: Vec<Range<usize>> = merge(clipped)
        .into_iter()
        .map(|r| {
            let mut end = r.end;
            while end > r.start && matches!(rope.byte(end - 1), b' ' | b'\t') {
                end -= 1;
            }
            r.start..end
        })
        .filter(|r| r.start < r.end)
        .collect();
    let sum = checksum(rope, &ctx, &closers);
    Some(Restart { at, cut, ctx, closers, sum })
}

fn checksum(rope: &Rope, ctx: &[Range<usize>], closers: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    closers.hash(&mut h);
    for r in ctx {
        r.len().hash(&mut h);
        for c in rope.byte_slice(r.clone()).chunks() {
            c.hash(&mut h);
        }
    }
    h.finish()
}

/// Les fermants qui manquent à chacune des positions `at` (triées) : les jetons ouvrants
/// (`{`, `${`, `[`, `#[`, `(`) pas encore refermés, lus dans les feuilles de l'arbre (un `{` dans
/// une chaîne ou un commentaire n'en est pas un). Un sous-arbre complet sans erreur est
/// équilibré : il est sauté. Avec chacun, la coupe (voir `Restart::cut`).
fn closers_at(tree: &Tree, at: &[usize]) -> Vec<(String, usize)> {
    let mut out = Vec::with_capacity(at.len());
    let mut stack: Vec<u8> = Vec::new();
    // Le dernier jeton vu avant la position : une virgule ?
    let mut comma: Option<usize> = None;
    let mut cursor = tree.walk();
    let mut k = 0;
    let snapshot = |stack: &[u8]| stack.iter().rev().map(|&c| c as char).collect::<String>();
    'walk: loop {
        let n = cursor.node();
        while k < at.len() && n.start_byte() >= at[k] {
            out.push((snapshot(&stack), comma.unwrap_or(at[k])));
            k += 1;
        }
        if k >= at.len() {
            break;
        }
        let whole = n.end_byte() <= at[k] && !n.has_error() && cursor.depth() > 0;
        if whole || n.child_count() == 0 {
            comma = (n.kind() == "," && !n.is_missing()).then_some(n.start_byte());
        }
        if n.child_count() == 0 {
            if !n.is_named() && !n.is_missing() {
                let kind = n.kind().as_bytes();
                match (kind.first(), kind.last()) {
                    (_, Some(b'{')) => stack.push(b'}'),
                    (_, Some(b'[')) => stack.push(b']'),
                    (_, Some(b'(')) => stack.push(b')'),
                    (Some(&c @ (b'}' | b']' | b')')), _) => {
                        if stack.last() == Some(&c) {
                            stack.pop();
                        }
                    }
                    _ => {}
                }
            }
        } else if !whole && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    while out.len() < at.len() {
        out.push((snapshot(&stack), comma.unwrap_or(at[out.len()])));
    }
    out
}

/// Les fermants `closers` empruntés au texte qui suit `after` : un octet chacun, dans l'ordre.
fn borrow(rope: &Rope, after: usize, closers: &str) -> Option<Vec<Range<usize>>> {
    let mut out = Vec::with_capacity(closers.len());
    let mut chunks = rope.byte_slice(after..).chunks();
    let (mut chunk, mut base) = (chunks.next()?.as_bytes(), after);
    let mut i = 0;
    for want in closers.bytes() {
        loop {
            if let Some(k) = chunk[i..].iter().position(|&b| b == want) {
                out.push(base + i + k..base + i + k + 1);
                i += k + 1;
                break;
            }
            base += chunk.len();
            chunk = chunks.next()?.as_bytes();
            i = 0;
        }
    }
    Some(out)
}

/// Une analyse qui s'arrête à `at` (début de ligne) : `ranges` suivies des fermants qu'il y
/// faut, empruntés au texte qui suit.
fn closed(ranges: Vec<Range<usize>>, rope: &Rope, at: usize, closers: &str) -> Option<Vec<Range<usize>>> {
    let mut out = ranges;
    out.extend(borrow(rope, at, closers)?);
    Some(out)
}

/// Les points où couper un morceau analysé de `from` jusqu'à `end`, du meilleur au moins bon :
/// les débuts de ligne où commence un élément d'une liste (instruction, membre, élément de
/// tableau…) dont le précédent est complet ; d'abord ceux qui laissent au moins la moitié du
/// morceau derrière eux, les moins imbriqués, les plus avancés. Avec les fermants qui y manquent.
fn cuts(tree: &Tree, rope: &Rope, from: &Restart, end: usize, size: usize) -> Vec<(usize, usize, String)> {
    // Le dernier quart du morceau d'abord : un parcours de tout l'arbre coûte autant que la
    // moitié de son analyse.
    let half = from.at + size / 2;
    let mut found = cut_points(tree, rope, from, from.at + size * 3 / 4, end);
    if found.is_empty() {
        found = cut_points(tree, rope, from, from.at, end);
    }
    let closers = closers_at(tree, &found);
    let mut v: Vec<(usize, usize, String)> = found.into_iter().zip(closers).map(|(at, (closers, cut))| (at, cut.max(from.at), closers)).collect();
    v.sort_by(|a, b| (b.0 >= half).cmp(&(a.0 >= half)).then(a.2.len().cmp(&b.2.len())).then(b.0.cmp(&a.0)));
    v
}

/// Les débuts de ligne de `lo..end` où commence un élément de liste dont le précédent est
/// complet (voir `cuts`), triés.
fn cut_points(tree: &Tree, rope: &Rope, from: &Restart, lo: usize, end: usize) -> Vec<usize> {
    let mut found: Vec<usize> = Vec::new();
    let mut cursor = tree.walk();
    // Le frère précédent de chaque niveau, suivi au fil du parcours : `Node::prev_sibling`
    // repart de la racine, des centaines de milliers de fois par morceau.
    let mut prev: Vec<Option<Node>> = vec![None];
    'walk: loop {
        let n = cursor.node();
        if n.start_byte() < end {
            // Un nœud nommé : dans une zone en erreur, les jetons (`{` d'un corps de méthode…) y
            // sont à plat, et le précédent n'en est pas un élément complet.
            if n.start_byte() > from.at.max(lo)
                && n.is_named()
                && cursor.field_name().is_none()
                && !n.is_error()
                && !n.is_missing()
                && matches!(rope.byte(n.start_byte() - 1), b' ' | b'\t' | b'\n')
                && let Some(prev) = *prev.last().unwrap()
                && !prev.is_error()
                && !prev.is_missing()
                // Pas entre un élément et le commentaire collé au-dessus de lui (sa doc, que la
                // structure rattache à l'élément) : la coupe passe avant le commentaire.
                && !(prev.is_extra() && prev.end_position().row + 1 >= n.start_position().row)
                && let Some(at) = blank_line_start(rope, n.start_byte())
                && at > from.at
                && at >= prev.end_byte()
            {
                found.push(at);
            }
            // Un nœud entièrement avant `lo` (en-tête, début du morceau) n'a rien à offrir.
            if n.end_byte() > lo && cursor.goto_first_child() {
                *prev.last_mut().unwrap() = Some(n);
                prev.push(None);
                continue;
            }
        }
        *prev.last_mut().unwrap() = Some(n);
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
            prev.pop();
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Un morceau analysé : son arbre, et le texte qu'il couvre en propre, `from.at..next.at`.
pub(crate) struct Piece {
    pub tree: Tree,
    pub from: Restart,
    pub next: Restart,
    /// Fin du texte lu par l'analyse (au-delà de `next.at`) : ce qui en dépend.
    pub seen: usize,
}

/// Essais de coupe d'un morceau avant d'en doubler la taille.
const CUT_TRIES: usize = 3;

/// Taille de morceau au-delà de laquelle une coupe imparfaite est acceptée : un texte en erreur
/// sur des Mo (une accolade de trop en tête de fichier) ne doit pas mener à analyser tout le
/// fichier d'un bloc. Les couleurs y seront approximatives, comme l'analyse complète d'un texte
/// aussi cassé.
pub(crate) const MAX_PIECE: usize = 8 * CHUNK;

/// Analyse un morceau depuis `from` : environ CHUNK octets (le double, puis encore, tant
/// qu'aucune coupe ne réussit). Une première analyse jusqu'à un début de ligne montre où
/// couper (sa fin, inattendue, est souvent en erreur) ; la seconde s'arrête à la coupe, fermants
/// compris : un texte complet, analysé comme dans le fichier entier.
pub(crate) fn piece(lang: Language, parser: &mut Parser, rope: &Rope, from: &Restart) -> Option<Piece> {
    let len = rope.len_bytes();
    let mut size = CHUNK;
    loop {
        let mut end = (from.at + size).min(len);
        if end < len {
            let line = rope.byte_to_line(end);
            end = rope.line_to_byte(line + 1).max(from.at + 1);
        }
        let probe = crate::syntax::parse_ranges(lang, parser, rope, None, &from.ranges(end))?;
        if end >= len {
            return Some(Piece { tree: probe, from: from.clone(), next: Restart::end(len), seen: len });
        }
        let cuts = cuts(&probe, rope, from, end, size);
        for (at, cut, closers) in cuts.iter().take(CUT_TRIES) {
            let Some(ranges) = closed(from.ranges(*cut), rope, *at, closers) else { continue };
            let Some(tree) = crate::syntax::parse_ranges(lang, parser, rope, Some(&probe), &ranges) else { continue };
            if let Some(next) = restart_at(&tree, rope, &ranges, *at, *cut, closers.clone(), true) {
                return Some(Piece { tree, from: from.clone(), next, seen: end });
            }
        }
        if size >= MAX_PIECE {
            // Pas de coupe sûre : la meilleure telle quelle, ou à défaut un début de ligne avec
            // les blocs du départ.
            let fallback = cuts.first().and_then(|(at, cut, closers)| {
                let ranges = closed(from.ranges(*cut), rope, *at, closers)?;
                let tree = crate::syntax::parse_ranges(lang, parser, rope, None, &ranges)?;
                let next = restart_at(&tree, rope, &ranges, *at, *cut, closers.clone(), false)?;
                Some(Piece { tree, from: from.clone(), next, seen: end })
            });
            return fallback.or_else(|| {
                let at = rope.line_to_byte(rope.byte_to_line(from.at + CHUNK) + 1).min(end);
                let ranges = closed(from.ranges(at), rope, at, &from.closers).unwrap_or_else(|| from.ranges(at));
                let tree = crate::syntax::parse_ranges(lang, parser, rope, None, &ranges)?;
                let next = Restart { at, cut: at, ctx: from.ctx.clone(), closers: from.closers.clone(), sum: from.sum };
                Some(Piece { tree, from: from.clone(), next, seen: end })
            });
        }
        size *= 2;
    }
}

/// Les points de reprise connus : triés, le début du fichier toujours compris.
fn tidy(known: &mut Vec<Restart>) {
    if known.first().is_none_or(|r| r.at != 0) {
        known.insert(0, Restart::origin());
    }
    known.sort_by_key(|r| r.at);
    known.dedup_by_key(|r| r.at);
}

/// La fenêtre pour la vue `want` (octets) : du point de reprise qui précède `want.start -
/// MARGIN` à celui qui suit `want.end + MARGIN`. Les points manquants (fichier pas encore
/// parcouru, ou modifié) sont cherchés en analysant les morceaux qui les séparent du dernier
/// point connu ; ils rejoignent `known`.
pub(crate) fn window_span(lang: Language, parser: &mut Parser, rope: &Rope, known: &mut Vec<Restart>, want: &Range<usize>) -> Span {
    let len = rope.len_bytes();
    tidy(known);
    let lo = want.start.min(len).saturating_sub(MARGIN);
    let hi = (want.end + MARGIN).min(len);
    // Avance de point en point depuis le dernier connu avant `target`, jusqu'à en avoir un
    // au-delà ; renvoie le dernier avant et le premier au-delà.
    let mut reach = |known: &mut Vec<Restart>, target: usize| -> (Restart, Restart) {
        let i = known.partition_point(|r| r.at <= target) - 1;
        let mut cur = known[i].clone();
        if let Some(next) = known.get(i + 1)
            && next.at <= target + 2 * CHUNK
        {
            return (cur, next.clone());
        }
        loop {
            let Some(p) = piece(lang, parser, rope, &cur) else { return (cur, Restart::end(len)) };
            let next = p.next;
            if next.at < len {
                known.push(next.clone());
            }
            if next.at > target || next.at >= len {
                tidy(known);
                return (cur, next);
            }
            cur = next;
        }
    };
    let (start, _) = reach(known, lo);
    let (_, end) = reach(known, hi.max(start.at));
    let end = if end.at <= start.at { Restart::end(len) } else { end };
    let tail = borrow(rope, end.at, &end.closers).unwrap_or_default();
    Span { ctx: start.ctx.clone(), body: start.at..end.at, trim: end.at - end.cut, tail }
}

/// Une fin de bloc qui dépasse un morceau : le nœud (début, sorte) et sa vraie fin.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Close {
    key: DeclKey,
    end: Point,
}

/// Ce qu'un morceau apprend du fichier.
struct ChunkOut {
    from: Restart,
    next: Restart,
    seen: usize,
    items: Vec<(OutlineItem, DeclKey)>,
    errors: Vec<(Range<usize>, String)>,
    closes: Vec<Close>,
    php: Option<crate::phpcheck::Decls>,
}

/// Le fichier entier, relevé morceau par morceau : ce que la fenêtre ne peut pas dire.
#[derive(Default)]
pub struct Whole {
    chunks: Vec<ChunkOut>,
    /// La structure (classes, méthodes, fonctions…), fins corrigées.
    pub outline: Vec<OutlineItem>,
    /// Erreurs de syntaxe (octets), dans l'ordre, au plus ERRORS.
    pub errors: Vec<(Range<usize>, String)>,
    /// Fin vraie des nœuds qui dépassent un morceau.
    closes: std::collections::HashMap<DeclKey, Point>,
    /// PHP : les classes et fonctions déclarées (inspections).
    pub php: Option<crate::phpcheck::Decls>,
}

/// Erreurs de syntaxe gardées pour le fichier entier.
const ERRORS: usize = 200;

impl Whole {
    /// Les points de reprise trouvés (début de chaque morceau).
    pub(crate) fn restarts(&self) -> Vec<Restart> {
        self.chunks.iter().map(|c| c.from.clone()).collect()
    }

    /// La vraie fin d'un nœud de la fenêtre qui dépasse un morceau, si elle est connue.
    pub(crate) fn close_of(&self, node: Node) -> Option<Point> {
        self.closes.get(&(node.start_byte(), node.kind_id())).copied()
    }
}

/// Les nœuds de `tree` qui commencent avant `at` et le contiennent : ceux des en-têtes.
fn open_at(tree: &Tree, at: usize) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut node = tree.root_node();
    loop {
        let mut next = None;
        for i in 0..node.child_count() as u32 {
            let c = node.child(i).unwrap();
            if c.start_byte() < at && c.end_byte() > at {
                next = Some(c);
                break;
            }
            if c.start_byte() >= at {
                break;
            }
        }
        let Some(c) = next else { break };
        out.push(c);
        node = c;
    }
    out
}

/// Le dernier jeton d'un nœud manque-t-il (bloc non fermé à la fin du texte analysé) ?
pub(crate) fn ends_missing(node: Node) -> bool {
    let mut n = node;
    while let Some(last) = n.child((n.child_count() as u32).saturating_sub(1)) {
        if last.is_missing() {
            return true;
        }
        n = last;
    }
    n.is_missing()
}

/// Relève ce qu'apprend un morceau.
fn harvest(p: &Piece, lang: Language, config: &crate::syntax::LangConfig, rope: &Rope, src: Option<&[u8]>) -> ChunkOut {
    let (a, b) = (p.from.at, p.next.at);
    let (la, lb) = (rope.byte_to_line(a), if b >= rope.len_bytes() { usize::MAX } else { rope.byte_to_line(b) });
    let items = crate::outline::outline_keyed(config, lang, &p.tree, rope, &mut None).into_iter().filter(|(i, _)| i.line >= la && i.line < lb).collect();
    let errors = crate::fold::syntax_errors(&p.tree, lang, rope, ERRORS).into_iter().filter(|(r, _)| r.start >= a && r.start < b).collect();
    let closes = open_at(&p.tree, a)
        .into_iter()
        .filter(|n| n.end_byte() <= b && !ends_missing(*n))
        .map(|n| Close { key: (n.start_byte(), n.kind_id()), end: n.end_position() })
        .collect();
    let php = src.map(|src| {
        let mut d = crate::phpcheck::declarations(p.tree.root_node(), src);
        d.functions.retain(|f| f.line >= la && f.line < lb);
        for c in &mut d.classes {
            c.methods.retain(|m| m.f.line >= la && m.f.line < lb);
        }
        d
    });
    ChunkOut { from: p.from.clone(), next: p.next.clone(), seen: p.seen, items, errors, closes, php }
}

/// Parcourt `rope` morceau par morceau. `prev` : le parcours d'une version précédente du texte,
/// identique avant l'octet `dirty` (la première modification depuis) : ses morceaux qui n'ont
/// rien lu au-delà sont repris tels quels.
pub(crate) fn scan(lang: Language, rope: &Rope, prev: Option<(&Whole, usize)>) -> Whole {
    let Some(config) = crate::syntax::config(lang) else { return Whole::default() };
    let Some(grammar) = crate::syntax::ts_language(lang) else { return Whole::default() };
    let mut parser = Parser::new();
    if parser.set_language(&grammar).is_err() {
        return Whole::default();
    }
    let mut chunks: Vec<ChunkOut> = Vec::new();
    let mut from = Restart::origin();
    if let Some((old, dirty)) = prev {
        for c in old.chunks.iter().take_while(|c| c.seen <= dirty && c.next.at <= dirty) {
            chunks.push(ChunkOut { from: c.from.clone(), next: c.next.clone(), seen: c.seen, items: c.items.clone(), errors: c.errors.clone(), closes: c.closes.clone(), php: c.php.clone() });
        }
        if let Some(last) = chunks.last() {
            from = last.next.clone();
        }
    }
    // Les déclarations PHP lisent le texte par octets : une copie, le temps du parcours.
    let src = (lang == Language::Php).then(|| rope.to_string());
    let len = rope.len_bytes();
    while from.at < len || chunks.is_empty() {
        let Some(p) = piece(lang, &mut parser, rope, &from) else { break };
        let out = harvest(&p, lang, config, rope, src.as_deref().map(str::as_bytes));
        drop(p);
        from = out.next.clone();
        chunks.push(out);
        if from.at >= len {
            break;
        }
    }
    assemble(chunks)
}

/// Le parcours du fichier tiré de son arbre complet (un texte qu'on range : voir
/// `Syntax::set_shown`), sans rien réanalyser : la structure, les erreurs de syntaxe et les
/// déclarations PHP de l'analyse complète, telles quelles ; les fins vraies des nœuds ouverts à
/// chaque point de reprise ; et des points de reprise environ tous les [`CHUNK`] octets, parmi
/// les coupes possibles le moins imbriqué de chaque tranche (ceux que le parcours par morceaux
/// aurait cherchés en analysant tout le fichier une seconde fois).
///
/// Ses morceaux ne gardent que leurs bornes : ils ne sont jamais repris par un parcours suivant
/// (tout le texte compte pour `seen`), qui refera, après une modification, ce qui la suit.
pub(crate) fn whole_from_tree(lang: Language, tree: &Tree, rope: &Rope) -> Whole {
    let Some(config) = crate::syntax::config(lang) else { return Whole::default() };
    let len = rope.len_bytes();
    let origin = Restart::origin();
    let found = cut_points(tree, rope, &origin, 0, len);
    let closers = closers_at(tree, &found);
    // Par tranche de CHUNK octets, les coupes de la première moitié, les moins imbriquées
    // d'abord ; la première qui se referme proprement est gardée.
    let mut restarts = vec![origin];
    let mut i = 0;
    while i < found.len() {
        let slice = found[i] / CHUNK;
        let mut j = i;
        while j < found.len() && found[j] / CHUNK == slice {
            j += 1;
        }
        if slice > 0 {
            let mut cands: Vec<usize> = (i..j).filter(|&k| found[k] % CHUNK < CHUNK / 2).collect();
            cands.sort_by_key(|&k| (closers[k].0.len(), found[k]));
            for &k in cands.iter().take(CUT_TRIES) {
                let (cl, cut) = &closers[k];
                if let Some(r) = restart_at(tree, rope, &[0..len], found[k], *cut, cl.clone(), true) {
                    restarts.push(r);
                    break;
                }
            }
        }
        i = j;
    }
    let mut closes = std::collections::HashMap::new();
    for r in restarts.iter().skip(1) {
        for n in open_at(tree, r.at) {
            if !ends_missing(n) {
                closes.insert((n.start_byte(), n.kind_id()), n.end_position());
            }
        }
    }
    let mut chunks = Vec::with_capacity(restarts.len());
    for (k, from) in restarts.iter().enumerate() {
        let next = restarts.get(k + 1).cloned().unwrap_or_else(|| Restart::end(len));
        chunks.push(ChunkOut { from: from.clone(), next, seen: usize::MAX, items: Vec::new(), errors: Vec::new(), closes: Vec::new(), php: None });
    }
    let outline = crate::outline::outline_parts(config, lang, tree, rope, &mut None);
    let errors = crate::fold::syntax_errors(tree, lang, rope, ERRORS);
    let php = (lang == Language::Php).then(|| crate::phpcheck::declarations(tree.root_node(), rope.to_string().as_bytes()));
    Whole { chunks, outline, errors, closes, php }
}

/// Réunit les morceaux : structure aux fins corrigées, erreurs, déclarations fusionnées.
fn assemble(chunks: Vec<ChunkOut>) -> Whole {
    let closes: std::collections::HashMap<DeclKey, Point> = chunks.iter().flat_map(|c| c.closes.iter().map(|x| (x.key, x.end))).collect();
    let mut outline = Vec::new();
    for c in &chunks {
        for (item, key) in &c.items {
            let mut item = item.clone();
            if let Some(end) = closes.get(key) {
                item.end_line = if end.column == 0 && end.row > item.line { end.row - 1 } else { end.row };
            }
            outline.push(item);
        }
    }
    let errors = chunks.iter().flat_map(|c| c.errors.iter().cloned()).take(ERRORS).collect();
    let php = chunks.iter().any(|c| c.php.is_some()).then(|| {
        let mut all = crate::phpcheck::Decls::default();
        for d in chunks.iter().filter_map(|c| c.php.as_ref()) {
            merge_decls(&mut all, d);
        }
        all
    });
    Whole { chunks, outline, errors, closes, php }
}

/// Une classe vue dans plusieurs morceaux (ses membres y sont répartis) n'en fait qu'une.
pub(crate) fn merge_decls(all: &mut crate::phpcheck::Decls, d: &crate::phpcheck::Decls) {
    all.functions.extend(d.functions.iter().cloned());
    for c in &d.classes {
        match all.classes.iter_mut().find(|x| x.name == c.name && x.line == c.line) {
            Some(x) => {
                for m in &c.methods {
                    if !x.methods.iter().any(|y| y.f.line == m.f.line && y.f.name == m.f.name) {
                        x.methods.push(m.clone());
                    }
                }
                for k in &c.consts {
                    if !x.consts.contains(k) {
                        x.consts.push(k.clone());
                    }
                }
                for t in &c.traits {
                    if !x.traits.contains(t) {
                        x.traits.push(t.clone());
                    }
                }
                x.magic_call |= c.magic_call;
                x.magic_static |= c.magic_static;
            }
            None => all.classes.push(c.clone()),
        }
    }
}

/// L'état fenêtré d'une syntaxe (voir le module).
pub(crate) struct Window {
    /// Le texte analysé par l'arbre actuel, tenu à jour des modifications (vide : aucun arbre).
    pub span: Span,
    /// Points de reprise connus, en positions actuelles.
    pub known: Vec<Restart>,
    /// La zone affichée (octets).
    pub want: Range<usize>,
    /// Longueur actuelle du texte.
    pub len: usize,
    /// Le dernier parcours du fichier entier.
    pub whole: Option<Arc<Whole>>,
    /// Premier octet modifié depuis le texte de `whole` (None : `whole` est à jour).
    pub dirty: Option<usize>,
    /// Parcours en cours sur un autre fil.
    pub scan: Option<ScanJob>,
    /// Une modification a touché le texte analysé : à réanalyser.
    pub touched: bool,
    /// Une modification précède le corps : son contexte est peut-être faux, la fenêtre sera
    /// refaite au prochain parcours.
    pub suspect: bool,
    /// La fenêtre est à refaire (trop grossie, ou contexte suspect confirmé).
    pub lost: bool,
}

pub(crate) type ScanSlot = Arc<std::sync::Mutex<Option<Whole>>>;

/// Un parcours du fichier en cours, et ce qui a changé depuis son départ.
pub(crate) struct ScanJob {
    pub slot: ScanSlot,
    pub edits: Vec<InputEdit>,
    pub dirty: Option<usize>,
}

/// Au-delà, les modifications faites pendant un parcours ne sont plus reportées sur ses points
/// de reprise : ils sont oubliés (la fenêtre suivante cherchera les siens).
const MAX_SCAN_EDITS: usize = 1000;

impl Window {
    pub fn new(len: usize) -> Self {
        Self { span: Span::default(), known: vec![Restart::origin()], want: 0..0, len, whole: None, dirty: None, scan: None, touched: false, suspect: false, lost: false }
    }

    /// Le corps de la fenêtre (le texte qu'elle couvre en propre).
    pub fn body(&self) -> Range<usize> {
        self.span.body.clone()
    }

    /// La fenêtre couvre-t-elle la vue, avec assez de marge ?
    pub fn covers_view(&self) -> bool {
        if self.lost || self.span.body.is_empty() {
            return false;
        }
        let body = self.body();
        let lo = self.want.start.min(self.len).saturating_sub(MARGIN / 2);
        let hi = (self.want.end + MARGIN / 2).min(self.len);
        body.start <= lo && body.end >= hi
    }

    /// Reporte une modification (texte déjà modifié, arbre pas encore réanalysé).
    pub fn edit(&mut self, e: &InputEdit) {
        if e.start_byte < self.span.body.start {
            self.suspect = true;
        }
        let (span, touched, broken) = self.span.shifted(e);
        self.span = span;
        self.touched |= touched;
        if broken || self.span.body.len() > MAX_BODY {
            self.lost = true;
        }
        self.known = self.known.iter().filter_map(|r| r.shifted(e)).collect();
        self.len = shift_byte(self.len, e);
        self.want = self.want.start.min(self.len)..self.want.end.min(self.len);
        self.dirty = Some(self.dirty.map_or(e.start_byte, |d| d.min(e.start_byte)));
        if let Some(job) = &mut self.scan {
            job.dirty = Some(job.dirty.map_or(e.start_byte, |d| d.min(e.start_byte)));
            if job.edits.len() <= MAX_SCAN_EDITS {
                job.edits.push(*e);
            }
        }
    }

    /// Ajoute les points de reprise trouvés par une fenêtre (déjà décalés des modifications
    /// faites depuis) à ceux connus.
    pub fn adopt_known(&mut self, found: Vec<Restart>) {
        let mut all = found;
        all.extend(self.known.drain(..));
        // `dedup_by_key` garde le premier : ceux de la fenêtre, les plus récents.
        all.sort_by_key(|r| r.at);
        all.dedup_by_key(|r| r.at);
        self.known = all;
        tidy(&mut self.known);
    }

    /// Reprend le parcours fini (true : nouveau), et en lance un si le texte a changé depuis
    /// (`launch` : pas quand l'arbre complet est en route, qui dira tout cela mieux).
    pub fn poll_scan(&mut self, lang: Language, rope: &Rope, launch: bool) -> bool {
        let mut adopted = false;
        if let Some(job) = &self.scan {
            let Some(whole) = job.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return false };
            let job = self.scan.take().unwrap();
            if job.edits.len() <= MAX_SCAN_EDITS {
                let mut known = whole.restarts();
                for e in &job.edits {
                    known = known.iter().filter_map(|r| r.shifted(e)).collect();
                }
                // Une modification avant la fenêtre : commence-t-elle encore à un point de reprise
                // de ce parcours, aux mêmes en-têtes ? Sinon (un commentaire ouvert plus haut…),
                // elle est à refaire.
                if self.suspect && !self.span.body.is_empty() {
                    if !known.iter().any(|r| r.at == self.span.body.start && r.ctx == self.span.ctx) {
                        self.lost = true;
                    }
                    self.suspect = !job.edits.is_empty();
                }
                self.known = known;
                tidy(&mut self.known);
            }
            // L'ancien parcours (des dizaines de milliers d'éléments, de chaînes) est libéré sur
            // un autre fil : 10 à 20 ms qui figeaient une image.
            if let Some(old) = self.whole.replace(Arc::new(whole)) {
                std::thread::spawn(move || drop(old));
            }
            self.dirty = job.dirty;
            adopted = true;
        }
        if launch && self.scan.is_none() && (self.whole.is_none() || self.dirty.is_some()) {
            let slot: ScanSlot = Default::default();
            let (out, rope, prev, dirty) = (slot.clone(), rope.clone(), self.whole.clone(), self.dirty.unwrap_or(0));
            std::thread::spawn(move || {
                let whole = scan(lang, &rope, prev.as_deref().map(|w| (w, dirty)));
                *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(whole);
            });
            self.scan = Some(ScanJob { slot, edits: Vec::new(), dirty: None });
            self.dirty = None;
        }
        adopted
    }

    /// Un parcours du fichier est en cours ou à lancer.
    pub fn scanning(&self) -> bool {
        self.scan.is_some() || self.whole.is_none() || self.dirty.is_some()
    }
}

#[cfg(test)]
mod tests;
