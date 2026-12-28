//! Les formulaires de l'agent (corriger un bug, ajouter, renommer, sécurité, performance) : un
//! déroulé fixe plutôt qu'un agent libre, à la portée d'un modèle local.
//!
//! « Renommer » n'emploie pas le modèle : c'est un calcul. « Ajouter » demande un plan court, dont
//! l'utilisateur coche les étapes. Les trois autres suivent le même déroulé :
//!
//! 1. **Diagnostic** d'une seule fonction : les alertes déjà connues des analyseurs, puis une
//!    question étroite à la fois (les variables, les échecs…). Chaque question qui trouve
//!    quelque chose est posée une seconde fois dans un contexte neuf ; ne restent que les défauts
//!    trouvés les deux fois, à la même ligne et pour la même raison.
//! 2. **Choix** : l'utilisateur coche ce qu'il faut corriger.
//! 3. **Correction** de ce qui est coché, sans plan ni critique, avec les contrôles et la
//!    relecture de l'agent. Les copies du fichier (une par langue) reçoivent la même
//!    modification, recopiée ligne à ligne, sans le modèle.
//!
//! Mesuré sur un vrai bug : « trouve les bugs » donnait de fausses pistes à chaque essai, « vérifie
//! seulement les variables » le trouvait à chaque fois.

use super::*;

/// Ce que demande le formulaire.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Kind {
    #[default]
    Bug,
    Add,
    Rename,
    Security,
    Performance,
    /// La demande libre, sans formulaire.
    Free,
}

/// Une question du diagnostic : son nom, et ce qui est demandé au modèle.
pub struct Check {
    pub name: &'static str,
    /// Cochée au départ (les autres ont donné plus de fausses alertes).
    pub default: bool,
    ask: &'static str,
}

const BUG: &[Check] = &[
    Check { name: "Variables", default: true, ask: "Every variable of this function: is it declared here, assigned before it is read, and does an assignment overwrite something global (see the definitions above)?" },
    Check { name: "Échecs", default: true, ask: "Failures: what happens if a request fails, an answer is malformed, a query returns nothing, or an element is missing?" },
    Check { name: "État", default: true, ask: "State left behind after the function ends, or when it is called twice in a row." },
    Check { name: "Conditions", default: false, ask: "Conditions and branches: for each one, what makes it true, and does the branch do what it should? Use the definitions above to know what a value means; if they do not tell, it is not a proven defect." },
    Check { name: "Données", default: false, ask: "Values received and sent: is each one read from the right place and in the right format? If the format is not visible in the code above, it is not a proven defect." },
];

const SECURITY: &[Check] = &[
    Check { name: "Requêtes SQL", default: true, ask: "SQL only. For each value put into a query: where does it come from (request, parameter, constant), and is it escaped, bound or cast before it gets there? A parameter that is meant to hold a piece of SQL written by the callers is a defect only if a caller shown above puts an outside value in it unprotected." },
    Check { name: "Affichage", default: true, ask: "HTML and JavaScript output only. For each value written into a page: where does it come from, and is it escaped for that place (HTML text, attribute, script)?" },
    Check { name: "Droits d'accès", default: true, ask: "Access rights only. Can someone read or change a record that is not theirs by sending another identifier? Look at what is checked here and in the definitions above. If the check may be done by a caller that is not shown, it is not proven." },
    Check { name: "Fichiers et commandes", default: true, ask: "File paths, included files, shell commands, unserialize and eval only: does an outside value reach one of them without being restricted?" },
];

const PERFORMANCE: &[Check] = &[
    Check { name: "Requêtes répétées", default: true, ask: "Database queries, file reads and network calls only: is one of them inside a loop, or done several times with the same result? Look also inside the functions called from a loop (definitions above)." },
    Check { name: "Lectures inutiles", default: true, ask: "Data read for nothing only: rows or columns fetched and never used, filtering done after reading everything, a missing limit, work done before an early return that makes it useless." },
    Check { name: "Boucles", default: true, ask: "Loops only: is an expensive computation repeated with the same operands, or a list searched inside another loop where an index by key would do?" },
];

/// Les cases « À vérifier » d'un formulaire.
pub fn checks(kind: Kind) -> &'static [Check] {
    match kind {
        Kind::Bug => BUG,
        Kind::Security => SECURITY,
        Kind::Performance => PERFORMANCE,
        _ => &[],
    }
}

/// Les champs d'un formulaire : libellé, exemple. Toujours dans cet ordre : la demande, une
/// précision, ce qui ne doit pas changer, puis les champs propres au formulaire.
pub fn fields(kind: Kind) -> &'static [(&'static str, &'static str)] {
    match kind {
        Kind::Bug => &[("Ce qui se passe", "Ex. : après un envoi, les documents ne s'ouvrent plus."), ("Ce qui devrait se passer", "Facultatif"), ("À ne pas changer", "Ex. : les valeurs renvoyées, l'affichage.")],
        Kind::Security => &[("Ce que vous craignez", "Facultatif"), ("Valeurs à continuer d'accepter", "Ex. : les noms avec apostrophe, les recherches entre guillemets."), ("À ne pas changer", "Ex. : les valeurs renvoyées, l'affichage.")],
        Kind::Performance => &[("Ce qui est lent", "Facultatif"), ("Volumes", "Ex. : 3 000 clients, page relue chaque minute."), ("À ne pas changer", "Ex. : l'ordre des lignes.")],
        Kind::Add => &[("Quoi ajouter", "Ex. : un paramètre $limit facultatif."), ("Résultat attendu", "Ex. : au plus $limit lignes au total ; sans lui, rien ne change."), ("À ne pas changer", "Facultatif"), ("Exemple à imiter", "Le nom d'une fonction du projet, facultatif")],
        Kind::Rename => &[("Nom actuel", "Ex. : is_my_meeting"), ("Nouveau nom", "Ex. : is_own_meeting")],
        Kind::Free => &[],
    }
}

/// Le formulaire. Chaque sorte garde ses textes et ses cases quand on passe de l'une à l'autre.
#[derive(Clone, Default, Debug)]
pub struct Form {
    pub kind: Kind,
    /// Par sorte, un texte par champ (voir `fields`).
    pub texts: [[String; 4]; 6],
    /// Par sorte, une case par question (voir `checks`).
    pub checks: [Vec<bool>; 6],
    /// Les alertes des analyseurs dans la fonction : ligne (à partir de 1), message, outil.
    pub known: Vec<(usize, String, &'static str)>,
    /// Le fichier de l'éditeur et la ligne du curseur (à partir de 1).
    pub at: Option<(String, usize)>,
}

impl Form {
    pub fn new(kind: Kind) -> Self {
        let on = |k: Kind| checks(k).iter().map(|c| c.default).collect::<Vec<_>>();
        let mut f = Self { kind, ..Default::default() };
        for k in [Kind::Bug, Kind::Security, Kind::Performance] {
            f.checks[k as usize] = on(k);
        }
        f
    }

    /// Le champ `i` de la sorte choisie, sans les blancs autour.
    pub fn text(&self, i: usize) -> &str {
        self.texts[self.kind as usize][i].trim()
    }

    /// Assez rempli pour être lancé ? `function` : le curseur est dans une fonction.
    pub fn ready(&self, function: bool) -> bool {
        match self.kind {
            Kind::Bug => function && (self.checks[0].contains(&true) || !self.text(0).is_empty() || !self.text(1).is_empty()),
            Kind::Security | Kind::Performance => function && (self.checks[self.kind as usize].contains(&true) || !self.text(0).is_empty()),
            Kind::Add => !self.text(0).is_empty() && (function || self.at.is_some()),
            Kind::Rename => !self.text(0).is_empty() && !self.text(1).is_empty() && self.text(0) != self.text(1),
            Kind::Free => false,
        }
    }

    /// Ce que l'utilisateur décrit, comme une question du diagnostic ; ou "".
    fn symptom(&self) -> String {
        let (a, b) = (self.text(0), self.text(1));
        match self.kind {
            Kind::Bug => match (a.is_empty(), b.is_empty()) {
                (true, true) => String::new(),
                (false, true) => format!("What happens: {a}"),
                (true, false) => format!("What should happen: {b}"),
                _ => format!("What happens: {a}\nWhat should happen: {b}"),
            },
            _ => a.to_string(),
        }
    }

    /// Ce que l'utilisateur sait des données : un fait donné avec le code.
    fn context(&self) -> String {
        match (self.kind, self.text(1)) {
            (_, "") => String::new(),
            (Kind::Security, b) => format!("\n\nLegitimate values that must keep working: {b}"),
            (Kind::Performance, b) => format!("\n\nVolumes given by the user: {b}"),
            _ => String::new(),
        }
    }
}

/// Ce qu'il faut faire d'une demande.
#[derive(Clone, Default, Debug)]
pub enum Mode {
    /// La demande libre : plan, critique, application, contrôles, relecture.
    #[default]
    Free,
    /// Première étape d'un formulaire : tout ce qui mène à la liste à cocher.
    Prepare(Form),
    /// Seconde étape : faire ce qui est coché, et dans ces copies du fichier.
    Fix { chosen: Vec<Item>, copies: Vec<String>, form: Form },
}

impl Mode {
    /// Un formulaire : l'utilisateur a choisi ce qui doit changer.
    pub fn guided(&self) -> bool {
        !matches!(self, Self::Free)
    }

    /// Sans modèle : le renommage est un calcul.
    pub fn local(&self) -> bool {
        matches!(self, Self::Prepare(f) | Self::Fix { form: f, .. } if f.kind == Kind::Rename)
    }
}

/// Un défaut annoncé par le modèle.
#[derive(Clone, Debug, PartialEq)]
struct Defect {
    line: usize,
    what: String,
    when: String,
}

/// Les défauts d'une réponse, limités aux lignes de la fonction.
fn defects(v: &Value, first: usize, last: usize) -> Vec<Defect> {
    v["defects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let line = d["line"].as_u64().map(|n| n as usize).or_else(|| s(d, "line").split(|c: char| !c.is_ascii_digit()).find_map(|x| x.parse().ok()))?;
            // Parfois comptée depuis le début de la fonction, malgré les numéros donnés.
            let line = if line < first && (1..=last + 1 - first).contains(&line) { first + line - 1 } else { line };
            let what = s(d, "what").trim().to_string();
            ((first..=last).contains(&line) && !what.is_empty()).then(|| Defect { line, what, when: s(d, "when").trim().to_string() })
        })
        .take(4)
        .collect()
}

/// Les défauts trouvés les deux fois : même ligne, à une près.
fn agreed(a: Vec<Defect>, b: &[Defect]) -> Vec<(Defect, Defect)> {
    a.into_iter().filter_map(|x| b.iter().find(|y| x.line.abs_diff(y.line) <= 1).cloned().map(|y| (x, y))).collect()
}

/// Les noms affectés dans un morceau de JavaScript (`x = …`, `let x = …`).
fn assigned_names(code: &str) -> BTreeSet<String> {
    static ASSIGN: OnceLock<regex::Regex> = OnceLock::new();
    let re = ASSIGN.get_or_init(|| regex::Regex::new(r"(?m)^\s*(?:(?:let|const|var)\s+)?([A-Za-z_$][\w$]*)\s*=[^=>]").expect("motif"));
    re.captures_iter(code).map(|c| c[1].to_string()).collect()
}

/// Reporte dans une copie du fichier les modifications faites entre `old` et `new`, toutes dans
/// les lignes [start, end) d'`old`. `None` si la copie ne s'y prête pas : autre longueur, lignes
/// remplacées différentes (un texte traduit), ou modification hors de la zone.
fn copy_changes(old: &str, new: &str, start: usize, end: usize, copy: &str) -> Option<String> {
    let (a, b, c): (Vec<&str>, Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect(), copy.split('\n').collect());
    let block = a.get(start..end)?;
    let mut starts = c.iter().enumerate().filter(|(_, l)| **l == block[0]).map(|(i, _)| i);
    let at = starts.next()?;
    if starts.next().is_some() {
        return None;
    }
    let there = c.get(at..at + block.len())?;
    let same = block.iter().zip(there).filter(|(x, y)| x == y).count();
    // La même fonction, à quelques textes traduits près.
    if there.last() != block.last() || same * 10 < block.len() * 7 {
        return None;
    }
    let mut out = c.clone();
    let mut changes: Vec<_> = tenet_core::diff::line_changes(&a, &b).into_iter().collect();
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|h| std::cmp::Reverse(h.old.start));
    for h in changes {
        if h.old.start < start || h.old.end > end {
            return None;
        }
        let r = h.old.start - start + at..h.old.end - start + at;
        if a[h.old.clone()] != c[r.clone()] {
            return None;
        }
        out.splice(r, b[h.lines].iter().copied());
    }
    Some(out.join("\n"))
}

/// Les signatures des fonctions d'un fichier, avec leur ligne.
fn outline(lines: &[&str], max: usize) -> String {
    static F: OnceLock<regex::Regex> = OnceLock::new();
    let re = F.get_or_init(|| regex::Regex::new(r"^\s*(?:(?:public|private|protected|static|final|abstract|async|export|pub)\s+)*(?:function|class|interface|trait|def|fn)\s+&?\w+").expect("motif"));
    lines.iter().enumerate().filter(|(_, l)| re.is_match(l)).take(max).map(|(i, l)| format!("{:5}| {}", i + 1, l.trim_end().trim_end_matches('{').chars().take(160).collect::<String>())).collect::<Vec<_>>().join("\n")
}

fn is_name(x: &str) -> bool {
    let x = x.strip_prefix('$').unwrap_or(x);
    x.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && x.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Le motif d'une définition de `name` (déjà échappé), en PHP, JavaScript, Python ou Rust.
fn definition(name: &str) -> String {
    format!(r"\b(?:function|class|interface|trait|enum|struct|def|fn|const|let|var)\s+(?:&\s*|\*\s*)?{name}\b")
}

/// Endroits incertains montrés, au plus.
const MAYBE: usize = 30;

/// Un fichier de code, où le nom peut vraiment être employé.
fn code_file(rel: &str) -> bool {
    rel.rsplit_once('.').is_some_and(|(_, e)| ["php", "phtml", "inc", "js", "mjs", "cjs", "jsx", "ts", "tsx", "vue", "html", "htm", "twig", "tpl", "py", "rs"].contains(&e))
}

/// Le langage d'un fichier, en gros : une fonction JavaScript et une classe PHP de même nom
/// n'ont rien à voir.
fn family(rel: &str) -> &'static str {
    match rel.rsplit_once('.').map_or("", |(_, e)| e) {
        "php" | "phtml" | "inc" => "php",
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "vue" => "js",
        "py" => "py",
        "rs" => "rs",
        _ => "",
    }
}

/// Ce que désigne le nom à renommer.
struct Owner {
    /// Le fichier de sa définition, et sa classe si c'est une méthode ou une constante de classe.
    file: String,
    class: Option<String>,
    /// Une fonction ou une méthode (elle s'emploie suivie d'une parenthèse).
    call: bool,
    /// La seule définition de ce nom dans le projet (les copies d'un même fichier comptent pour une).
    only: bool,
}

#[derive(Debug, PartialEq)]
enum Judged {
    Sure,
    Maybe(&'static str),
    /// Très peu probable (adresse web, fichier généré) : compté, pas montré.
    Unlikely,
    /// Autre chose que ce nom (une variable `$nom` pour une fonction `nom`).
    Other,
}

impl Owner {
    fn find(old: &str, texts: &[(String, String)], at: Option<&str>) -> Self {
        let name = regex::escape(old);
        let def = regex::Regex::new(&definition(&name)).expect("motif");
        let func = regex::Regex::new(&format!(r"\b(?:function|def|fn)\s+(?:&\s*|\*\s*)?{name}\b|\b(?:const|let|var)\s+{name}\s*=\s*(?:async\b|function\b|\([^()]*\)\s*=>|\w+\s*=>)")).expect("motif");
        static CLASS: OnceLock<regex::Regex> = OnceLock::new();
        let class = CLASS.get_or_init(|| regex::Regex::new(r"^\s*(?:(?:abstract|final|readonly|export|default|pub)\s+)*(?:class|interface|trait|enum)\s+(\w+)").expect("motif"));
        let mut defs: Vec<(String, Option<String>, bool)> = Vec::new();
        for (rel, text) in texts {
            let (mut inside, mut depth) = (None, 0);
            for l in text.split('\n') {
                let indent = l.len() - l.trim_start().len();
                if let Some(c) = class.captures(l) {
                    (inside, depth) = (Some(c[1].to_string()), indent);
                } else if indent <= depth && l.trim_start().starts_with('}') {
                    inside = None;
                }
                // Une variable locale de même nom, en JavaScript, n'est pas la définition cherchée.
                let local = indent > 0 && inside.is_none() && !func.is_match(l);
                if def.is_match(l) && !local && !commented(l, l.find(old).unwrap_or(0)) {
                    let own = inside.clone().filter(|c| c != old);
                    defs.push((rel.clone(), own, func.is_match(l)));
                }
            }
        }
        // Celle du fichier de l'éditeur, sinon une fonction ou une classe plutôt qu'une variable.
        let (file, class, call) = defs.iter().find(|d| Some(d.0.as_str()) == at).or(defs.iter().find(|d| d.2)).or(defs.first()).cloned().unwrap_or_default();
        defs.retain(|d| family(&d.0) == family(&file) && (d.2 || !call));
        let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let mut places: Vec<(String, Option<String>)> = defs.iter().map(|d| (base(&d.0), d.1.clone())).collect();
        places.sort();
        places.dedup();
        let only = places.len() == 1;
        Self { file, class, call, only }
    }

    /// L'endroit `col` de la ligne `l` désigne-t-il ce nom ?
    fn judge(&self, old: &str, rel: &str, l: &str, col: usize, in_function: bool) -> Judged {
        let bare = old.trim_start_matches('$');
        let (before, after) = (&l[..col], l[col + bare.len()..].trim_start());
        if old.starts_with('$') {
            return if !before.ends_with('$') {
                Judged::Other
            } else if in_function {
                Judged::Sure
            } else {
                Judged::Maybe("hors de la fonction du curseur")
            };
        }
        if before.ends_with('$') && !before.ends_with("::$") {
            return Judged::Other;
        }
        if l.len() > 2000 || rel.contains(".min.") {
            return Judged::Unlikely;
        }
        if self.file.is_empty() {
            return Judged::Maybe("définition introuvable");
        }
        let head = before.trim_end();
        let member = ["->", "::", "."].iter().any(|o| head.ends_with(o));
        // `"{$this->nom()}"` : du code, bien qu'entre guillemets.
        if commented(l, col) || (quoted(before) && !head.ends_with("->")) {
            // Un appel, une route (`méthode@classe`) ou le nom seul entre guillemets (rappel PHP).
            let alone = family(rel) == "php" && before.ends_with(['\'', '"']) && after.starts_with(['\'', '"']);
            let route = if self.call { self.class.is_some() && after.starts_with('@') } else { before.ends_with('@') || after.starts_with("::") };
            let cited = (self.call && after.starts_with('(')) || route || (alone && family(&self.file) == "php");
            return if cited && code_file(rel) { Judged::Maybe("dans un texte ou un commentaire") } else { Judged::Unlikely };
        }
        if family(rel) != family(&self.file) {
            // Du JavaScript dans une page, par exemple : un appel seulement.
            return if self.call && after.starts_with('(') && !member && code_file(rel) { Judged::Maybe("autre langage") } else { Judged::Unlikely };
        }
        if regex::Regex::new(&format!(r"{}$", definition(&regex::escape(bare)))).is_ok_and(|r| r.is_match(&l[..col + bare.len()])) {
            static VARIABLE: OnceLock<regex::Regex> = OnceLock::new();
            let variable = VARIABLE.get_or_init(|| regex::Regex::new(r"\b(?:const|let|var)\s+$").expect("motif")).is_match(before);
            let function = ["async", "function", "("].iter().any(|x| after.trim_start_matches('=').trim_start().starts_with(x));
            // `let docs = …` : une variable locale qui porte le nom de la fonction.
            if self.call && variable && !function {
                return Judged::Other;
            }
            return if self.only || rel == self.file { Judged::Sure } else { Judged::Maybe("autre définition du même nom") };
        }
        if self.call && !after.starts_with('(') {
            // `data.docs` : le champ d'un objet, pas la fonction.
            if member && self.class.is_none() {
                return Judged::Unlikely;
            }
            // `f(docs)` peut passer la fonction ; `docs.length` ou `docs = 1` parlent d'une variable.
            return if member || after.is_empty() || after.starts_with([')', ',', ';', '}']) { Judged::Maybe("sans parenthèse : peut-être autre chose") } else { Judged::Unlikely };
        }
        if !member {
            return if self.class.is_some() {
                Judged::Maybe("sans classe devant")
            } else if self.only {
                Judged::Sure
            } else {
                Judged::Maybe("plusieurs définitions de ce nom")
            };
        }
        let who: String = head.trim_end_matches(['-', '>', ':', '.', '?']).chars().rev().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '$')).collect::<Vec<_>>().into_iter().rev().collect();
        let Some(class) = &self.class else {
            return if who == "window" && self.only { Judged::Sure } else { Judged::Maybe("membre d'un objet") };
        };
        if matches!(who.as_str(), "$this" | "self" | "static" | "this") {
            return if self.only || rel == self.file { Judged::Sure } else { Judged::Maybe("autre classe") };
        }
        if who == *class {
            Judged::Sure
        } else if head.ends_with("::") && who.chars().next().is_some_and(char::is_alphabetic) && who != "parent" {
            // Une classe fille peut l'hériter.
            Judged::Maybe("autre classe")
        } else if self.only {
            Judged::Sure
        } else {
            Judged::Maybe("plusieurs définitions de ce nom")
        }
    }
}

/// La fin de `before` est-elle entre guillemets ?
fn quoted(before: &str) -> bool {
    let (mut open, mut skip) = (None, false);
    for c in before.chars() {
        if skip {
            skip = false;
        } else if c == '\\' {
            skip = true;
        } else if open == Some(c) {
            open = None;
        } else if open.is_none() && matches!(c, '\'' | '"' | '`') {
            open = Some(c);
        }
    }
    open.is_some()
}

/// L'endroit `col` est-il dans un commentaire (ligne seule, ou fin de ligne) ?
fn commented(l: &str, col: usize) -> bool {
    let x = l.trim_start();
    if x.starts_with("//") || x.starts_with("/*") || x.starts_with("* ") || x.starts_with("# ") {
        return true;
    }
    let before = &l[..col];
    before.match_indices("//").any(|(i, _)| !quoted(&before[..i]) && !before[..i].ends_with(':'))
}

impl Run<'_> {
    /// La première étape du formulaire.
    pub(super) fn prepare(&mut self, form: &Form) -> Result<End, String> {
        match form.kind {
            Kind::Add => self.plan_addition(form),
            Kind::Rename => self.find_names(form),
            _ => self.diagnose(form),
        }
    }

    /// Le diagnostic d'une fonction : `End::Choose`, avec les défauts dans `State::findings`.
    fn diagnose(&mut self, form: &Form) -> Result<End, String> {
        let Some(c) = self.w.req.cursor.clone() else { return Err(t("placez le curseur dans une fonction").into()) };
        self.phase(Phase::Questions);
        let mut found: Vec<Item> = Vec::new();
        let known = match form.kind {
            Kind::Bug => form.known.clone(),
            Kind::Security => {
                let region = crate::aiask::Region { start: c.start - 1, end: c.end, text: c.text.clone() };
                crate::aiask::static_security(&region).into_iter().map(|f| (f.line + 1, f.problem, "Tenet")).collect()
            }
            _ => Vec::new(),
        };
        for (line, message, tool) in &known {
            found.push(Item { text: message.clone(), place: format!("{}:{line}", c.rel), severity: "high".into(), reason: tr!("signalé par {}", tool), ..Default::default() });
        }
        self.publish(&mut found);
        let lines: Vec<&str> = c.text.split('\n').collect();
        let symptom = form.symptom();
        // Le code d'abord, la question à la fin : le serveur ne relit pas ce qui est commun.
        let base = format!("{}, lines {}-{}:\n\n{}{}{}{}{}", c.rel, c.start, c.end, numbered(&lines, c.start), self.collisions(&c), self.definitions_of(&called_names(&c.text), Some(&c)), if form.kind == Kind::Bug { String::new() } else { self.callers(&c) }, form.context());
        let mut asks: Vec<(&str, String)> = Vec::new();
        if !symptom.is_empty() {
            asks.push((t("Ce que vous décrivez"), format!("The user reports this problem:\n{symptom}\n\nWhich lines of this function cause it? Follow the values step by step. If this function does not cause it, there is no defect.")));
        }
        asks.extend(checks(form.kind).iter().zip(&form.checks[form.kind as usize]).filter(|(_, on)| **on).map(|(k, _)| (t(k.name), k.ask.to_string())));
        let total = asks.len();
        for (i, (name, ask)) in asks.into_iter().enumerate() {
            self.note(tr!("Question {}/{} : {}", i + 1, total, name));
            let first = self.ask_defects(form.kind, &base, &ask, &c)?;
            if first.is_empty() {
                continue;
            }
            let second = self.ask_defects(form.kind, &base, &ask, &c)?;
            for (a, b) in agreed(first, &second) {
                if !self.same_and_proven(&base, &a, &b)? {
                    self.note(tr!("Écarté, ligne {} : les deux réponses ne concordent pas", a.line));
                    continue;
                }
                let place = format!("{}:{}", c.rel, a.line);
                // Déjà trouvé à cette ligne par un analyseur ou une autre question.
                match found.iter_mut().find(|f| f.place == place) {
                    Some(f) => {
                        if f.detail.is_empty() {
                            f.detail = a.when;
                        }
                        if !f.reason.contains(name) {
                            f.reason = format!("{} · {name}", f.reason);
                        }
                    }
                    None => found.push(Item { text: a.what, detail: a.when, place, severity: "medium".into(), reason: tr!("trouvé deux fois : {}", name), ..Default::default() }),
                }
            }
            self.publish(&mut found);
        }
        if found.is_empty() {
            return Ok(End::NoChange(t("Aucun défaut trouvé deux fois de suite dans cette fonction. Décrivez ce qui se passe, ou cochez d'autres vérifications.").into()));
        }
        let copies = self.copies(&c);
        set(self.w, |s| s.copies = copies);
        Ok(End::Choose)
    }

    fn publish(&self, found: &mut [Item]) {
        for (i, f) in found.iter_mut().enumerate() {
            f.id = i as i64 + 1;
        }
        set(self.w, |s| s.findings = found.to_vec());
    }

    fn ask_defects(&self, kind: Kind, base: &str, ask: &str, c: &Cursor) -> Result<Vec<Defect>, String> {
        let lang = crate::aiask::answer_language();
        let when = match kind {
            Kind::Security => "when: what an attacker sends, through which caller, and what they get.",
            Kind::Performance => "what: name the wasted work. when: how many times it runs and what each run costs, from the code and the volumes given. Work that runs once and costs little is not a defect.",
            _ => "when: the concrete situation where it goes wrong, and what the user sees.",
        };
        let msgs = [
            json!({"role": "system", "content": format!("You are a careful code reviewer. You check ONE thing at a time and only report what the code shown proves. Write the text values of the JSON in the user's language ({lang})")}),
            json!({"role": "user", "content": format!("{base}\n\nCheck ONE thing only, ignore everything else.\n{ask}\n\nAnswer JSON only: {}\nwhat: the defect in one sentence. {when} An empty list if there is no proven defect. line: the number printed before the line. Language of what and when: {lang}", r#"{"defects":[{"line":12,"what":"...","when":"..."}]}"#)}),
        ];
        Ok(self.ask_json(&msgs, "defects")?.map(|v| defects(&v, c.start, c.end)).unwrap_or_default())
    }

    /// Deux réponses à la même ligne décrivent-elles le même défaut, et le code le prouve-t-il ?
    fn same_and_proven(&self, base: &str, a: &Defect, b: &Defect) -> Result<bool, String> {
        let msgs = [
            json!({"role": "system", "content": "You are a strict code reviewer. You compare two reports about the same code."}),
            json!({"role": "user", "content": format!("{base}\n\nReport A, line {}: {} {}\nReport B, line {}: {} {}\n\nsame: do both reports describe the same defect, for the same reason? proven: does the code shown prove it, without guessing a format, a convention or an intention?\nAnswer JSON only: {}", a.line, a.what, a.when, b.line, b.what, b.when, r#"{"same":true,"proven":true}"#)}),
        ];
        let v = self.ask_json(&msgs, "same")?.unwrap_or_default();
        Ok(v["same"].as_bool() == Some(true) && v["proven"].as_bool() == Some(true))
    }

    /// JavaScript : ce qui porte déjà, au premier niveau d'un fichier, un nom affecté ici.
    fn collisions(&self, c: &Cursor) -> String {
        if !crate::jspolicy::is_js(Path::new(&c.rel)) {
            return String::new();
        }
        let names = assigned_names(&c.text);
        if names.is_empty() {
            return String::new();
        }
        let list = names.iter().map(|n| regex::escape(n)).collect::<Vec<_>>().join("|");
        let Ok(re) = regex::Regex::new(&format!(r"^(?:(?:async\s+)?function\s*\*?\s*|(?:let|const|var)\s+)(?:{list})(?:[^\w$]|$)")) else { return String::new() };
        let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let (hits, _) = self.grep(&re, &["*.js".into()], 40);
        // Les copies du même fichier (une par langue) ne sont pas chargées ensemble.
        let hits: Vec<String> = hits.into_iter().filter(|h| h.split(':').next().is_some_and(|p| p == c.rel || base(p) != base(&c.rel))).take(15).collect();
        if hits.is_empty() { String::new() } else { format!("\n\nGlobal definitions that have the same name as a variable assigned in this function:\n{}", hits.join("\n")) }
    }

    /// Les lignes du projet qui appellent cette fonction : d'où viennent ses paramètres, et
    /// combien de fois elle sert.
    fn callers(&self, c: &Cursor) -> String {
        let Some(name) = functions(&c.text).into_iter().min_by_key(|(_, body)| c.text.find(body.as_str())).map(|(n, _)| n) else { return String::new() };
        let Ok(re) = regex::Regex::new(&format!(r"\b{}\s*\(", regex::escape(&name))) else { return String::new() };
        let top = |p: &str| p.split('/').next().unwrap_or("").to_string();
        let (hits, _) = self.grep(&re, &[], 200);
        let inside = |h: &str| {
            let mut p = h.splitn(3, ':');
            p.next() == Some(c.rel.as_str()) && p.next().and_then(|n| n.parse().ok()).is_some_and(|n: usize| (c.start..=c.end).contains(&n))
        };
        let mut hits: Vec<String> = hits.into_iter().filter(|h| !inside(h) && !h.contains("function ")).collect();
        hits.sort_by_key(|h| top(h) != top(&c.rel));
        hits.truncate(15);
        if hits.is_empty() { format!("\n\nNo line of the project calls {name} by its name (it may be called through a route or a callback).") } else { format!("\n\nLines that call {name}:\n{}", hits.join("\n")) }
    }

    /// Les autres fichiers de même nom qui contiennent la même fonction.
    fn copies(&self, c: &Cursor) -> Vec<String> {
        let name = c.rel.rsplit('/').next().unwrap_or(&c.rel);
        let Some(first) = c.text.split('\n').next().filter(|l| !l.trim().is_empty()) else { return Vec::new() };
        let Ok(re) = regex::Regex::new(&format!("^{}\\r?$", regex::escape(first))) else { return Vec::new() };
        let (hits, _) = self.grep(&re, &[name.to_string()], 40);
        let mut files: Vec<String> = hits.iter().filter_map(|h| h.split(':').next()).filter(|p| *p != c.rel).map(String::from).collect();
        files.dedup();
        files
    }

    /// La seconde étape : ce qui est coché, et rien d'autre.
    pub(super) fn fix(&mut self, chosen: &[Item], copies: &[String], form: &Form) -> Result<End, String> {
        match form.kind {
            Kind::Add => return self.add(chosen, form),
            Kind::Rename => return self.rename(chosen, form),
            _ => {}
        }
        let keep = form.text(2);
        let Some(c) = self.w.req.cursor.clone() else { return Err(t("placez le curseur dans une fonction").into()) };
        // La fonction a pu bouger ou changer depuis le diagnostic.
        let src = self.text(&c.rel).unwrap_or_default().replace("\r\n", "\n");
        let now: Vec<&str> = src.split('\n').collect();
        if now.get(c.start - 1..c.end).map(|l| l.join("\n")).as_deref() != Some(c.text.as_str()) {
            return Err(t("cette fonction a changé depuis le diagnostic : relancez-le").into());
        }
        set(self.w, |s| s.findings = chosen.to_vec());
        let mut task = format!("Fix the defects listed below in the function shown ({}, lines {}-{}), and nothing else. The user has confirmed that these defects are real: the behavior they describe must change.", c.rel, c.start, c.end);
        // Le correcteur et la relecture voient les mêmes faits que le diagnostic.
        task.push_str(&self.collisions(&c));
        task.push_str(match form.kind {
            Kind::Security => "\nProtect the value where it is used, with the helpers the project already has (escaping, binding, casting, checking the right). Never reject, strip or alter characters: every legitimate value must still be accepted and give the same result, including names with quotes and the pieces of SQL the callers write themselves. If a defect cannot be fixed inside this function without breaking a caller, leave it and say so.",
            Kind::Performance => "\nThe result must stay identical: same rows, same order, same keys, same types, also when there is no data. Do not add a cache that could serve outdated data.",
            _ => "",
        });
        if form.kind != Kind::Bug {
            task.push_str(&self.callers(&c));
        }
        task.push_str(&form.context());
        if !keep.is_empty() {
            task.push_str(&format!("\nThis must not change: {keep}"));
        }
        let approved: Vec<Value> = chosen.iter().map(|f| json!({"id": f.id, "files": [c.rel], "where": f.place, "what": format!("Fix: {}", f.text), "situation": f.detail})).collect();
        self.scope.insert(c.rel.clone());
        self.mirror = Some((c.rel.clone(), c.start - 1, c.end, copies.to_vec()));
        let findings = Value::Array(approved.clone());
        self.apply(&task, &self.cursor_text(), &findings, &approved, "none")
    }

    /// « Ajouter » : un plan court, établi à partir de faits déjà réunis ; l'utilisateur en coche
    /// les étapes.
    fn plan_addition(&mut self, form: &Form) -> Result<End, String> {
        self.phase(Phase::Plan);
        let lang = crate::aiask::answer_language();
        let (rel, line) = match (&self.w.req.cursor, &form.at) {
            (Some(c), _) => (c.rel.clone(), c.start),
            (None, Some(at)) => at.clone(),
            _ => return Err(t("ouvrez le fichier où ajouter").into()),
        };
        let src = self.text(&rel).ok_or_else(|| tr!("fichier illisible : {}", rel))?;
        let lines: Vec<&str> = src.split('\n').collect();
        let mut facts = match &self.w.req.cursor {
            Some(c) => format!("{}{}", self.cursor_text(), self.callers(c)),
            None => {
                let (a, b) = (line.saturating_sub(40).max(1), (line + 40).min(lines.len()));
                format!("\n\nThe user's cursor is at line {line} of {rel}:\n\n{}", numbered(&lines[a - 1..b.max(a)], a))
            }
        };
        let outline = outline(&lines, 80);
        if !outline.is_empty() {
            facts.push_str(&format!("\n\nFunctions of {rel}:\n{outline}"));
        }
        let wanted: BTreeSet<String> = caps(r"[A-Za-z_]\w{2,}", form.text(3), 0).into_iter().collect();
        if !wanted.is_empty() {
            facts.push_str(&format!("\n\nThe user wants the same style as: {}{}", form.text(3), self.definitions_of(&wanted, None)));
        }
        let task = self.addition(form);
        let shape = r#"{"steps":[{"id":1,"file":"path","where":"after function x, or the lines to change","what":"precise change, with names, parameters, types and the value returned in each case"}],"assumptions":["what you had to guess, if anything"]}"#;
        let mut msgs = vec![
            json!({"role": "system", "content": format!("You are a careful senior developer. You prepare a short plan; you cannot edit in this phase.\n{RULES}\nWrite the text values of the JSON in the user's language ({lang})")}),
            json!({"role": "user", "content": format!("{task}{facts}\n\nMost of what you need is above. Search or read only what is missing, in a few calls. Then answer with JSON only, at most 6 steps, the fewest possible but covering the whole request (the code itself, not only its documentation), in existing files only, no optional extra:\n{shape}\nLanguage of the text values: {lang}")}),
        ];
        let parse = |x: &str| parse_json(x).filter(|v| v["steps"].is_array());
        let mut plan = self.agent_loop(&mut msgs, &["search", "read"], 10)?.as_deref().and_then(parse);
        if plan.is_none() {
            self.note(t("Plan illisible : il est redemandé").into());
            msgs.push(json!({"role": "user", "content": "Stop searching. Write the plan now from what you have read, as the JSON object asked at the beginning, and nothing else. The steps must cover the whole request: the code itself first, then its documentation."}));
            fit(&mut msgs, ROOM);
            // Avec une courte réflexion : sans elle, le plan ne gardait qu'une partie du travail.
            plan = self.ask_json(&msgs, "steps")?.filter(|v| v["steps"].is_array());
        }
        let Some(plan) = plan else { return Ok(End::NoChange(t("le modèle n'a pas produit de plan").into())) };
        let mut steps: Vec<Item> = Vec::new();
        for st in plan["steps"].as_array().into_iter().flatten().take(8) {
            let Ok(file) = self.rel(s(st, "file").split(':').next().unwrap_or("")) else { continue };
            if self.text(&file).is_none() || s(st, "what").trim().is_empty() {
                self.note(tr!("Étape écartée : {} n'existe pas", file));
                continue;
            }
            steps.push(Item { text: s(st, "what"), detail: s(st, "where"), place: file, verdict: Some(true), ..Default::default() });
        }
        if steps.is_empty() {
            return Ok(End::NoChange(t("le modèle n'a pas produit de plan").into()));
        }
        self.publish(&mut steps);
        let guessed = s(&plan, "assumptions");
        if !guessed.trim().is_empty() {
            set(self.w, |st| st.missed = tr!("Supposé, à vérifier : {}", guessed.trim()));
        }
        Ok(End::Choose)
    }

    fn addition(&self, form: &Form) -> String {
        let mut task = format!("Add this to the project: {}", form.text(0));
        if !form.text(1).is_empty() {
            task.push_str(&format!("\nExpected result: {}", form.text(1)));
        }
        if !form.text(2).is_empty() {
            task.push_str(&format!("\nThis must not change: {}", form.text(2)));
        }
        task
    }

    /// Applique les étapes cochées du plan.
    fn add(&mut self, chosen: &[Item], form: &Form) -> Result<End, String> {
        set(self.w, |s| s.findings = chosen.to_vec());
        let approved: Vec<Value> = chosen.iter().map(|f| json!({"id": f.id, "files": [f.place], "where": f.detail, "what": f.text})).collect();
        self.scope.extend(chosen.iter().map(|f| f.place.clone()));
        let task = format!("{}\nThe user has approved the steps of the plan and left out the others.", self.addition(form));
        self.apply(&task, &self.cursor_text(), &Value::Array(approved.clone()), &approved, "none")
    }

    /// « Renommer », sans modèle : les endroits sûrs groupés par fichier et déjà cochés, les
    /// autres un par un, à l'utilisateur de voir.
    fn find_names(&mut self, form: &Form) -> Result<End, String> {
        let (old, new) = (form.text(0), form.text(1));
        if !is_name(old) || !is_name(new) || old.starts_with('$') != new.starts_with('$') {
            return Err(t("un nom : des lettres, des chiffres et _, avec le même $ devant s'il y en a un").into());
        }
        let bare = regex::escape(old.trim_start_matches('$'));
        let Ok(word) = regex::Regex::new(&format!(r"\b{bare}\b")) else { return Err(t("nom illisible").into()) };
        // Une variable : dans son fichier seulement.
        let at = form.at.as_ref().map(|a| a.0.clone()).or_else(|| self.w.req.cursor.as_ref().map(|c| c.rel.clone()));
        let files: Vec<String> = if old.starts_with('$') {
            at.iter().cloned().collect()
        } else {
            let (hits, _) = self.grep(&word, &[], 100_000);
            let mut v: Vec<String> = hits.iter().filter_map(|h| h.split(':').next()).map(String::from).collect();
            v.dedup();
            v
        };
        let texts: Vec<(String, String)> = files.into_iter().filter_map(|f| self.text(&f).map(|t| (f, t))).collect();
        let owner = Owner::find(old, &texts, at.as_deref());
        let mut unlikely = 0;
        let (mut sure, mut maybe): (Vec<Item>, Vec<Item>) = (Vec::new(), Vec::new());
        for (rel, text) in &texts {
            let mut start = 0;
            let mut own: Vec<(usize, usize)> = Vec::new();
            for (i, l) in text.split('\n').enumerate() {
                for m in word.find_iter(l) {
                    let in_function = self.w.req.cursor.as_ref().is_some_and(|c| c.rel == *rel && (c.start..=c.end).contains(&(i + 1)));
                    match owner.judge(old, rel, l, m.start(), in_function) {
                        Judged::Other => {}
                        Judged::Unlikely => unlikely += 1,
                        Judged::Sure => own.push((i + 1, start + m.start())),
                        Judged::Maybe(why) => maybe.push(Item { text: l.trim().chars().take(160).collect(), place: format!("{rel}:{}", i + 1), reason: t(why).into(), verdict: Some(false), spots: vec![(i + 1, start + m.start())], ..Default::default() }),
                    }
                }
                start += l.len() + 1;
            }
            if !own.is_empty() {
                let mut at: Vec<String> = own.iter().map(|(l, _)| l.to_string()).collect();
                at.dedup();
                let more = at.len().saturating_sub(12);
                at.truncate(12);
                let detail = format!("{} {}{}", t("lignes"), at.join(", "), if more > 0 { format!(" (+{more})") } else { String::new() });
                sure.push(Item { text: tr!("{} : {} usage(s)", rel, own.len()), detail, place: format!("{rel}:{}", own[0].0), reason: t("sûr").into(), verdict: Some(true), spots: own, ..Default::default() });
            }
        }
        let total = maybe.len();
        // Le fichier de la définition d'abord : c'est là que les doutes comptent.
        maybe.sort_by_key(|m| !m.place.starts_with(&owner.file));
        maybe.truncate(MAYBE);
        sure.append(&mut maybe);
        if sure.is_empty() {
            return Ok(End::NoChange(tr!("« {} » n'apparaît nulle part dans le projet.", old)));
        }
        self.publish(&mut sure);
        let mut warn = Vec::new();
        // Une variable : le nouveau nom déjà pris dans la même fonction ou le même fichier.
        let taken = if new.starts_with('$') {
            let re = regex::Regex::new(&format!(r"{}\b", regex::escape(new))).ok();
            texts.iter().find(|(_, x)| re.as_ref().is_some_and(|r| r.is_match(x))).map(|(f, _)| f.clone())
        } else {
            regex::Regex::new(&definition(&regex::escape(new))).ok().and_then(|re| self.grep(&re, &[], 1).0.into_iter().next()).map(|h| h.splitn(3, ':').take(2).collect::<Vec<_>>().join(":"))
        };
        if let Some(place) = taken {
            warn.push(tr!("« {} » existe déjà : {}", new, place));
        }
        // Une classe chargée par le nom de son fichier.
        let stem = owner.file.rsplit('/').next().and_then(|f| f.split('.').next()).unwrap_or("");
        if stem == old && !owner.call {
            warn.push(tr!("{} porte ce nom : à renommer aussi", owner.file));
        }
        let hidden = total.saturating_sub(MAYBE) + unlikely;
        if hidden > 0 {
            warn.push(tr!("{} mentions peu probables non affichées (textes, adresses, fichiers générés)", hidden));
        }
        set(self.w, |s| s.missed = warn.join(" · "));
        Ok(End::Choose)
    }

    /// Remplace le nom aux endroits cochés, puis vérifie la syntaxe.
    fn rename(&mut self, chosen: &[Item], form: &Form) -> Result<End, String> {
        let (old, new) = (form.text(0).trim_start_matches('$'), form.text(1).trim_start_matches('$'));
        self.phase(Phase::Checks);
        let mut spots: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for f in chosen {
            let rel = f.place.rsplit_once(':').map_or(f.place.as_str(), |p| p.0);
            spots.entry(rel.to_string()).or_default().extend(f.spots.iter().map(|p| p.1));
        }
        let mut problems = Vec::new();
        for (rel, at) in &spots {
            let src = self.text(rel).unwrap_or_default();
            let mut out = src.clone();
            for &i in at.iter().rev() {
                if src.get(i..i + old.len()) != Some(old) {
                    return Err(tr!("{} a changé depuis la recherche : relancez-la", rel));
                }
                out.replace_range(i..i + old.len(), new);
            }
            // Un fichier déjà invalide avant le renommage n'est pas de son fait.
            let before = self.syntax(rel);
            self.originals.insert(rel.clone(), src);
            self.overlay.insert(rel.clone(), out);
            let e = self.syntax(rel);
            if before.is_empty() && !e.is_empty() {
                problems.push(format!("{rel} : {e}"));
            }
        }
        if !problems.is_empty() {
            set(self.w, |s| s.problems = problems);
            return Ok(End::Abandoned);
        }
        Ok(self.propose())
    }

    /// Reporte la modification dans les copies demandées ; celles où c'est impossible sont
    /// signalées à l'utilisateur.
    pub(super) fn copy_to_twins(&mut self) {
        let Some((rel, start, end, copies)) = self.mirror.clone() else { return };
        let (Some(old), Some(new)) = (self.originals.get(&rel).cloned(), self.overlay.get(&rel).cloned()) else { return };
        if old == new {
            // Correction annulée : les copies redeviennent intactes aussi.
            for f in &copies {
                self.overlay.remove(f);
            }
            return;
        }
        let mut left = Vec::new();
        for f in copies {
            let Some(src) = self.originals.get(&f).cloned().or_else(|| self.text(&f)) else { continue };
            match copy_changes(&old, &new, start, end, &src) {
                Some(out) => {
                    self.originals.entry(f.clone()).or_insert(src);
                    self.overlay.insert(f.clone(), out);
                    self.note(tr!("Même modification dans {}", f));
                }
                None => {
                    // Une correction refusée a pu y passer avant : la copie redevient intacte.
                    self.overlay.remove(&f);
                    left.push(f);
                }
            }
        }
        let missed = if left.is_empty() { String::new() } else { tr!("à reporter à la main dans {} (code différent)", left.join(", ")) };
        set(self.w, |s| s.missed = missed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(line: usize) -> Defect {
        Defect { line, what: "x".into(), when: String::new() }
    }

    #[test]
    fn only_lines_of_the_function_count() {
        let v = json!({"defects": [{"line": 12, "what": "a", "when": "b"}, {"line": "ligne 13-14", "what": "c"}, {"line": 99, "what": "d"}, {"line": 12, "what": " "}, {"line": 3, "what": "e"}]});
        let got = defects(&v, 10, 20);
        // La ligne 3 est la troisième de la fonction.
        assert_eq!(got.iter().map(|x| x.line).collect::<Vec<_>>(), [12, 13, 12]);
    }

    #[test]
    fn a_defect_must_be_found_twice() {
        let got = agreed(vec![d(3), d(9)], &[d(4), d(30)]);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].0.line, got[0].1.line), (3, 4));
    }

    #[test]
    fn assigned_names_are_listed() {
        assert_eq!(assigned_names("  docs = [];\n  let a = 1;\n  if (b == 2) {}\n  x.y = 3;\n  f = () => 1;").into_iter().collect::<Vec<_>>(), ["a", "docs", "f"]);
    }

    #[test]
    fn the_change_is_copied_to_the_twin() {
        let old = "top\nfunction f() {\n    a();\n    say('Bonjour');\n    docs = [];\n    b();\n    c();\n    d();\n    e();\n}\nend\n";
        let new = old.replace("    docs = [];", "    let docs = [];\n    z();");
        // Une traduction ailleurs dans la fonction, et un décalage de lignes.
        let copy = format!("more\n{}", old.replace("Bonjour", "Hello"));
        assert_eq!(copy_changes(old, &new, 1, 10, &copy).unwrap(), copy.replace("    docs = [];", "    let docs = [];\n    z();"));
        // La ligne remplacée diffère, la modification sort de la fonction, ou la fonction n'y est pas.
        assert!(copy_changes(old, &old.replace("'Bonjour'", "x"), 1, 10, &copy).is_none());
        assert!(copy_changes(old, &old.replace("top", "x"), 1, 10, &copy).is_none());
        assert!(copy_changes(old, &new, 1, 10, "rien\n").is_none());
    }

    #[test]
    fn a_symptom_is_optional() {
        let mut f = Form::new(Kind::Bug);
        assert_eq!(f.symptom(), "");
        f.texts[0] = ["a".into(), "b".into(), String::new(), String::new()];
        assert!(f.symptom().contains("What should happen: b"));
    }

    #[test]
    fn a_method_is_renamed_only_where_it_is_the_right_one() {
        let texts = |other: &str| {
            vec![
                ("classes/clients.php".to_string(), "<?php\nclass clients {\n    private function mine(int $a) {\n        return $this->mine($a);\n    }\n}\n".to_string()),
                ("classes/b.php".to_string(), other.to_string()),
            ]
        };
        let one = texts("<?php\nclass b {\n    function f() { return clients::mine(1) . $c->mine(2); }\n}\n");
        let o = Owner::find("mine", &one, None);
        assert_eq!((o.file.as_str(), o.class.as_deref(), o.call, o.only), ("classes/clients.php", Some("clients"), true, true));
        let judge = |o: &Owner, rel: &str, l: &str| o.judge("mine", rel, l, l.find("mine").unwrap(), false);
        let b = "classes/b.php";
        assert_eq!(judge(&o, b, "return clients::mine(1);"), Judged::Sure);
        assert_eq!(judge(&o, b, "$c->mine(2)"), Judged::Sure);
        assert_eq!(judge(&o, b, "$s = \"x {$this->mine(2)}\";"), Judged::Sure);
        assert_eq!(judge(&o, b, "$mine = 2;"), Judged::Other);
        assert!(matches!(judge(&o, b, "other::mine(1);"), Judged::Maybe(_)));
        assert!(matches!(judge(&o, b, "$r['mine'] = 1;"), Judged::Maybe(_)));
        assert!(matches!(judge(&o, "a.js", "srvcall('', 'mine@clients')"), Judged::Maybe(_)));
        assert_eq!(judge(&o, "a.js", "let mine = 3;"), Judged::Unlikely);
        assert!(matches!(judge(&o, b, "// voir mine()"), Judged::Maybe(_)));
        assert_eq!(judge(&o, b, "// https://site/mine.php"), Judged::Unlikely);
        assert_eq!(judge(&o, "doc.md", "mine(3)"), Judged::Unlikely);
        assert!(matches!(judge(&o, b, "$c->mine = 1;"), Judged::Maybe(_)));
        // Une autre classe a une méthode du même nom : `$c->mine()` devient incertain.
        let two = texts("<?php\nclass b {\n    function mine() {}\n}\n");
        let o = Owner::find("mine", &two, Some("classes/clients.php"));
        assert!(!o.only);
        assert_eq!(judge(&o, "classes/clients.php", "return $this->mine($a);"), Judged::Sure);
        assert_eq!(judge(&o, b, "clients::mine()"), Judged::Sure);
        assert!(matches!(judge(&o, b, "$c->mine()"), Judged::Maybe(_)));
        assert!(matches!(judge(&o, b, "    function mine() {}"), Judged::Maybe(_)));
    }

    #[test]
    fn a_global_function_is_not_a_variable() {
        let texts = vec![("a/main.js".to_string(), "function docs(id) {\n}\nfunction f() {\n    docs = [];\n    docs(3);\n}\n".to_string()), ("en/main.js".to_string(), "function docs(id) {\n}\n".to_string())];
        let o = Owner::find("docs", &texts, Some("a/main.js"));
        assert!(o.only && o.call && o.class.is_none());
        let judge = |l: &str| o.judge("docs", "a/main.js", l, l.find("docs").unwrap(), false);
        assert_eq!(judge("    docs(3);"), Judged::Sure);
        assert_eq!(judge("window.docs(3);"), Judged::Sure);
        assert_eq!(judge("    docs = [];"), Judged::Unlikely);
        assert_eq!(judge("    const docs = list(3);"), Judged::Other);
        assert!(matches!(judge("    el.onclick = docs;"), Judged::Maybe(_)));
        assert!(matches!(judge("data.docs(3)"), Judged::Maybe(_)));
        assert_eq!(judge("fab.html('x', data.docs);"), Judged::Unlikely);
        assert_eq!(judge("srvcall('load@docs')"), Judged::Unlikely);
        assert!(matches!(o.judge("docs", "page.php", "<a onclick=\"docs(3)\">", 12, false), Judged::Maybe(_)));
    }

    #[test]
    fn names_and_quotes() {
        assert!(is_name("$a_1") && is_name("été") && !is_name("1a") && !is_name("a-b") && !is_name("$"));
        assert!(quoted("a = 'x") && !quoted("a = 'x'") && !quoted(r"a = 'x\'y' + ") && quoted("it(\"l'été"));
        assert!(commented("a(); // b", 8) && !commented("u = 'http://b'", 12));
    }

    #[test]
    fn each_kind_has_its_fields() {
        for k in [Kind::Bug, Kind::Add, Kind::Rename, Kind::Security, Kind::Performance] {
            assert!((2..=4).contains(&fields(k).len()));
            assert!(!Form::new(k).ready(false));
        }
        assert!(Form::new(Kind::Security).ready(true) && !Form::new(Kind::Add).ready(true));
        let mut f = Form::new(Kind::Rename);
        f.texts[Kind::Rename as usize] = ["a".into(), "b".into(), String::new(), String::new()];
        assert!(f.ready(false));
    }
}
