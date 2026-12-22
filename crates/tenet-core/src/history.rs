//! Annuler / refaire. Chaque transaction garde ses modifications dans l'ordre où elles ont été
//! appliquées : annuler les rejoue à l'envers, inversées. Les frappes rapprochées d'un même genre
//! (saisie, effacement) se regroupent, comme dans IntelliJ.

use std::time::Instant;

use crate::selection::Selection;

/// Remplacement de `old` (à `start`, en caractères) par `new`, dans l'état du document du moment.
#[derive(Clone, Debug)]
pub struct Change {
    pub start: usize,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Typing,
    Deleting,
    Other,
}

#[derive(Clone, Debug)]
pub struct Transaction {
    pub changes: Vec<Change>,
    pub before: Vec<Selection>,
    pub after: Vec<Selection>,
    kind: Kind,
    at: Instant,
}

#[derive(Default)]
pub struct History {
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
}

const MAX_UNDO: usize = 2000;

impl History {
    pub fn record(&mut self, changes: Vec<Change>, before: Vec<Selection>, after: Vec<Selection>, kind: Kind) {
        if changes.is_empty() {
            return;
        }
        self.redo.clear();
        let now = Instant::now();
        // Comme IntelliJ : toute une saisie continue (espaces et retours à la ligne compris) est
        // annulée d'un coup ; elle s'arrête dès que le curseur bouge ou qu'une autre commande agit.
        if let Some(last) = self.undo.last_mut()
            && kind != Kind::Other
            && last.kind == kind
            && last.after == before
        {
            last.changes.extend(changes);
            last.after = after;
            last.at = now;
            return;
        }
        self.undo.push(Transaction { changes, before, after, kind, at: now });
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
    }

    /// Coupe le regroupement en cours (après un déplacement du curseur, par exemple).
    pub fn seal(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.kind = Kind::Other;
        }
    }

    pub fn pop_undo(&mut self) -> Option<Transaction> {
        let t = self.undo.pop()?;
        self.redo.push(t.clone());
        Some(t)
    }

    pub fn pop_redo(&mut self) -> Option<Transaction> {
        let t = self.redo.pop()?;
        self.undo.push(t.clone());
        Some(t)
    }

    /// Nombre d'étapes annulables.
    pub fn depth(&self) -> usize {
        self.undo.len()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
}
