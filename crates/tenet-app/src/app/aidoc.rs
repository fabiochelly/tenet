//! Le PHPDoc rédigé : après « Ajouter un PHPDoc », l'IA locale (modèle « instruct ») lit la
//! fonction et écrit la phrase de description, puis le sens de chaque paramètre et du retour.
//! Le texte arrive dans le bloc s'il n'a pas été touché entre-temps ; les lignes que l'on a
//! déjà remplies à la main sont laissées telles quelles.

use super::*;
use crate::aiask;

pub(super) struct DocFill {
    job: aiask::Job,
    path: Option<PathBuf>,
    /// La ligne qui suit le bloc (l'en-tête de la fonction), pour le retrouver.
    header: String,
    near: usize,
}

/// Ce que le modèle a répondu.
#[derive(Default, Debug, PartialEq)]
pub(super) struct Described {
    pub summary: String,
    pub params: Vec<(String, String)>,
    pub ret: String,
}

/// Lit la réponse JSON du modèle (tolère du texte autour et des clés sans « $ »).
pub(super) fn parse(text: &str) -> Option<Described> {
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    let v: serde_json::Value = serde_json::from_str(text.get(a..=b)?).ok()?;
    let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let summary = v.get("summary").and_then(|s| s.as_str()).map(one).unwrap_or_default();
    let params = v
        .get("params")
        .and_then(|p| p.as_object())
        .map(|o| o.iter().filter_map(|(k, d)| Some((format!("${}", k.trim_start_matches('$')), one(d.as_str()?)))).filter(|(_, d)| !d.is_empty()).collect())
        .unwrap_or_default();
    let ret = v.get("return").and_then(|s| s.as_str()).map(one).unwrap_or_default();
    Some(Described { summary, params, ret })
}

/// Le bloc `/** … */` complété : description sur la première ligne vide, sens des `@param` et
/// du `@return` qui n'en ont pas.
pub(super) fn fill(block: &[String], d: &Described) -> Vec<String> {
    let mut out = Vec::with_capacity(block.len());
    let mut summary_done = d.summary.is_empty();
    for (i, l) in block.iter().enumerate() {
        let t = l.trim();
        if i > 0 && !summary_done && t == "*" {
            out.push(format!("{} {}", l.trim_end(), d.summary));
            summary_done = true;
            continue;
        }
        if t.starts_with("* @") || t.starts_with("*@") {
            summary_done = true;
        }
        let words: Vec<&str> = t.trim_start_matches('*').split_whitespace().collect();
        match words.as_slice() {
            ["@param", _, name] => {
                let name = name.trim_start_matches("...");
                if let Some((_, desc)) = d.params.iter().find(|(n, _)| n == name) {
                    out.push(format!("{} {desc}", l.trim_end()));
                    continue;
                }
            }
            ["@return", _] if !d.ret.is_empty() => {
                out.push(format!("{} {}", l.trim_end(), d.ret));
                continue;
            }
            _ => {}
        }
        out.push(l.clone());
    }
    out
}

impl App {
    /// Après l'ajout d'un PHPDoc : demande sa description au modèle (rien sans modèle).
    pub(super) fn doc_fill_start(&mut self, ctx: &egui::Context) {
        let model = self.settings.commit_model.clone();
        let Some(tab) = self.editor() else { return };
        let doc = &tab.doc;
        if doc.language != Language::Php {
            return;
        }
        // Le curseur est sur la ligne de description : le bloc se ferme plus bas, la fonction suit.
        let caret_line = doc.line_of(doc.primary().head);
        let Some(close) = (caret_line..(caret_line + 60).min(doc.len_lines())).find(|&l| doc.line_text(l).trim() == "*/") else { return };
        let header_line = close + 1;
        if header_line >= doc.len_lines() {
            return;
        }
        let header = doc.line_text(header_line).trim_end().to_string();
        let Some((a, b)) = aiask::enclosing_function(doc, header_line, 200) else { return };
        let a = a.max(header_line);
        let code: String = (a..b.min(a + 150)).map(|l| doc.line_text(l).trim_end().to_string() + "\n").collect();
        let tags: String = (caret_line..close).map(|l| doc.line_text(l).trim().to_string()).filter(|l| l.starts_with("* @")).map(|l| l + "\n").collect();
        let system = format!(
            "Tu documentes une fonction PHP. Lis son code et réponds uniquement par un objet JSON : {{\"summary\": \"une phrase qui dit ce que fait la fonction et pourquoi\", \"params\": {{\"$nom\": \"ce que représente ce paramètre, en quelques mots\"}}, \"return\": \"ce que la fonction renvoie, en quelques mots\"}}. Sois précis et concret, sans répéter le type ni le nom. {}",
            aiask::answer_language()
        );
        let user = format!("```php\n{code}```\nÉtiquettes à décrire :\n{tags}");
        let Ok(job) = aiask::ask(ctx, &model, system, user, 400) else { return };
        let path = doc.path.clone();
        self.doc_fill = Some(DocFill { job, path, header, near: header_line });
        self.message = Some((t("Rédaction du PHPDoc par l'IA…").into(), false));
    }

    /// À chaque image : la description arrivée entre dans le bloc.
    pub(super) fn doc_fill_poll(&mut self) {
        let Some(f) = &self.doc_fill else { return };
        if !f.job.done() {
            return;
        }
        let Some(f) = self.doc_fill.take() else { return };
        let (text, error) = f.job.shared.lock().map(|s| (s.text.clone(), s.error.clone())).unwrap_or_default();
        let parsed = if error.is_none() { parse(&text) } else { None };
        let Some(d) = parsed else {
            self.message = Some((t("L'IA n'a pas pu rédiger le PHPDoc").into(), true));
            return;
        };
        let Some(tab) = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(t) if t.doc.path == f.path => Some(t),
            _ => None,
        }) else {
            return;
        };
        let doc = &mut tab.doc;
        // Le bloc est retrouvé par l'en-tête de la fonction, près de l'endroit d'origine.
        let n = doc.len_lines();
        let lo = f.near.saturating_sub(80);
        let Some(header) = (lo..(f.near + 80).min(n)).filter(|&l| doc.line_text(l).trim_end() == f.header).min_by_key(|&l| l.abs_diff(f.near)) else { return };
        if header == 0 || doc.line_text(header - 1).trim() != "*/" {
            return;
        }
        let Some(open) = (header.saturating_sub(60)..header).rev().find(|&l| doc.line_text(l).trim() == "/**") else { return };
        let block: Vec<String> = (open..header).map(|l| doc.line_text(l).trim_end_matches(['\n', '\r']).to_string()).collect();
        let filled = fill(&block, &d);
        if filled == block {
            self.message = None;
            return;
        }
        let (start, end) = (doc.line_start(open), doc.line_start(header));
        let text = filled.join("\n") + "\n";
        doc.seal_history();
        doc.apply(vec![(start..end, text)], tenet_core::history::Kind::Other);
        doc.seal_history();
        self.message = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_empty_doc_lines_only() {
        let d = parse("Voici : {\"summary\": \"Calcule le niveau de revenu.\", \"params\": {\"$zip\": \"code postal\", \"people\": \"taille du foyer\"}, \"return\": \"niveau de 1 à 4\"}").unwrap();
        let block: Vec<String> = ["    /**", "     * ", "     *", "     * @param mixed $zip", "     * @param int $people déjà décrit", "     * @return int", "     */"].iter().map(|s| s.to_string()).collect();
        let out = fill(&block, &d);
        assert_eq!(out[1], "     * Calcule le niveau de revenu.");
        assert_eq!(out[2], "     *");
        assert_eq!(out[3], "     * @param mixed $zip code postal");
        assert_eq!(out[4], "     * @param int $people déjà décrit");
        assert_eq!(out[5], "     * @return int niveau de 1 à 4");
    }
}
