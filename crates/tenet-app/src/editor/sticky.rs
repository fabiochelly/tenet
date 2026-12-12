//! Défilement collant (comme VS Code et IntelliJ) : les lignes d'en-tête des blocs englobants
//! sorties de l'écran restent figées en haut de l'éditeur. Les blocs viennent de l'arbre
//! Tree-sitter (`Document::sticky_scopes`) ; le choix ne se refait que quand la première rangée
//! visible change (résultat gardé), le placement (poussée par la fin d'un bloc) à chaque image,
//! en quelques opérations.

use tenet_core::Highlight;
use tenet_core::document::Document;
use tenet_core::sticky::Scope;

/// Les blocs collants quand la première rangée affichée est `first_row` : au plus `max`, du
/// plus extérieur au plus intérieur. La ligne collée en position `i` cache la rangée
/// `first_row + i` ; on y cherche le bloc suivant, tant que les blocs de cette rangée
/// prolongent ceux déjà collés.
pub fn choose(first_row: usize, max: usize, rows: usize, line_of_row: impl Fn(usize) -> usize, scopes: impl Fn(usize) -> Vec<Scope>) -> Vec<Scope> {
    let mut out: Vec<Scope> = Vec::new();
    while out.len() < max {
        let row = first_row + out.len();
        if row >= rows {
            break;
        }
        let chain = scopes(line_of_row(row));
        let n = out.len();
        if chain.len() <= n || chain.iter().zip(&out).any(|(a, b)| a.header != b.header) {
            break;
        }
        out.push(chain[n]);
    }
    out
}

/// Le haut (en points, depuis le haut de l'éditeur) de la ligne collée en position `i` : sa
/// place, ou plus haut quand la fin de son bloc remonte jusqu'à elle (la ligne suivante la
/// pousse, comme dans VS Code). `end_bottom` : le bas de la dernière ligne du bloc, à l'écran.
pub fn top_of(i: usize, line_h: f32, end_bottom: f32) -> f32 {
    (i as f32 * line_h).min(end_bottom - line_h)
}

/// Les lignes collées gardées entre deux images, avec leur texte et leurs couleurs.
#[derive(Default)]
pub struct Cache {
    /// (version, première rangée, maximum, rangées affichées, largeur de coupure).
    key: Option<(u64, usize, usize, usize, Option<usize>)>,
    pub lines: Vec<Line>,
}

pub struct Line {
    pub scope: Scope,
    pub text: String,
    pub spans: Vec<(usize, usize, Highlight)>,
}

/// Au-delà, l'en-tête n'est montré que sur ses premiers caractères (ligne minifiée).
const MAX_COLS: usize = 400;

impl Cache {
    /// Les lignes collées pour cette première rangée ; recalculées seulement si elle, le
    /// texte, les replis ou la coupure ont changé.
    pub fn update(&mut self, doc: &Document, first_row: usize, max: usize) -> &[Line] {
        let rows = doc.visible_vrows();
        let key = (doc.version(), first_row, max, rows, doc.wrap_width());
        if self.key == Some(key) {
            return &self.lines;
        }
        let old_version = self.key.map(|k| k.0);
        self.key = Some(key);
        let scopes = if max == 0 { Vec::new() } else { choose(first_row, max, rows, |r| doc.vrow_to_line(r).0, |l| doc.sticky_scopes(l)) };
        // Même blocs qu'avant : textes et couleurs repris (le défilement change la première
        // rangée sans toucher au texte). Un changement de version les refait.
        let same_text = self.lines.len() == scopes.len() && self.lines.iter().zip(&scopes).all(|(a, b)| a.scope == *b) && old_version == Some(doc.version());
        if same_text {
            return &self.lines;
        }
        self.lines = scopes
            .into_iter()
            .map(|scope| {
                let l = scope.header;
                let long = doc.line_len(l) > MAX_COLS;
                let text = if long { doc.line_slice(l, 0..MAX_COLS).into_owned() } else { doc.line_text(l).trim_end_matches(['\n', '\r']).to_string() };
                let spans = if long { doc.highlight_cols(l, 0..MAX_COLS) } else { doc.highlight_lines(l..l + 1).pop().unwrap_or_default() };
                Line { scope, text, spans }
            })
            .collect();
        &self.lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Language;

    /// Un document sans repli ni coupure : rangée = ligne.
    fn pick(doc: &Document, first_row: usize, max: usize) -> Vec<usize> {
        choose(first_row, max, doc.len_lines(), |r| r, |l| doc.sticky_scopes(l)).iter().map(|s| s.header).collect()
    }

    const PHP: &str = "<?php\nclass A\n{\n    public function f()\n    {\n        if ($x) {\n            a();\n            b();\n        }\n        c();\n        d();\n    }\n\n    public function g()\n    {\n        e();\n    }\n}\n";

    #[test]
    fn chooses_the_enclosing_headers() {
        let doc = Document::new(PHP, Language::Php);
        // Première rangée 0 ou 1 : l'en-tête de la classe est encore visible.
        assert!(pick(&doc, 1, 5).is_empty());
        // Rangée 2 (`{`) : la classe colle et cache la rangée 2 ; la rangée 3 est l'en-tête
        // de f, encore visible.
        assert_eq!(pick(&doc, 2, 5), [1]);
        // Rangée 3 (en-tête de f) : la classe cache la rangée 3, f la rangée 4 ; la rangée 5
        // (en-tête du if) est encore visible.
        assert_eq!(pick(&doc, 3, 5), [1, 3]);
        // Rangée 5 : l'en-tête du if est sous la classe ; le if colle (rangée 7, b();).
        assert_eq!(pick(&doc, 5, 5), [1, 3, 5]);
        assert_eq!(pick(&doc, 6, 5), [1, 3, 5]);
        // Le maximum est respecté.
        assert_eq!(pick(&doc, 6, 2), [1, 3]);
        assert!(pick(&doc, 6, 0).is_empty());
        // Dans g : la classe et g, plus f.
        assert_eq!(pick(&doc, 14, 5), [1, 13]);
    }

    #[test]
    fn the_end_of_a_block_pushes_its_header_up() {
        let doc = Document::new(PHP, Language::Php);
        let lh = 20.0;
        // Première rangée 6 : classe, f, if (fin ligne 8). Défilement de 6,5 lignes : la
        // fin du if (ligne 8, bas à 9 lignes) est à 2,5 lignes du haut ; le if, en position
        // 2, monte d'une demi-ligne sous f.
        let chosen = choose(6, 5, doc.len_lines(), |r| r, |l| doc.sticky_scopes(l));
        assert_eq!(chosen.iter().map(|s| s.header).collect::<Vec<_>>(), [1, 3, 5]);
        let scroll = 6.5 * lh;
        let tops: Vec<f32> = chosen.iter().enumerate().map(|(i, s)| top_of(i, lh, (s.end + 1) as f32 * lh - scroll)).collect();
        assert_eq!(tops, [0.0, lh, 1.5 * lh]);
        // Une rangée plus loin, la fin du if est sous f : il n'est plus choisi.
        assert_eq!(pick(&doc, 7, 5), [1, 3]);
        // Sans poussée, chacun à sa place.
        assert_eq!(top_of(3, lh, 1000.0), 3.0 * lh);
    }

    #[test]
    fn a_fold_or_a_wrap_maps_rows_to_lines() {
        // Une rangée qui retombe sur une autre ligne (repli) : la correspondance est suivie.
        let doc = Document::new(PHP, Language::Php);
        let rows_to_lines = [0usize, 1, 2, 3, 4, 5, 9, 10, 11];
        let got: Vec<usize> = choose(5, 5, rows_to_lines.len(), |r| rows_to_lines[r], |l| doc.sticky_scopes(l)).iter().map(|s| s.header).collect();
        // Rangée 5 → ligne 5 (en-tête du if, visible) ; rangée 6 → ligne 9, hors du if.
        assert_eq!(got, [1, 3]);
    }
}
