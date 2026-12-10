//! Retour à la ligne automatique (affichage seulement) : où se coupent les lignes trop longues
//! pour la largeur de la fenêtre, et combien de rangées affichées chaque ligne occupe.
//!
//! Les largeurs sont en colonnes visuelles (tabulations développées, un caractère = une
//! colonne), comme `Document::visual_col`. Une ligne se coupe après une espace quand c'est
//! possible (le mot passe entier à la rangée suivante), sinon au bord. Les rangées suivantes
//! reprennent l'indentation de la ligne, plus un petit décalage (`EXTRA`), comme IntelliJ.

use std::borrow::Cow;

use ropey::Rope;

use crate::document::TAB;

/// Décalage des rangées suivantes, en plus de l'indentation de la ligne.
pub const EXTRA: usize = 2;
/// Largeur minimale prise en compte (fenêtre très étroite).
pub const MIN_WIDTH: usize = 8;

/// Les coupures d'une ligne.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Breaks {
    /// Colonnes (en caractères) où commencent les rangées 1, 2… ; vide : une seule rangée.
    pub starts: Vec<usize>,
    /// Retrait des rangées suivantes, en colonnes visuelles.
    pub indent: usize,
}

impl Breaks {
    pub fn rows(&self) -> usize {
        self.starts.len() + 1
    }

    /// La rangée qui affiche la colonne `col` (une colonne de coupure ouvre la rangée suivante).
    pub fn row_of(&self, col: usize) -> usize {
        self.starts.partition_point(|&s| s <= col)
    }

    /// Première colonne de la rangée `k`.
    pub fn row_start(&self, k: usize) -> usize {
        if k == 0 { 0 } else { self.starts.get(k - 1).copied().unwrap_or(0) }
    }

    /// Colonne qui suit la rangée `k` (début de la suivante, ou `len` pour la dernière).
    pub fn row_end(&self, k: usize, len: usize) -> usize {
        self.starts.get(k).copied().unwrap_or(len)
    }

    /// Retrait de la rangée `k`, en colonnes visuelles.
    pub fn indent_of(&self, k: usize) -> usize {
        if k == 0 { 0 } else { self.indent }
    }
}

/// Les coupures de `text` (une ligne, sans son saut de ligne) pour `width` colonnes.
pub fn breaks(text: &str, width: usize) -> Breaks {
    let width = width.max(MIN_WIDTH);
    // Cas courant : la ligne tient (pas de tabulation : octets ≥ colonnes).
    if text.len() <= width && !text.contains('\t') {
        return Breaks::default();
    }
    let chars: Vec<char> = text.chars().collect();
    // Colonne visuelle au début de chaque caractère, et à la fin.
    let mut vcol = Vec::with_capacity(chars.len() + 1);
    let mut v = 0;
    for &c in &chars {
        vcol.push(v);
        v = if c == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
    }
    vcol.push(v);
    if v <= width {
        return Breaks::default();
    }
    let lead = chars.iter().take_while(|c| **c == ' ' || **c == '\t').count();
    let indent = (vcol[lead] + EXTRA).min(width / 2);
    let mut starts = Vec::new();
    // Rangée en cours : premier caractère, et dernier point de coupure après une espace.
    let mut row = 0usize;
    let mut candidate: Option<usize> = None;
    let mut i = 0;
    while i < chars.len() {
        let limit = if starts.is_empty() { width } else { width - indent };
        let c = chars[i];
        let used = vcol[i + 1] - vcol[row];
        if c == ' ' || c == '\t' {
            // Une espace peut déborder : la coupure se fait après elle.
            if i + 1 < chars.len() && i >= lead {
                candidate = Some(i + 1);
            }
            i += 1;
            continue;
        }
        if used > limit && i > row {
            let at = candidate.filter(|&b| b > row && b <= i).unwrap_or(i);
            starts.push(at);
            row = at;
            candidate = None;
            // Le caractère courant est recompté dans la nouvelle rangée.
            continue;
        }
        i += 1;
    }
    Breaks { starts, indent }
}

/// Nombre de rangées d'une ligne.
pub fn row_count(text: &str, width: usize) -> usize {
    breaks(text, width).rows()
}

/// Texte d'une ligne du rope, sans son saut de ligne.
fn line_str(rope: &Rope, line: usize) -> Cow<'_, str> {
    let l = rope.line(line);
    let mut n = l.len_chars();
    if n > 0 && l.char(n - 1) == '\n' {
        n -= 1;
        if n > 0 && l.char(n - 1) == '\r' {
            n -= 1;
        }
    }
    Cow::from(l.slice(..n))
}

/// Rangées d'une ligne, sans copie quand elle tient à coup sûr.
fn rows_of(rope: &Rope, line: usize, width: usize) -> u32 {
    let l = rope.line(line);
    if l.len_bytes() <= width.max(MIN_WIDTH) && l.chunks().all(|c| !c.contains('\t')) {
        return 1;
    }
    row_count(&line_str(rope, line), width) as u32
}

/// Rangées de chaque ligne pour une largeur, et leurs sommes cumulées. Calculé une fois (et à
/// chaque changement de largeur) ; une modification ne recalcule que les lignes touchées.
#[derive(Clone, Debug)]
pub struct WrapCache {
    width: usize,
    /// Rangées de chaque ligne (0 : à recalculer).
    counts: Vec<u32>,
    /// prefix[l] : rangées des lignes 0..l (longueur : lignes + 1).
    prefix: Vec<u32>,
}

impl WrapCache {
    pub fn new(rope: &Rope, width: usize) -> Self {
        let counts = (0..rope.len_lines()).map(|l| rows_of(rope, l, width)).collect();
        let mut w = Self { width, counts, prefix: Vec::new() };
        w.rebuild_prefix();
        w
    }

    pub fn width(&self) -> usize {
        self.width
    }

    fn rebuild_prefix(&mut self) {
        self.prefix.clear();
        self.prefix.reserve(self.counts.len() + 1);
        let mut sum = 0u32;
        self.prefix.push(0);
        for &c in &self.counts {
            sum += c;
            self.prefix.push(sum);
        }
    }

    /// Les lignes `first..=old_last` (avant la modification) sont devenues `first..=new_last`.
    pub fn replace_lines(&mut self, first: usize, old_last: usize, new_last: usize) {
        let end = (old_last + 1).min(self.counts.len());
        let first = first.min(end);
        let n = new_last + 1 - first.min(new_last + 1);
        self.counts.splice(first..end, std::iter::repeat_n(0, n));
    }

    /// Recalcule les lignes marquées et les sommes ; tout, si le compte de lignes a divergé.
    pub fn refresh(&mut self, rope: &Rope) {
        if self.counts.len() != rope.len_lines() {
            *self = Self::new(rope, self.width);
            return;
        }
        for l in 0..self.counts.len() {
            if self.counts[l] == 0 {
                self.counts[l] = rows_of(rope, l, self.width);
            }
        }
        self.rebuild_prefix();
    }

    pub fn rows(&self, line: usize) -> usize {
        self.counts.get(line).map_or(1, |&c| c.max(1) as usize)
    }

    /// Rangées des lignes 0..line.
    pub fn before(&self, line: usize) -> usize {
        self.prefix.get(line.min(self.prefix.len() - 1)).copied().unwrap_or(0) as usize
    }

    pub fn total(&self) -> usize {
        self.prefix.last().copied().unwrap_or(0) as usize
    }

    /// La ligne qui contient la rangée `raw` (sans tenir compte des replis), et la rangée dans
    /// cette ligne.
    pub fn line_at(&self, raw: usize) -> (usize, usize) {
        let n = self.counts.len();
        if n == 0 {
            return (0, 0);
        }
        let raw = raw.min(self.total().saturating_sub(1));
        let line = self.prefix[1..].partition_point(|&p| p as usize <= raw).min(n - 1);
        (line, raw - self.prefix[line] as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_lines_do_not_wrap() {
        assert_eq!(breaks("hello", 10), Breaks::default());
        assert_eq!(breaks("", 10).rows(), 1);
        assert_eq!(breaks("0123456789", 10).rows(), 1);
    }

    #[test]
    fn breaks_after_spaces_and_keeps_words() {
        // 12 colonnes : « aaaa bbbb » tient, « cccc » passe à la rangée suivante.
        let b = breaks("aaaa bbbb cccc dddd", 12);
        assert_eq!(b.starts, vec![10]);
        assert_eq!(b.indent, EXTRA);
        // Les rangées suivantes sont plus étroites (retrait) : 10 colonnes.
        let b = breaks("aaaa bbbb cccc dddd eeee ffff", 12);
        assert_eq!(b.starts, vec![10, 20]);
        assert_eq!(breaks("aaaa bbbb cccc dddd", 10).starts, vec![10, 15]);
        assert_eq!(b.rows(), 3);
        assert_eq!(b.row_of(0), 0);
        assert_eq!(b.row_of(9), 0);
        assert_eq!(b.row_of(10), 1);
        assert_eq!(b.row_of(25), 2);
        assert_eq!(b.row_start(1), 10);
        assert_eq!(b.row_end(1, 29), 20);
        assert_eq!(b.row_end(2, 29), 29);
    }

    #[test]
    fn hard_break_without_spaces() {
        let b = breaks(&"x".repeat(25), 10);
        // 10, puis 8 par rangée (retrait de 2).
        assert_eq!(b.starts, vec![10, 18]);
        assert_eq!(row_count(&"x".repeat(25), 10), 3);
    }

    #[test]
    fn continuation_keeps_indentation() {
        let text = format!("    {}", "word ".repeat(10));
        let b = breaks(&text, 20);
        assert_eq!(b.indent, 4 + EXTRA);
        assert!(b.rows() >= 3);
        // Aucune rangée suivante ne dépasse la largeur moins le retrait (espaces finales à part).
        let chars: Vec<char> = text.chars().collect();
        for k in 1..b.rows() {
            let (s, e) = (b.row_start(k), b.row_end(k, chars.len()));
            let used = chars[s..e].iter().collect::<String>().trim_end().chars().count();
            assert!(used <= 20 - b.indent, "rangée {k} : {used}");
        }
        // Indentation énorme : le retrait est plafonné à la moitié de la largeur.
        let deep = format!("{}{}", " ".repeat(30), "y".repeat(40));
        assert_eq!(breaks(&deep, 20).indent, 10);
    }

    #[test]
    fn tabs_count_as_visual_columns() {
        // Deux tabulations = 8 colonnes, puis 6 caractères : 14 > 12.
        let b = breaks("\t\tabcdef", 12);
        assert_eq!(b.rows(), 2);
        assert_eq!(b.indent, 6);
        assert_eq!(breaks("\tab", 12).rows(), 1);
    }

    #[test]
    fn cache_counts_and_edits() {
        let mut rope = Rope::from_str("short\naaaa bbbb cccc dddd\nx\n");
        let mut w = WrapCache::new(&rope, 12);
        assert_eq!((w.rows(0), w.rows(1), w.rows(2), w.rows(3)), (1, 2, 1, 1));
        assert_eq!(w.total(), 5);
        assert_eq!(w.before(2), 3);
        assert_eq!(w.line_at(0), (0, 0));
        assert_eq!(w.line_at(1), (1, 0));
        assert_eq!(w.line_at(2), (1, 1));
        assert_eq!(w.line_at(3), (2, 0));
        // La ligne 0 s'allonge et se dédouble : seules les lignes touchées sont recalculées.
        let at = rope.line_to_char(1) - 1;
        rope.insert(at, " eeee ffff gggg\nnew");
        w.replace_lines(0, 0, 1);
        w.refresh(&rope);
        assert_eq!(w.rows(0), 2);
        assert_eq!(w.rows(1), 1);
        assert_eq!(w.rows(2), 2);
        assert_eq!(w.total(), 7);
        assert_eq!(w.counts.len(), rope.len_lines());
    }
}
