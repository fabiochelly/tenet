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

/// Les lignes de la fonction à partir de son en-tête : jusqu'à l'accolade qui ferme son corps
/// (comptage simple, chaînes et commentaires compris : assez juste pour une consigne).
pub(super) fn function_text(lines: &[String]) -> String {
    let mut depth = 0i32;
    let mut opened = false;
    let mut out = String::new();
    for l in lines {
        out.push_str(l);
        out.push('\n');
        for c in l.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if (opened && depth <= 0) || (!opened && l.trim_end().ends_with(';')) {
            break;
        }
    }
    out
}

/// La consigne (système, utilisateur) pour décrire la fonction `code`.
pub(super) fn prompt(code: &str, tags: &str) -> (String, String) {
    let system = format!(
        "Tu documentes une fonction PHP. Lis son code et réponds uniquement par un objet JSON : {{\"summary\": \"une phrase qui dit ce que fait la fonction\", \"params\": {{\"$nom\": \"ce que représente ce paramètre, en quelques mots\"}}, \"return\": \"ce que la fonction renvoie, en quelques mots\"}}. Sois précis et concret, sans répéter le type ni le nom. {}",
        aiask::answer_language()
    );
    (system, format!("```php\n{code}```\nÉtiquettes à décrire :\n{tags}"))
}

impl App {
    /// Après l'ajout d'un PHPDoc : demande sa description au modèle (rien sans modèle).
    pub(super) fn doc_fill_start(&mut self, ctx: &egui::Context) {
        let model = self.settings.local_model.clone();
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
        // La fonction lue dans le texte (l'arbre syntaxique n'a pas encore vu le bloc ajouté).
        let lines: Vec<String> = (header_line..(header_line + 150).min(doc.len_lines())).map(|l| doc.line_text(l).trim_end().to_string()).collect();
        let code = function_text(&lines);
        let tags: String = (caret_line..close).map(|l| doc.line_text(l).trim().to_string()).filter(|l| l.starts_with("* @")).map(|l| l + "\n").collect();
        let (system, user) = prompt(&code, &tags);
        let job = match aiask::ask(ctx, &model, system, user, 400) {
            Ok(j) => j,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        let path = doc.path.clone();
        let (icon, who) = crate::textai::writer(crate::textai::Use::Doc);
        if let Some(tab) = self.editor() {
            tab.view.writing = Some((caret_line, icon, tr!("{} rédige…", who)));
        }
        self.doc_fill = Some(DocFill { job, path, header, near: header_line });
        self.message = Some((tr!("Rédaction du PHPDoc par {}…", crate::textai::writer(crate::textai::Use::Doc).1), false));
    }

    /// À chaque image : la description arrivée entre dans le bloc.
    pub(super) fn doc_fill_poll(&mut self) {
        let Some(f) = &self.doc_fill else { return };
        if !f.job.done() {
            return;
        }
        let Some(f) = self.doc_fill.take() else { return };
        for t in &mut self.tabs {
            if let Tab::Editor(t) = t {
                t.view.writing = None;
            }
        }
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

    /// Avec le vrai modèle : `cargo test -p tenet-app real_model_describes -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_model_describes() {
        let src = "private function calculate_income_level($zip, $income, $people): int {\n    $d = (int)substr($zip, 0, 2);\n    $idf = $d === 75 || $d === 77 || $d === 78 || $d === 91 || $d === 92 || $d === 93 || $d === 94 || $d === 95;\n    $rows = $this->income_tables_2026($idf);\n    $people = max((int)$people, 1);\n    $plus = $people > 5 ? $people - 5 : 0;\n    [$v1, $v2, $v3] = $rows[min($people, 5)];\n    if ($income <= $v1 + $plus * 5000) return 1;\n    if ($income <= $v2 + $plus * 6000) return 2;\n    if ($income <= $v3 + $plus * 8000) return 3;\n    return 4;\n}\n";
        let lines: Vec<String> = src.lines().map(String::from).collect();
        let code = function_text(&lines);
        let (system, user) = prompt(&code, "* @param mixed $zip\n* @param mixed $income\n* @param mixed $people\n* @return int\n");
        let ctx = egui::Context::default();
        let t0 = std::time::Instant::now();
        let job = aiask::ask(&ctx, "", system, user, 400).unwrap();
        while !job.done() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let s = job.shared.lock().unwrap();
        println!("{:?} en {:?}\n{}\n{:?}", s.error, t0.elapsed(), s.text, parse(&s.text));
    }

    #[test]
    fn function_text_stops_at_its_brace() {
        let l: Vec<String> = ["function f() {", "  if (x) { y(); }", "}", "function g() {}"].iter().map(|s| s.to_string()).collect();
        assert_eq!(function_text(&l), "function f() {\n  if (x) { y(); }\n}\n");
    }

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
