//! Les requêtes SQL écrites dans le code, vérifiées avec le moteur du module base de données : erreurs visibles
//! sans serveur (parenthèses, chaînes, INSERT bancal, UPDATE sans WHERE), puis tables et
//! colonnes inconnues d'après le catalogue de la base choisie pour le projet.
//!
//! Le catalogue vient des connexions du module base de données (`~/.config/tenet/db/connections.json`, mots de passe
//! scellés par le trousseau) : chargé une fois en arrière-plan (tunnel SSH compris), gardé en
//! cache sur disque pour être là dès l'ouverture suivante, sans attendre le réseau.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tenet_sql::catalog::{Catalog, Column, Table};
use tenet_sql::sql::complete::table_refs;
use tenet_sql::sql::lexer::{Kind, Token, significant, unquote};
use tenet_sql::sql::{lint, split};
#[cfg(test)]
use tenet_core::document::Document;
use tenet_core::Language;
use tenet_core::document::Snapshot;

use crate::editor::{Diagnostic, Severity, SqlState};
use crate::i18n::tr;

pub const SOURCE: &str = "SQL";

/// Le caractère que donne une séquence d'échappement (`\n`, `\'`, `\x41`, `\u{e9}`, `\101`) ;
/// rien pour une fin de ligne échappée.
fn unescape(seq: &str) -> String {
    let body = &seq[1.min(seq.len())..];
    let code = |digits: &str, radix: u32| u32::from_str_radix(digits, radix).ok().and_then(char::from_u32).map(String::from);
    let mut chars = body.chars();
    match chars.next() {
        None => String::new(),
        Some('n') => "\n".into(),
        Some('t') => "\t".into(),
        Some('r') => "\r".into(),
        Some('\n' | '\r') => String::new(),
        Some('x') => code(&body[1..], 16).unwrap_or_else(|| "?".into()),
        Some('u' | 'U') => code(body[1..].trim_matches(['{', '}']), 16).unwrap_or_else(|| "?".into()),
        Some('0'..='7') if body.len() > 1 => code(body, 8).unwrap_or_else(|| "?".into()),
        Some('N') => "?".into(),
        Some(c) if c.is_ascii_alphanumeric() => " ".into(),
        Some(c) => c.to_string(),
    }
}

/// Le texte de la requête tel que le programme le passe : interpolations masquées (`$x`
/// devient `?`), échappements du langage hôte lus (`\'` devient `'`). Avec, pour chaque
/// octet du texte (et sa fin), sa position dans le document à partir du début du contenu.
fn masked(src: &str, content: &Range<usize>, holes: &[Range<usize>], escapes: &[Range<usize>]) -> (String, Vec<usize>) {
    let mut zones: Vec<(Range<usize>, bool)> = holes.iter().map(|h| (h.clone(), true)).chain(escapes.iter().map(|e| (e.clone(), false))).collect();
    zones.sort_by_key(|z| z.0.start);
    let mut out = String::with_capacity(content.len());
    let mut map = Vec::with_capacity(content.len() + 1);
    let mut at = content.start;
    let push = |out: &mut String, map: &mut Vec<usize>, s: &str, from: usize| {
        out.push_str(s);
        map.extend(std::iter::repeat_n(from - content.start, s.len()));
    };
    for (z, hole) in zones {
        let (a, b) = (z.start.max(at), z.end.min(content.end));
        if a >= b || !src.is_char_boundary(a) || !src.is_char_boundary(b) {
            continue;
        }
        for (i, c) in src[at..a].char_indices() {
            push(&mut out, &mut map, c.encode_utf8(&mut [0; 4]), at + i);
        }
        if hole {
            // Le trou garde sa largeur : `?` puis des espaces.
            push(&mut out, &mut map, "?", a);
            for i in a + 1..b {
                push(&mut out, &mut map, " ", i);
            }
        } else {
            push(&mut out, &mut map, &unescape(&src[a..b]), a);
        }
        at = b;
    }
    for (i, c) in src[at..content.end].char_indices() {
        push(&mut out, &mut map, c.encode_utf8(&mut [0; 4]), at + i);
    }
    map.push(content.end - content.start);
    (out, map)
}

/// Les problèmes trouvés dans une requête : (zone en octets dans `text`, message, erreur).
/// Une requête partielle (interpolée, concaténée) n'est pas jugée sur sa forme : ce qui
/// manque est dans les variables. Seuls les noms écrits en clair y sont vérifiés.
fn check_text(text: &str, catalog: Option<(&Catalog, &str)>, partial: bool) -> Vec<(Range<usize>, String, bool)> {
    let statements = split::statements(text);
    let mut out: Vec<(Range<usize>, String, bool)> = if partial { Vec::new() } else { lint::check(text, &statements)
            .into_iter()
            .map(|d| {
                // Un code par sorte de problème : il sert à l'ignorer (noinspection).
                let code = if d.message.contains("sans WHERE") {
                    "sql-no-where"
                } else if d.message.contains("valeur(s) pour") {
                    "sql-values-count"
                } else {
                    "sql-syntax"
                };
                (d.range, format!("{} [{code}]", d.message), d.error)
            })
            .collect() };
    if let Some((cat, db)) = catalog {
        for r in &statements {
            out.extend(check_names(&text[r.clone()], cat, db, partial).into_iter().map(|(x, m)| (x.start + r.start..x.end + r.start, m, false)));
        }
    }
    out
}

fn eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn has_column(t: &Table, name: &str) -> bool {
    name == "*" || t.columns.iter().any(|c: &Column| eq(&c.name, name))
}

/// Tables et colonnes inconnues d'une instruction.
fn check_names(src: &str, cat: &Catalog, db: &str, partial: bool) -> Vec<(Range<usize>, String)> {
    let toks: Vec<Token> = significant(src);
    let refs = table_refs(&toks, src);
    let mut out = Vec::new();
    let name = |t: &Token| unquote(t.text(src)).into_owned();
    let is_name = |t: &Token| matches!(t.kind, Kind::Ident | Kind::QuotedIdent);
    let dot = |i: usize| toks.get(i).is_some_and(|t| t.text(src) == ".");
    // Tables
    let mut known: Vec<(&tenet_sql::sql::complete::TableRef, &Table)> = Vec::new();
    for r in &refs {
        if r.table.starts_with('?') || r.db.as_deref().is_some_and(|d| !cat.loaded(d)) {
            continue;
        }
        match cat.table(r.db.as_deref(), &r.table) {
            Some(t) => known.push((r, t)),
            None => {
                if let Some(t) = toks.iter().find(|t| is_name(t) && eq(&name(t), &r.table)) {
                    out.push((t.start..t.end, format!("{} [sql-unknown-table]", tr!("Table inconnue « {} » dans {}", r.table, r.db.as_deref().unwrap_or(db)))));
                }
            }
        }
    }
    let lookup = |qual: &str| known.iter().find(|(r, _)| r.alias.as_deref().is_some_and(|a| eq(a, qual)) || (r.alias.is_none() && eq(&r.table, qual))).map(|(_, t)| *t);
    // Colonnes qualifiées : alias.colonne
    for i in 0..toks.len() {
        if !is_name(&toks[i]) || !dot(i + 1) || (i > 0 && dot(i - 1)) || dot(i + 3) {
            continue;
        }
        let Some(col) = toks.get(i + 2).filter(|t| matches!(t.kind, Kind::Ident | Kind::QuotedIdent | Kind::Keyword | Kind::Type)) else { continue };
        if toks.get(i + 3).is_some_and(|t| t.text(src) == "(") {
            continue;
        }
        if let Some(t) = lookup(&name(&toks[i]))
            && !has_column(t, &name(col))
        {
            out.push((col.start..col.end, format!("{} [sql-unknown-column]", tr!("Colonne inconnue « {} » dans « {} »", name(col), t.name))));
        }
    }
    // Colonnes sans préfixe, quand l'instruction ne nomme qu'une table (pas d'ambiguïté) et
    // qu'elle est complète (un morceau concaténé pourrait ajouter une jointure).
    if !partial
        && refs.len() == 1
        && let Some(&(r, t)) = known.first()
    {
        let aliases: Vec<String> = toks.windows(2).filter(|w| w[0].text(src).eq_ignore_ascii_case("AS")).map(|w| name(&w[1])).collect();
        for i in 0..toks.len() {
            let tk = &toks[i];
            if tk.kind != Kind::Ident || dot(i + 1) || (i > 0 && dot(i - 1)) || toks.get(i + 1).is_some_and(|t| t.text(src) == "(") {
                continue;
            }
            let n = name(tk);
            if n.starts_with('?') || n.starts_with('$') || eq(&n, &r.table) || r.alias.as_deref().is_some_and(|a| eq(a, &n)) || r.db.as_deref().is_some_and(|d| eq(d, &n)) || aliases.iter().any(|a| eq(a, &n)) {
                continue;
            }
            if !has_column(t, &n) {
                out.push((tk.start..tk.end, format!("{} [sql-unknown-column]", tr!("Colonne inconnue « {} » dans « {} »", n, t.name))));
            }
        }
    }
    out
}

/// Les diagnostics SQL d'un document.
#[cfg(test)]
pub fn diagnostics(doc: &Document, catalog: Option<(&Catalog, &str)>) -> Vec<Diagnostic> {
    let snap = doc.snapshot();
    let catalog = catalog.filter(|_| snap.language != Language::Sql);
    check_found(&snap, queries(&snap), catalog)
}

/// Ce qui est à vérifier dans un document : ses chaînes SQL, ou tout le texte d'un fichier
/// .sql. Celui-ci est jugé comme une chaîne, par instruction : la grammaire Tree-sitter du SQL
/// ne connaît pas assez MySQL (options d'ALTER TABLE, GRANT, PREPARE, DELETE sur plusieurs
/// tables…) pour que ses erreurs soient montrées. Sans catalogue : un script crée ou modifie
/// les tables qu'il emploie.
fn queries(doc: &Snapshot) -> Vec<tenet_core::syntax::SqlString> {
    if doc.language == Language::Sql {
        return vec![tenet_core::syntax::SqlString { content: 0..doc.rope.len_bytes(), holes: Vec::new(), escapes: Vec::new(), partial: false }];
    }
    doc.sql_strings()
}

/// Les diagnostics des chaînes SQL trouvées dans une version figée d'un document (calculés
/// hors du fil de l'interface : voir `SqlDb::check_in_background`).
fn check_found(doc: &Snapshot, found: Vec<tenet_core::syntax::SqlString>, catalog: Option<(&Catalog, &str)>) -> Vec<Diagnostic> {
    if found.is_empty() {
        return Vec::new();
    }
    let src = doc.rope.to_string();
    let pos = |b: usize| {
        let c = doc.rope.byte_to_char(b.min(src.len()));
        let line = doc.rope.char_to_line(c);
        (line, c - doc.rope.line_to_char(line))
    };
    let mut out = Vec::new();
    for q in found {
        let content = q.content;
        let (text, map) = masked(&src, &content, &q.holes, &q.escapes);
        let at = |i: usize| content.start + map[i.min(map.len() - 1)];
        for (r, message, error) in check_text(&text, catalog, q.partial) {
            let (line, col) = pos(at(r.start));
            let (end_line, end_col) = pos(at(r.end.max(r.start + 1)).max(at(r.start) + 1));
            out.push(Diagnostic { line, col, end_line, end_col, severity: if error { Severity::Error } else { Severity::Warning }, message, source: SOURCE, related: Vec::new() });
        }
    }
    out
}

// ------------------------------------------------------------------ bases

/// Une base au choix : (identifiant de connexion, nom de la connexion, base).
pub fn choices() -> Vec<(String, String, String)> {
    let Ok(cfg) = tenet_db::config::Config::load(&tenet_db::config::default_path()) else { return Vec::new() };
    let mut out = Vec::new();
    for c in cfg.connections.iter().filter(|c| !c.is_sqlite()) {
        let mut dbs: Vec<String> = c.schemas.clone();
        if let Some(d) = &c.database
            && !dbs.contains(d)
        {
            dbs.insert(0, d.clone());
        }
        for d in dbs {
            out.push((c.id.clone(), c.name.clone(), d));
        }
    }
    out
}

type Shared = Arc<Mutex<(SqlState, Option<Catalog>, Option<String>)>>;

/// La base qui valide les requêtes du projet.
pub struct SqlDb {
    pub conn_id: String,
    pub database: String,
    shared: Shared,
    /// Incrémenté à chaque nouveau catalogue : les diagnostics sont à refaire.
    pub generation: Arc<std::sync::atomic::AtomicU64>,
}

fn cache_path(conn_id: &str, db: &str) -> Option<PathBuf> {
    let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect::<String>();
    Some(crate::platform::state_dir()?.join("tenet/sql").join(format!("{}-{}.json", safe(conn_id), safe(db))))
}

type CachedTable = (String, bool, Vec<(String, String, String, bool)>);

fn save_cache(conn_id: &str, db: &str, tables: &[Table]) {
    let Some(p) = cache_path(conn_id, db) else { return };
    let data: Vec<CachedTable> = tables.iter().map(|t| (t.name.clone(), t.is_view, t.columns.iter().map(|c| (c.name.clone(), c.column_type.clone(), c.key.clone(), c.nullable)).collect())).collect();
    if let Ok(json) = serde_json::to_vec(&data) {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(p, json);
    }
}

fn load_cache(conn_id: &str, db: &str) -> Option<Vec<Table>> {
    let data: Vec<CachedTable> = serde_json::from_slice(&std::fs::read(cache_path(conn_id, db)?).ok()?).ok()?;
    Some(
        data.into_iter()
            .map(|(name, is_view, cols)| Table {
                name,
                is_view,
                rows_estimate: None,
                columns: cols.into_iter().map(|(name, column_type, key, nullable)| Column { name, column_type, key, nullable, ..Default::default() }).collect(),
            })
            .collect(),
    )
}

fn catalog_of(db: &str, tables: Vec<Table>) -> Catalog {
    let mut c = Catalog::default();
    c.set_databases(vec![db.to_string()]);
    c.set_tables(db, tables);
    c.current = Some(db.to_string());
    c
}

async fn fetch(conn_id: &str, db: &str) -> Result<Vec<Table>, String> {
    use tenet_db::config::SshAuth;
    let cfg = tenet_db::config::Config::load(&tenet_db::config::default_path())?;
    let conn = cfg.connection(conn_id).ok_or_else(|| crate::i18n::t("connexion introuvable").to_string())?.clone();
    let sealed = conn.password.as_ref().is_some_and(|s| !s.is_empty()) || matches!(conn.ssh.as_ref().map(|s| &s.auth), Some(SshAuth::Password { password: Some(_) } | SshAuth::Key { passphrase: Some(_), .. }));
    let vault = if sealed { Some(tenet_db::vault::Vault::open().await?) } else { None };
    let unseal = |s: &Option<tenet_db::config::Sealed>| s.as_ref().filter(|s| !s.is_empty()).and_then(|s| Some(vault.as_ref()?.unseal(s))).transpose();
    let password = unseal(&conn.password)?;
    let secrets = match conn.ssh.as_ref().map(|s| &s.auth) {
        Some(SshAuth::Password { password }) => tenet_db::ssh::SshSecrets { password: unseal(password)?, passphrase: None },
        Some(SshAuth::Key { passphrase, .. }) => tenet_db::ssh::SshSecrets { password: None, passphrase: unseal(passphrase)? },
        _ => tenet_db::ssh::SshSecrets::default(),
    };
    let server = tenet_db::db::Server::connect(&conn, password, secrets).await?;
    server.tables(db).await
}

impl SqlDb {
    /// Le cache s'il existe (aussitôt), puis le catalogue frais, en arrière-plan.
    pub fn open(ctx: &egui::Context, conn_id: &str, database: &str) -> Self {
        let cached = load_cache(conn_id, database).map(|t| catalog_of(database, t));
        let state = if cached.is_some() { SqlState::Ready } else { SqlState::Loading };
        let shared: Shared = Arc::new(Mutex::new((state, cached, None)));
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let me = Self { conn_id: conn_id.to_string(), database: database.to_string(), shared, generation };
        me.refresh(ctx);
        me
    }

    pub fn refresh(&self, ctx: &egui::Context) {
        let (shared, generation, ctx) = (self.shared.clone(), self.generation.clone(), ctx.clone());
        let (conn_id, db) = (self.conn_id.clone(), self.database.clone());
        std::thread::Builder::new()
            .name("tenet-sql".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| e.to_string()).and_then(|rt| rt.block_on(fetch(&conn_id, &db)));
                if let Ok(mut s) = shared.lock() {
                    match result {
                        Ok(tables) => {
                            save_cache(&conn_id, &db, &tables);
                            *s = (SqlState::Ready, Some(catalog_of(&db, tables)), None);
                        }
                        // Le cache reste valable : l'état ne passe en échec que sans lui.
                        Err(e) => {
                            s.2 = Some(e);
                            if s.1.is_none() {
                                s.0 = SqlState::Failed;
                            }
                        }
                    }
                }
                generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ctx.request_repaint();
            })
            .ok();
    }

    pub fn state(&self) -> SqlState {
        self.shared.lock().map_or(SqlState::Failed, |s| s.0)
    }

    pub fn error(&self) -> Option<String> {
        self.shared.lock().ok()?.2.clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Les diagnostics d'une version figée, calculés sur un autre fil (avec le catalogue de
    /// la base s'il y en a une) ; `ctx` est redessiné quand ils sont prêts.
    pub fn check_in_background(db: Option<&SqlDb>, ctx: &egui::Context, doc: Snapshot) -> Arc<Mutex<Option<Vec<Diagnostic>>>> {
        let slot: Arc<Mutex<Option<Vec<Diagnostic>>>> = Default::default();
        let (out, ctx) = (slot.clone(), ctx.clone());
        let db = db.filter(|_| doc.language != Language::Sql).map(|d| (d.shared.clone(), d.database.clone()));
        std::thread::spawn(move || {
            // Le parcours de l'arbre d'abord, sans tenir le verrou du catalogue.
            let found = queries(&doc);
            let diags = match &db {
                Some((shared, database)) => {
                    let s = shared.lock();
                    match s.as_ref().ok().and_then(|s| s.1.as_ref()) {
                        Some(c) => check_found(&doc, found, Some((c, database))),
                        None => check_found(&doc, found, None),
                    }
                }
                None => check_found(&doc, found, None),
            };
            *out.lock().unwrap() = Some(diags);
            ctx.request_repaint();
        });
        slot
    }

    pub fn tables(&self) -> usize {
        self.shared.lock().ok().and_then(|s| s.1.as_ref().map(|c| c.tables_of(Some(&self.database)).len())).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Language;

    fn cat() -> Catalog {
        let col = |n: &str| Column { name: n.into(), ..Default::default() };
        catalog_of(
            "crm",
            vec![
                Table { name: "clients".into(), is_view: false, rows_estimate: None, columns: vec![col("id"), col("nom"), col("agence_id")] },
                Table { name: "factures".into(), is_view: false, rows_estimate: None, columns: vec![col("id"), col("client_id"), col("montant_ht")] },
            ],
        )
    }

    #[test]
    fn finds_unknown_names_and_lint_errors() {
        let src = "<?php\n$a = \"SELECT c.nom, c.prenom FROM clients c JOIN factures f ON f.client_id = c.id WHERE c.agence_id = $id\";\n$b = 'SELECT nom, ville FROM clients WHERE id = ?';\n$c = \"DELETE FROM commandes\";\n$d = \"SELECT COUNT(id) AS n FROM clients ORDER BY n\";\n$e = \"SELECT (nom FROM clients\";\n";
        let doc = Document::new(src, Language::Php);
        let c = cat();
        let d = diagnostics(&doc, Some((&c, "crm")));
        let msgs: Vec<String> = d.iter().map(|d| format!("{}:{} {}", d.line, d.col, d.message)).collect();
        let has = |line: usize, part: &str| d.iter().any(|x| x.line == line && x.message.contains(part));
        assert!(has(1, "prenom"), "{msgs:#?}");
        assert!(!has(1, "« nom »") && !has(1, "agence_id"), "{msgs:#?}");
        assert!(has(2, "ville") && !has(2, "« nom »"), "{msgs:#?}");
        assert!(has(3, "commandes"), "{msgs:#?}");
        assert!(!d.iter().any(|x| x.line == 4), "alias et fonctions ne sont pas des colonnes : {msgs:#?}");
        assert!(d.iter().any(|x| x.line == 5 && x.severity == Severity::Error), "{msgs:#?}");
        // Interpolée ou concaténée : ni erreur de forme, ni colonne sans préfixe ; les noms
        // qualifiés et les tables restent vérifiés.
        let src2 = "<?php\n$a = \"SELECT nom FROM clients WHERE \" . $where;\n$b = \"UPDATE clients SET nom = 1 $where\";\n$c = \"SELECT x.y FROM {$t} WHERE (a = \" . $v;\n$d = \"SELECT c.ville FROM clients c \" . $join;\n";
        let d2 = diagnostics(&Document::new(src2, Language::Php), Some((&c, "crm")));
        let m2: Vec<String> = d2.iter().map(|d| format!("{} {}", d.line, d.message)).collect();
        assert!(d2.iter().all(|x| x.line == 4), "{m2:#?}");
        assert!(d2.iter().any(|x| x.message.contains("ville")), "{m2:#?}");
        // La colonne fautive est soulignée elle-même.
        let p = d.iter().find(|x| x.message.contains("prenom")).unwrap();
        assert_eq!(&src.lines().nth(1).unwrap()[p.col..p.end_col], "prenom");
        // Sans catalogue : seulement ce qui se voit sans serveur.
        let d = diagnostics(&doc, None);
        assert!(d.iter().all(|x| !x.message.contains("inconnue")));
    }

    #[test]
    fn host_escapes_are_read_before_checking() {
        let errs = |lang: Language, src: &str| diagnostics(&Document::new(src, lang), None).into_iter().map(|d| (d.line, d.col, d.message)).collect::<Vec<_>>();
        // `\'` et `\\` du PHP, `\"` et `\n` des guillemets, échappements du Python et du JS : valides.
        assert!(errs(Language::Php, "<?php\n$a = 'SELECT a FROM t WHERE b <> \\'\\' AND c = 1';\n").is_empty());
        assert!(errs(Language::Php, "<?php\n$a = \"SELECT a, \\\"b\\\" FROM t WHERE c = 'it\\\\'s'\\nAND d = 1\";\n").is_empty());
        assert!(errs(Language::Python, "a = 'SELECT a FROM t WHERE b = \\'x\\''\n").is_empty());
        assert!(errs(Language::JavaScript, "const a = 'SELECT a FROM t WHERE b = \\'x\\'';\n").is_empty());
        // Une vraie faute reste, à sa place dans le document malgré les échappements avant elle.
        let e = errs(Language::Php, "<?php\n$a = 'SELECT a FROM t WHERE b <> \\'\\' AND (c = 1';\n");
        assert_eq!(e.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), vec![(1, 42)], "{e:?}");
        assert!(!errs(Language::JavaScript, "const a = 'SELECT a FROM t WHERE (b = 1';\n").is_empty());
        // Un modèle à {variables} n'est pas du SQL : signalé.
        assert!(!errs(Language::Php, "<?php\n$a = \"SELECT a FROM t WHERE {where}\";\n").is_empty());
    }

    /// Un fichier .sql est vérifié comme le SQL des chaînes, instruction par instruction : les
    /// formes de MySQL que la grammaire Tree-sitter ne connaît pas ne sont plus des erreurs, les
    /// vraies le restent ; pas de catalogue (un script crée les tables qu'il emploie).
    #[test]
    fn a_sql_file_is_checked_statement_by_statement() {
        let ok = "START TRANSACTION;\nALTER TABLE `t` ADD INDEX `i` (`c`), ALGORITHM=INPLACE, LOCK=NONE;\nCREATE TABLE x (\n  id INT NOT NULL,\n  FULLTEXT KEY `ft` (`id`)\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;\nGRANT ALL PRIVILEGES ON *.* TO 'u'@'%';\nSET @n = 1;\nPREPARE s FROM @q;\nDROP TEMPORARY TABLE IF EXISTS tmp;\nDELETE l FROM logs l JOIN t ON t.id = l.tid WHERE t.x = 1;\nSELECT nouveau FROM clients;\nCOMMIT;\n";
        let doc = Document::new(ok, Language::Sql);
        assert!(doc.syntax_errors().is_empty());
        let c = cat();
        let d = diagnostics(&doc, Some((&c, "crm")));
        assert!(d.is_empty(), "{d:#?}");
        let bad = "SELECT a FROM WHERE b = 1;\nINSERT INTO t (a, b) VALUES (1;\nSELECT 'abc;\n";
        let d = diagnostics(&Document::new(bad, Language::Sql), None);
        let lines: Vec<usize> = d.iter().filter(|x| x.severity == Severity::Error).map(|x| x.line).collect();
        assert!(lines.contains(&0) && lines.contains(&1) && lines.contains(&2), "{d:#?}");
    }
}
