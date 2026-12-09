//! Une sélection : une ancre et une tête (position du curseur), en caractères depuis le début
//! du document. Sélection vide = simple curseur. Un document en porte une ou plusieurs.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
    /// Colonne visée par les déplacements verticaux (conservée en traversant des lignes courtes).
    pub goal: Option<usize>,
}

impl Selection {
    pub fn cursor(at: usize) -> Self {
        Self { anchor: at, head: at, goal: None }
    }

    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head, goal: None }
    }

    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn range(&self) -> std::ops::Range<usize> {
        self.start()..self.end()
    }
}

/// Trie les sélections et fusionne celles qui se chevauchent (ou deux curseurs au même endroit).
/// Renvoie le nouvel indice de la sélection principale.
pub fn normalize(sels: &mut Vec<Selection>, primary: usize) -> usize {
    if sels.is_empty() {
        sels.push(Selection::cursor(0));
        return 0;
    }
    let primary_sel = sels[primary.min(sels.len() - 1)];
    sels.sort_by_key(|s| (s.start(), s.end()));
    let mut out: Vec<Selection> = Vec::with_capacity(sels.len());
    for s in sels.drain(..) {
        if let Some(last) = out.last_mut() {
            let touching = s.start() < last.end() || (s.start() == last.end() && (s.is_empty() || last.is_empty()) && s.start() == last.start());
            if touching || (s.is_empty() && last.is_empty() && s.head == last.head) {
                let (start, end) = (last.start().min(s.start()), last.end().max(s.end()));
                let forward = last.head >= last.anchor;
                *last = if forward { Selection::new(start, end) } else { Selection::new(end, start) };
                continue;
            }
        }
        out.push(s);
    }
    *sels = out;
    sels.iter().position(|s| s.range().contains(&primary_sel.head) || s.head == primary_sel.head || s.anchor == primary_sel.anchor).unwrap_or(sels.len() - 1)
}
