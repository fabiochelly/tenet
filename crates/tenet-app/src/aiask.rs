//! Demandes au modèle local « instruct » : corriger un problème signalé, corriger ou expliquer
//! une sélection, chercher des failles de sécurité.
//!
//! Le modèle est celui du message de commit (un .gguf « instruct » du dossier des modèles, ou
//! le réglage `local_model`). Un seul `llama-server` lui est consacré, lancé à la première
//! demande sur un port libre par un fil qui vit autant que tenet (le serveur meurt avec lui),
//! et arrêté après 10 minutes sans demande. Les demandes passent une par une.
//!
//! L'interface n'est redessinée qu'aux changements d'étape et à la fin (pas à chaque mot) ;
//! `ask_streaming` montre en plus la réponse au fil de l'eau, une image au plus toutes les
//! 100 ms.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tenet_core::{Document, Language};

use crate::i18n::{Lang, lang, t};

/// Arrêt du serveur après ce délai sans demande.
const IDLE: Duration = Duration::from_secs(600);
/// Contexte du serveur, en jetons.
const CTX: usize = 16_384;

#[derive(Default)]
pub struct State {
    pub text: String,
    pub done: bool,
    pub error: Option<String>,
    pub phase: String,
    /// Durées : chargement du modèle (0 s'il tournait déjà), génération.
    pub load_ms: u64,
    pub gen_ms: u64,
}

/// Une demande en cours ou finie.
pub struct Job {
    pub shared: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    pub started: Instant,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    pub fn done(&self) -> bool {
        self.shared.lock().map(|s| s.done).unwrap_or(true)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

struct Request {
    model: PathBuf,
    system: String,
    user: String,
    max_tokens: usize,
    /// La réponse paraît au fil de l'eau dans `State::text`.
    stream: bool,
    shared: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
}

/// Le texte reçu jusqu'ici, montré sans redessiner à chaque mot.
fn stream_piece(shared: &Mutex<State>, ctx: &egui::Context, piece: &str) {
    if let Ok(mut s) = shared.lock() {
        s.text.push_str(piece);
    }
    ctx.request_repaint_after(Duration::from_millis(100));
}

/// Le fil du serveur : il le lance, le garde, l'arrête quand il ne sert plus.
fn worker() -> &'static Mutex<Sender<Request>> {
    static W: OnceLock<Mutex<Sender<Request>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Request>();
        std::thread::Builder::new()
            .name("tenet-ai-ask".into())
            .spawn(move || {
                let mut server: Option<(Child, std::net::SocketAddr, PathBuf)> = None;
                let mut last = Instant::now();
                loop {
                    match rx.recv_timeout(Duration::from_secs(30)) {
                        Ok(req) => {
                            run(&req, &mut server);
                            last = Instant::now();
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if last.elapsed() > IDLE
                                && let Some((mut c, _, _)) = server.take()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                                crate::ai::trace("modèle instruct arrêté (inutilisé)");
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Some((mut c, _, _)) = server.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            })
            .expect("fil de l'IA");
        Mutex::new(tx)
    })
}

fn run(req: &Request, server: &mut Option<(Child, std::net::SocketAddr, PathBuf)>) {
    let set = |f: &dyn Fn(&mut State), repaint: bool| {
        if let Ok(mut s) = req.shared.lock() {
            f(&mut s);
        }
        if repaint {
            req.ctx.request_repaint();
        }
    };
    let finish = |r: Result<(), String>| {
        set(
            &|s| {
                s.done = true;
                if let Err(e) = &r {
                    s.error = Some(e.clone());
                }
            },
            true,
        )
    };
    if req.cancel.load(Ordering::SeqCst) {
        return finish(Err(t("annulé").into()));
    }
    // Serveur mort, ou pour un autre modèle : on le relance.
    if let Some((c, _, m)) = server.as_mut()
        && (!matches!(c.try_wait(), Ok(None)) || *m != req.model)
    {
        let _ = c.kill();
        let _ = c.wait();
        *server = None;
    }
    let started = Instant::now();
    if server.is_none() {
        set(&|s| s.phase = t("chargement du modèle…").into(), true);
        let (child, addr) = match crate::ai::spawn_server(&req.model, CTX) {
            Ok(x) => x,
            Err(e) => return finish(Err(e)),
        };
        *server = Some((child, addr, req.model.clone()));
        let until = Instant::now() + Duration::from_secs(90);
        while !crate::ai::healthy(addr) {
            if req.cancel.load(Ordering::SeqCst) {
                return finish(Err(t("annulé").into()));
            }
            if Instant::now() > until || server.as_mut().is_some_and(|(c, _, _)| !matches!(c.try_wait(), Ok(None))) {
                *server = None;
                return finish(Err(t("le modèle ne démarre pas (llama-server)").into()));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    let load_ms = started.elapsed().as_millis() as u64;
    let Some((_, addr, _)) = server.as_ref() else { return };
    set(
        &|s| {
            s.phase = t("réflexion…").into();
            s.load_ms = load_ms;
        },
        true,
    );
    let body = serde_json::json!({
        "messages": [
            {"role": "system", "content": req.system},
            {"role": "user", "content": req.user},
        ],
        "temperature": 0.1,
        "max_tokens": req.max_tokens,
        "stream": true,
        "cache_prompt": true,
    });
    let gen_start = Instant::now();
    let mut all = String::new();
    let r = crate::ai::post_sse(*addr, "/v1/chat/completions", &body, Duration::from_secs(180), &mut |v| {
        if let Some(c) = v.pointer("/choices/0/delta/content").and_then(|c| c.as_str()) {
            all.push_str(c);
            if req.stream {
                stream_piece(&req.shared, &req.ctx, c);
            }
        }
        !req.cancel.load(Ordering::SeqCst)
    });
    let gen_ms = gen_start.elapsed().as_millis() as u64;
    crate::ai::trace(&format!("demande instruct : chargement {load_ms} ms, réponse {gen_ms} ms, {} caractères", all.len()));
    set(
        &|s| {
            s.text = all.clone();
            s.gen_ms = gen_ms;
        },
        false,
    );
    if req.cancel.load(Ordering::SeqCst) {
        return finish(Err(t("annulé").into()));
    }
    finish(r.ok_or_else(|| t("le modèle n'a pas répondu").to_string()));
}

/// Le modèle « instruct » pour ces demandes : le réglage, sinon le plus gros du dossier des
/// modèles (la qualité compte plus ici que pour un message de commit).
fn largest_instruct(setting: &str) -> Option<PathBuf> {
    if !setting.trim().is_empty() {
        return crate::commitgen::instruct_model(setting);
    }
    let dir = crate::ai::default_model().parent()?.to_path_buf();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "gguf") && p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("instruct")))
        .max_by_key(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
}

/// Envoie une demande ; `Err` si aucun modèle instruct n'est installé.
pub fn ask(ctx: &egui::Context, model_setting: &str, system: String, user: String, max_tokens: usize) -> Result<Job, String> {
    ask_with(ctx, model_setting, system, user, max_tokens, false)
}

/// `ask`, la réponse paraissant au fil de l'eau dans `State::text`.
pub fn ask_streaming(ctx: &egui::Context, model_setting: &str, system: String, user: String, max_tokens: usize) -> Result<Job, String> {
    ask_with(ctx, model_setting, system, user, max_tokens, true)
}

fn ask_with(ctx: &egui::Context, model_setting: &str, system: String, user: String, max_tokens: usize, stream: bool) -> Result<Job, String> {
    if let Some(remote) = crate::textai::active(crate::textai::Use::Doc) {
        return Ok(ask_remote(ctx, remote, system, user, max_tokens, stream));
    }
    let model = largest_instruct(model_setting).ok_or_else(|| {
        let dir = crate::ai::default_model().parent().map(|d| d.display().to_string()).unwrap_or_default();
        crate::i18n::tr!("Aucun modèle « instruct » : placez un .gguf dont le nom contient « instruct » dans {} (ou réglage local_model)", dir)
    })?;
    let shared = Arc::new(Mutex::new(State { phase: t("en attente…").into(), ..Default::default() }));
    let cancel = Arc::new(AtomicBool::new(false));
    let req = Request { model, system, user, max_tokens, stream, shared: shared.clone(), cancel: cancel.clone(), ctx: ctx.clone() };
    worker().lock().map_err(|e| e.to_string())?.send(req).map_err(|e| e.to_string())?;
    Ok(Job { shared, cancel, started: Instant::now() })
}

/// Une courte demande à un llama-server qui tourne déjà (le gros modèle de l'agent, chargé
/// par lui) : rien n'est lancé ni chargé ici.
pub fn ask_server(ctx: &egui::Context, addr: std::net::SocketAddr, system: String, user: String, max_tokens: usize) -> Job {
    let shared = Arc::new(Mutex::new(State { phase: t("réflexion…").into(), ..Default::default() }));
    let cancel = Arc::new(AtomicBool::new(false));
    let (sh, cn, ctx) = (shared.clone(), cancel.clone(), ctx.clone());
    std::thread::Builder::new()
        .name("tenet-ai-server".into())
        .spawn(move || {
            let start = Instant::now();
            let body = serde_json::json!({
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
                "temperature": 0.1,
                "max_tokens": max_tokens,
                "stream": true,
                "chat_template_kwargs": {"enable_thinking": false},
            });
            let mut all = String::new();
            let r = crate::ai::post_sse(addr, "/v1/chat/completions", &body, Duration::from_secs(120), &mut |v| {
                if let Some(c) = v.pointer("/choices/0/delta/content").and_then(|c| c.as_str()) {
                    all.push_str(c);
                }
                !cn.load(Ordering::SeqCst)
            });
            if let Ok(mut s) = sh.lock() {
                s.text = all;
                s.gen_ms = start.elapsed().as_millis() as u64;
                if r.is_none() {
                    s.error = Some(t("le modèle n'a pas répondu").into());
                }
                s.done = true;
            }
            ctx.request_repaint();
        })
        .ok();
    Job { shared, cancel, started: Instant::now() }
}

/// La même demande, envoyée à Gemini ou Claude sur un fil à part.
fn ask_remote(ctx: &egui::Context, remote: crate::textai::Remote, system: String, user: String, max_tokens: usize, stream: bool) -> Job {
    let shared = Arc::new(Mutex::new(State { phase: t(remote.phase()).into(), ..Default::default() }));
    let cancel = Arc::new(AtomicBool::new(false));
    let (sh, cn, ctx) = (shared.clone(), cancel.clone(), ctx.clone());
    std::thread::Builder::new()
        .name("tenet-gemini".into())
        .spawn(move || {
            let start = Instant::now();
            let mut all = String::new();
            let r = remote.run(&system, &user, max_tokens, &cn, &mut |p| {
                all.push_str(p);
                if stream {
                    stream_piece(&sh, &ctx, p);
                }
            });
            if let Ok(mut s) = sh.lock() {
                s.text = all;
                s.gen_ms = start.elapsed().as_millis() as u64;
                s.error = r.err();
                s.done = true;
            }
            ctx.request_repaint();
        })
        .ok();
    Job { shared, cancel, started: Instant::now() }
}

// ---------------------------------------------------------------- consignes

pub fn answer_language() -> &'static str {
    match lang() {
        Lang::Fr => "Réponds en français.",
        Lang::En => "Answer in English.",
        Lang::Es => "Responde en español.",
    }
}

fn fence(lang: Language) -> &'static str {
    match lang {
        Language::Php => "php",
        Language::Python => "python",
        Language::JavaScript => "javascript",
        Language::TypeScript | Language::Tsx => "typescript",
        Language::Css => "css",
        Language::Html => "html",
        Language::Rust => "rust",
        Language::Bash => "bash",
        _ => "",
    }
}

/// Une zone de lignes du document à réécrire : [start, end) et son texte.
#[derive(Clone, Debug)]
pub struct Region {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

const FN_KINDS: &[&str] = &["function_definition", "function_declaration", "method_declaration", "method_definition", "function_expression", "arrow_function", "anonymous_function", "function_item", "generator_function_declaration"];

/// Les lignes de la fonction qui contient `line` (la plus petite), si elle a au plus `max` lignes.
pub fn enclosing_function(doc: &Document, line: usize, max: usize) -> Option<(usize, usize)> {
    let tree = doc.tree()?;
    let byte = doc.rope.line_to_byte(line.min(doc.len_lines().saturating_sub(1)));
    let end_byte = doc.rope.line_to_byte((line + 1).min(doc.len_lines())).saturating_sub(1).max(byte);
    let mut n = tree.root_node().descendant_for_byte_range(byte, end_byte)?;
    loop {
        if FN_KINDS.contains(&n.kind()) {
            let (a, b) = (n.start_position().row, n.end_position().row + 1);
            return (b - a <= max).then_some((a, b));
        }
        n = n.parent()?;
    }
}

pub fn region(doc: &Document, start: usize, end: usize) -> Region {
    let end = end.min(doc.len_lines()).max(start + 1);
    let text: String = (start..end).map(|l| doc.line_text(l).into_owned()).collect::<Vec<_>>().join("\n");
    Region { start, end, text }
}

/// La zone à corriger pour un problème à la ligne `line` : sa fonction si elle est courte,
/// sinon les lignes autour.
pub fn fix_region(doc: &Document, line: usize) -> Region {
    let (a, b) = enclosing_function(doc, line, 60).unwrap_or((line.saturating_sub(12), line + 13));
    region(doc, a, b)
}

fn numbered(r: &Region) -> String {
    r.text.lines().enumerate().map(|(i, l)| format!("{:>4}| {l}\n", r.start + i + 1)).collect()
}

/// Consignes pour corriger un problème dans une zone : (système, utilisateur).
pub fn fix_prompt(path: &str, lang: Language, problem: &str, line: usize, line_text: &str, r: &Region, context: &str) -> (String, String) {
    let system = format!(
        "Tu es un développeur {name} expert. On te donne un extrait de code et un problème à corriger. \
         Corrige ce problème par le plus petit changement possible, sans rien modifier d'autre (ni noms, ni style, ni commentaires). \
         Réponds uniquement par l'extrait complet corrigé, avec la même indentation, dans un seul bloc ```{f}, sans numéros de ligne ni explication.",
        name = lang.name(),
        f = fence(lang)
    );
    let ctx = if context.is_empty() { String::new() } else { format!("Contexte (à ne pas recopier) :\n```{}\n{context}\n```\n\n", fence(lang)) };
    let user = format!(
        "Fichier : {path}\nProblème signalé ligne {} : {problem}\nLigne concernée : {}\n\n{ctx}Extrait à corriger (lignes {} à {}) :\n```{f}\n{}\n```",
        line + 1,
        line_text.trim(),
        r.start + 1,
        r.end,
        r.text,
        f = fence(lang)
    );
    (system, user)
}

/// Consignes pour corriger une sélection sans problème précis.
pub fn fix_selection_prompt(path: &str, lang: Language, r: &Region) -> (String, String) {
    fix_prompt(path, lang, "trouve et corrige les bugs évidents (erreurs de logique, variables non définies, cas null/false oubliés, failles de sécurité). Si tout est correct, renvoie l'extrait inchangé.", r.start, "", r, "")
}

pub fn explain_prompt(path: &str, lang: Language, r: &Region) -> (String, String) {
    let system = format!(
        "Tu es un développeur {} expert qui explique du code à un collègue. {} Sois bref et concret : d'abord ce que fait le code en 2 à 5 phrases, \
         puis, s'il y en a, une liste « Points d'attention » (bugs probables, cas oubliés), en citant les numéros de ligne (« ligne 12 »). Pas de code recopié.",
        lang.name(),
        answer_language()
    );
    (system, format!("Fichier : {path}\n```{}\n{}```", fence(lang), numbered(r)))
}

pub fn security_prompt(path: &str, lang: Language, r: &Region) -> (String, String) {
    let external = if lang == Language::Php { "$_GET, $_POST, $_REQUEST, $_COOKIE, $_FILES" } else { "la requête HTTP (request.args, request.form…), input(), un fichier" };
    let system = format!(
        "Tu es un auditeur de sécurité {name}. Tu cherches seulement les vraies failles exploitables dans le code fourni.\n\
         Catégories : SQL (donnée externe concaténée dans une requête sans échappement), XSS (donnée externe affichée sans échappement HTML), \
         CHEMIN (donnée externe dans un chemin de fichier), COMMANDE (donnée externe dans une commande système), SECRET (mot de passe ou clé écrit en clair), \
         CRYPTO (md5, sha1 ou rand pour la sécurité), CSRF (action qui modifie des données sans vérifier de jeton).\n\
         Une donnée externe vient de {external}. Exemples : une variable venue de la requête placée dans une requête SQL est une faille SQL ; \
         affichée sans échappement HTML, une faille XSS ; dans un chemin de fichier, une faille CHEMIN. Une valeur convertie par (int) est sûre.\n\
         {lang_line} Au plus 5 lignes, chacune exactement au format :\n\
         ligne <N> | <CATÉGORIE> | <haute, moyenne ou basse> | <code en cause> : <problème>\n\
         <N> est le numéro affiché devant la ligne. Ne signale rien d'incertain ni de stylistique. S'il n'y a aucune faille, réponds seulement : AUCUNE",
        name = lang.name(),
        lang_line = answer_language(),
    );
    (system, format!("Fichier : {path}\n```{}\n{}```", fence(lang), numbered(r)))
}

/// La zone à examiner (sécurité, explication) : la sélection, sinon le fichier s'il est court,
/// sinon la fonction du curseur, sinon 150 lignes autour. Rend aussi « tronqué ? ».
pub fn scan_region(doc: &Document) -> (Region, bool) {
    let s = doc.primary();
    let (a, b) = (s.anchor.min(s.head), s.anchor.max(s.head));
    if a != b {
        let (la, lb) = (doc.line_of(a), doc.line_of(b.saturating_sub(1)).max(doc.line_of(a)));
        let lb = (lb + 1).min(la + 300);
        return (region(doc, la, lb), false);
    }
    let n = doc.len_lines();
    if n <= 300 {
        return (region(doc, 0, n), false);
    }
    let line = doc.line_of(s.head);
    if let Some((fa, fb)) = enclosing_function(doc, line, 300) {
        return (region(doc, fa, fb), true);
    }
    let a = line.saturating_sub(150);
    (region(doc, a, (a + 300).min(n)), true)
}

// ---------------------------------------------------------------- réponses

/// Le code d'une réponse : le premier bloc ```, sans numéros de ligne recopiés.
pub fn extract_code(answer: &str, original: &str) -> Option<String> {
    let body = match answer.find("```") {
        Some(i) => {
            let rest = &answer[i + 3..];
            let rest = rest.split_once('\n').map_or("", |(_, r)| r);
            rest.find("```").map_or(rest, |j| &rest[..j])
        }
        None => answer,
    };
    let body = body.trim_end_matches(['\n', '\r', ' ']);
    if body.trim().is_empty() {
        return None;
    }
    let lines: Vec<&str> = body.lines().collect();
    let num = regex::Regex::new(r"^\s*\d+\s?\| ?").unwrap();
    let body: String = if lines.iter().filter(|l| !l.trim().is_empty()).all(|l| num.is_match(l)) { lines.iter().map(|l| num.replace(l, "").into_owned()).collect::<Vec<_>>().join("\n") } else { body.to_string() };
    // Le modèle retire souvent l'indentation de la première ligne : on la remet.
    let indent = |s: &str| s.len() - s.trim_start().len();
    let first_orig = original.lines().next().unwrap_or("");
    let first_new = body.lines().next().unwrap_or("");
    let body = if indent(first_new) == 0 && indent(first_orig) > 0 && first_new.trim() == first_orig.trim() {
        let pad = &first_orig[..indent(first_orig)];
        if body.lines().skip(1).all(|l| l.trim().is_empty() || l.starts_with(pad)) {
            format!("{pad}{body}")
        } else {
            body.lines().map(|l| if l.trim().is_empty() { l.to_string() } else { format!("{pad}{l}") }).collect::<Vec<_>>().join("\n")
        }
    } else {
        body
    };
    Some(body)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    /// Ligne, depuis 0.
    pub line: usize,
    /// 2 : haute, 1 : moyenne, 0 : basse.
    pub level: u8,
    pub problem: String,
    pub fix: String,
    /// Trouvée par les inspections de tenet (sûre), et non par le modèle.
    pub tenet: bool,
}

/// Mots qu'une ligne doit contenir pour qu'une faille de cette catégorie y soit crédible.
fn category_words(cat: &str) -> &'static [&'static str] {
    match cat {
        "SQL" => &["select", "insert", "update", "delete", "replace", "query", "db::", "where", "execute", "cursor"],
        "XSS" => &["echo", "print", "<?=", "html", "<", "render", "write"],
        "CHEMIN" => &["file", "fopen", "include", "require", "unlink", "readfile", "open(", "path", "dir", "copy", "rename"],
        "COMMANDE" => &["exec", "system", "shell", "passthru", "popen", "proc_open", "`", "subprocess", "os."],
        "SECRET" => &["pass", "secret", "key", "token", "pwd"],
        "CRYPTO" => &["md5", "sha1", "rand", "crypt", "random"],
        "CSRF" => &["$_post", "post", "csrf", "token"],
        _ => &[],
    }
}

/// Les failles d'une réponse au format « ligne N | CATÉGORIE | gravité | code : problème ».
/// Un petit modèle invente volontiers : une faille n'est gardée que si sa ligne est dans la zone
/// examinée, contient le code cité (une variable ou un appel de l'explication) et un mot de sa
/// catégorie.
pub fn parse_findings(answer: &str, r: &Region) -> Vec<Finding> {
    let lines: Vec<&str> = r.text.lines().collect();
    let token = regex::Regex::new(r"\$\w+|\b\w+\(|\b\w+::\w+").unwrap();
    let squash = |s: &str| s.split_whitespace().collect::<String>();
    let mut out = Vec::new();
    for l in answer.lines() {
        let l = l.trim().trim_start_matches(['-', '*', ' ']).trim();
        let parts: Vec<&str> = l.split('|').map(str::trim).filter(|p| !p.is_empty()).collect();
        if parts.len() < 2 {
            continue;
        }
        let digits: String = parts[0].chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        let Ok(n) = digits.parse::<usize>() else { continue };
        // La catégorie : le premier mot du deuxième champ ; le modèle y recopie parfois sa
        // définition entre parenthèses, suivie du code en cause.
        let cat: String = parts[1].chars().take_while(|c| c.is_alphabetic()).collect::<String>().to_uppercase().replace('É', "E");
        let is_grav = |s: &str| {
            let g = s.to_lowercase();
            ["haut", "moy", "bas", "high", "med", "low", "alta", "media", "baja", "crit"].iter().any(|w| g.starts_with(w))
        };
        let (grav, text) = match parts.len() {
            2 => ("", parts[1].split_once(':').map_or("", |(_, t)| t).trim().to_string()),
            3 if !is_grav(parts[2]) => ("", parts[2].to_string()),
            3 => (parts[2], String::new()),
            _ => (parts[2], parts[3..].join(" | ")),
        };
        if cat.contains("AUCUN") || text.to_uppercase().starts_with("AUCUN") || l.to_uppercase().contains("AUCUNE") && cat.is_empty() {
            continue;
        }
        // Le code cité : entre accents graves, sinon ce qui précède « : ».
        let quoted: Vec<String> = {
            let ticks: Vec<&str> = text.split('`').skip(1).step_by(2).filter(|q| q.trim().len() >= 3).collect();
            if ticks.is_empty() {
                text.split(" : ").next().map(|q| q.trim().to_string()).filter(|q| q.len() >= 3 && q.contains(['$', '(', '\'', '"'])).into_iter().collect()
            } else {
                ticks.into_iter().map(String::from).collect()
            }
        };
        // Le numéro de ligne d'un petit modèle est souvent faux de quelques lignes : la ligne
        // retenue est celle qui contient le code cité, la plus proche du numéro donné.
        let holds = |i: usize| {
            let line = squash(lines[i]);
            quoted.iter().any(|q| {
                let q = squash(q.trim_end_matches(';'));
                !q.is_empty() && (line.contains(&q) || q.contains(&line) && line.len() >= 8)
            })
        };
        let near = |i: usize| i.abs_diff(n.saturating_sub(1 + r.start));
        let found = if quoted.is_empty() {
            // Sans code cité : une variable ou un appel de l'explication, sur la ligne donnée.
            (n > r.start && n <= r.end).then(|| n - 1 - r.start).filter(|&i| token.find_iter(&text).any(|m| lines[i].contains(m.as_str())))
        } else {
            (0..lines.len()).filter(|&i| holds(i)).min_by_key(|&i| near(i))
        };
        let Some(i) = found else { continue };
        let line = lines[i];
        let lower = line.to_lowercase();
        let words = category_words(&cat);
        if line.trim().is_empty() || !(words.is_empty() || words.iter().any(|w| lower.contains(w))) || !plausible(&cat, line, &r.text) {
            continue;
        }
        let g = grav.to_lowercase();
        let level = if g.contains("haut") || g.contains("high") || g.contains("alta") || g.contains("crit") {
            2
        } else if g.contains("moy") || g.contains("med") {
            1
        } else {
            0
        };
        let text = if text.is_empty() { line.trim().to_string() } else { text };
        let problem = if cat.is_empty() { text } else { format!("{cat} : {text}") };
        out.push(Finding { line: r.start + i, level, problem, fix: String::new(), tenet: false });
    }
    out.sort_by_key(|f| (f.line, std::cmp::Reverse(f.level)));
    out.dedup_by(|a, b| a.line == b.line);
    out.truncate(8);
    out
}

/// Garde-fous contre les inventions courantes d'un petit modèle : une injection sans aucune
/// variable, ou dont toutes les variables sont converties en nombre ; un « secret » qui n'est pas
/// une chaîne littérale affectée.
fn plausible(cat: &str, line: &str, region: &str) -> bool {
    static VAR: OnceLock<regex::Regex> = OnceLock::new();
    let var = VAR.get_or_init(|| regex::Regex::new(r"\$\w+").unwrap());
    match cat {
        "SQL" | "XSS" | "CHEMIN" | "COMMANDE" => {
            // Les variables lues : après le « = » d'une affectation.
            let read = match line.trim_start().starts_with('$').then(|| line.split_once('=')).flatten() {
                Some((_, rhs)) => rhs,
                None => line,
            };
            let vars: Vec<&str> = var.find_iter(read).map(|m| m.as_str()).filter(|v| *v != "$this").collect();
            !vars.is_empty()
                && !vars.iter().all(|v| {
                    let cast = format!(r"\{v}\s*=\s*(?:\(\s*(?:int|float|bool)\s*\)|intval\s*\(|count\s*\()");
                    regex::Regex::new(&cast).is_ok_and(|re| re.is_match(region))
                })
        }
        "SECRET" => {
            let lower = line.to_lowercase();
            !line.contains("$_") && !["select ", "insert ", "update ", "delete "].iter().any(|k| lower.contains(k)) && regex::Regex::new(r#"(?:=>|=|:)\s*['"][^'"$]{6,}['"]"#).is_ok_and(|re| re.is_match(line))
        }
        _ => true,
    }
}

/// Ce que tenet voit seul, sans le modèle : secrets écrits en clair, hachages faibles pour un mot
/// de passe, désérialisation ou `extract()` de la requête.
pub fn static_security(r: &Region) -> Vec<Finding> {
    static RES: OnceLock<Vec<(regex::Regex, u8, &'static str)>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            (r#"(?i)(?:password|passwd|pwd|secret|api_?key|apikey|token|private_?key)\w*['"]?\s*(?:=>|=|:)\s*['"][^'"\s$]{8,}['"]"#, 1, "Secret écrit en clair dans le code : mettez-le dans la configuration ou l'environnement"),
            (r"(?i)\b(?:md5|sha1)\s*\([^)]*pass", 2, "Mot de passe haché avec md5/sha1 : utilisez password_hash() / password_verify()"),
            (r"(?i)\bunserialize\s*\(\s*\$_(?:GET|POST|REQUEST|COOKIE)", 2, "unserialize() de la requête HTTP : exécution de code possible ; utilisez json_decode()"),
            (r"(?i)\bextract\s*\(\s*\$_(?:GET|POST|REQUEST|COOKIE)", 2, "extract() de la requête HTTP : n'importe quelle variable peut être écrasée"),
            (r"(?i)\b(?:rand|mt_rand|uniqid)\s*\([^)]*\).*(?:token|secret|pass|key)|(?:token|secret|pass|key)\w*\s*=\s*(?:md5\()?\s*(?:rand|mt_rand|uniqid)\s*\(", 1, "Valeur secrète tirée avec rand()/uniqid() : prévisible ; utilisez random_bytes()"),
        ]
        .into_iter()
        .filter_map(|(p, l, m)| regex::Regex::new(p).ok().map(|re| (re, l, m)))
        .collect()
    });
    let mut out = Vec::new();
    for (i, line) in r.text.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("//") || t.starts_with('#') || t.starts_with('*') {
            continue;
        }
        for (re, level, msg) in res {
            if re.is_match(line) {
                out.push(Finding { line: r.start + i, level: *level, problem: t_static(msg), fix: String::new(), tenet: true });
                break;
            }
        }
    }
    out
}

fn t_static(msg: &'static str) -> String {
    t(msg).to_string()
}

/// Le chemin affiché au modèle : relatif au projet.
pub fn shown_path(path: Option<&Path>, root: &Path) -> String {
    path.map(|p| p.strip_prefix(root).unwrap_or(p).display().to_string()).unwrap_or_else(|| "sans titre".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_code_from_answers() {
        let orig = "    $a = 1;\n    return $a;";
        assert_eq!(extract_code("Voici :\n```php\n    $a = 2;\n    return $a;\n```\nFin.", orig).unwrap(), "    $a = 2;\n    return $a;");
        assert_eq!(extract_code("```\n  12| $a = 1;\n  13| return $b;\n```", "").unwrap(), "$a = 1;\nreturn $b;");
        // Indentation de la première ligne perdue.
        assert_eq!(extract_code("```php\n$a = 1;\n    return 2;\n```", orig).unwrap(), "    $a = 1;\n    return 2;");
        assert!(extract_code("```php\n```", orig).is_none());
    }

    #[test]
    fn parses_security_findings() {
        let text = (10..=30).map(|i| match i {
            12 => "$row = db::row(\"SELECT * FROM t WHERE id=$id\");".to_string(),
            15 => "$h = md5($pass);".to_string(),
            18 => "echo \"<p>Bonjour $name</p>\";".to_string(),
            _ => format!("$x{i} = {i};"),
        }).collect::<Vec<_>>().join("\n");
        let r = Region { start: 9, end: 30, text };
        let answer = "ligne 12 | SQL | haute | db::row(\"SELECT * FROM t WHERE id=$id\") : $id non échappé\n\
                      - ligne 15 | CRYPTO | basse | md5($pass) : hachage faible\n\
                      ligne 99 | SQL | haute | inventé : x\n\
                      ligne 20 | XSS | haute | echo $nom : inventé\n\
                      ligne 16 | XSS (donnée externe affichée sans échappement HTML) : `echo \"<p>Bonjour $name</p>\";`\n\
                      ligne 14 | AUCUNE | AUCUNE | rien\nAUCUNE";
        let f = parse_findings(answer, &r);
        assert_eq!(f.iter().map(|f| (f.line, f.level)).collect::<Vec<_>>(), vec![(11, 2), (14, 0), (17, 0)], "{f:?}");
        let code = "$id = (int)$_GET['id'];\n$n = db::val(\"SELECT COUNT(*) FROM t WHERE id=$id\");\n$row = db::row(\"SELECT id, pass FROM u WHERE login='$user'\");";
        let r2 = Region { start: 0, end: 3, text: code.into() };
        let f = parse_findings("ligne 2 | SQL | haute | db::val(\"SELECT COUNT(*) FROM t WHERE id=$id\")\nligne 31 | SECRET | basse | $row = db::row(\"SELECT id, pass FROM u WHERE login='$user'\");", &r2);
        assert!(f.is_empty(), "{f:?}");
        let st = static_security(&Region { start: 0, end: 4, text: "$a = 1;\n$api_key = 'sk_live_abcdefgh123';\n$h = md5($password);\nconst SMTP_PASSWORD = 'Xk92!mailpass';".into() });
        assert_eq!(st.iter().map(|f| f.line).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn regions_follow_functions() {
        let src = "<?php\n\nfunction a($x) {\n    $y = $x + 1;\n    return $y;\n}\n\necho a(1);\n";
        let doc = Document::new(src, Language::Php);
        let r = fix_region(&doc, 3);
        assert_eq!((r.start, r.end), (2, 6));
        assert!(r.text.starts_with("function a($x) {") && r.text.ends_with('}'));
    }
}
