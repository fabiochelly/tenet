//! Mesure de l'inférence de types PHP sur un projet : pour chaque `$x->membre` (et `X::membre`)
//! du code, le membre est effacé, la complétion est demandée juste après `->`, et l'on regarde
//! si la liste proposée contient le membre qui était écrit.
//!
//!     cargo run --profile fast -p tenet-core --example phpinfer -- <dossier>

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tenet_core::phptypes::{self, Class, Classes, FileTypes, Function};

struct Project {
    files: Vec<FileTypes>,
    classes: HashMap<String, Vec<(usize, usize)>>,
    functions: HashMap<String, Vec<(usize, usize)>>,
    globals: HashMap<String, String>,
}

impl Classes for Project {
    fn classes(&self, key: &str) -> Vec<&Class> {
        self.classes.get(key).into_iter().flatten().map(|&(f, i)| &self.files[f].classes[i]).collect()
    }
    fn functions(&self, key: &str) -> Vec<&Function> {
        self.functions.get(key).into_iter().flatten().map(|&(f, i)| &self.files[f].functions[i]).collect()
    }
    fn global(&self, name: &str) -> Option<String> {
        self.globals.get(name).cloned()
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "vendor" && n != ".git") {
                walk(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "php") {
            out.push(p);
        }
    }
}

#[derive(Default)]
struct Stats {
    total: usize,
    hit: usize,
    miss: usize,
    unknown: usize,
}

fn main() {
    let dir = std::env::args().nth(1).expect("dossier");
    let mut paths = Vec::new();
    walk(Path::new(&dir), &mut paths);
    paths.sort();
    let texts: Vec<String> = paths.iter().map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned()).collect();
    let started = Instant::now();
    let files: Vec<FileTypes> = texts.iter().map(|t| phptypes::parse(t).map(|tree| phptypes::extract(tree.root_node(), t.as_bytes())).unwrap_or_default()).collect();
    let mut project = Project { files, classes: HashMap::new(), functions: HashMap::new(), globals: HashMap::new() };
    for (f, ft) in project.files.iter().enumerate() {
        for (i, c) in ft.classes.iter().enumerate() {
            project.classes.entry(phptypes::key(&c.fqn)).or_default().push((f, i));
        }
        for (i, x) in ft.functions.iter().enumerate() {
            project.functions.entry(phptypes::key(&x.fqn)).or_default().push((f, i));
        }
        for (n, c) in &ft.globals {
            project.globals.entry(n.clone()).or_insert_with(|| c.clone());
        }
    }
    eprintln!("{} fichiers, extraction {} ms", paths.len(), started.elapsed().as_millis());
    if std::env::var("PROFILE").is_ok() {
        let mut worst: Vec<(u128, u128, &Path)> = texts
            .iter()
            .zip(&paths)
            .map(|(t, p)| {
                let t0 = Instant::now();
                let tree = phptypes::parse(t).unwrap();
                let a = t0.elapsed().as_micros();
                let t1 = Instant::now();
                let _ = phptypes::extract(tree.root_node(), t.as_bytes());
                (t1.elapsed().as_micros(), a, p.as_path())
            })
            .collect();
        worst.sort_by_key(|w| std::cmp::Reverse(w.0));
        for w in worst.iter().take(8) {
            eprintln!("extraction {} µs, analyse {} µs : {}", w.0, w.1, w.2.display());
        }
        return;
    }
    let (mut this, mut other, mut stat) = (Stats::default(), Stats::default(), Stats::default());
    let mut times: Vec<u128> = Vec::new();
    let mut misses: HashMap<String, usize> = HashMap::new();
    let mut unknowns: HashMap<String, usize> = HashMap::new();
    let verbose = std::env::var_os("VERBOSE").is_some();
    let only = std::env::var("ONLY").ok();
    for (pi, text) in texts.iter().enumerate() {
        if only.as_ref().is_some_and(|o| !paths[pi].to_string_lossy().contains(o.as_str())) {
            continue;
        }
        let Some(tree) = phptypes::parse(text) else { continue };
        let mut sites = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            let k = n.kind();
            if matches!(k, "member_call_expression" | "member_access_expression" | "nullsafe_member_call_expression" | "nullsafe_member_access_expression" | "scoped_call_expression")
                && let Some(name) = n.child_by_field_name("name").filter(|x| x.kind() == "name")
            {
                let obj = n.child_by_field_name("object").or_else(|| n.child_by_field_name("scope"));
                let recv = obj.map(|o| text[o.byte_range()].to_string()).unwrap_or_default();
                sites.push((name.start_byte(), name.end_byte(), recv, k.starts_with("scoped")));
            }
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_php::LANGUAGE_PHP.into()).unwrap();
        for (start, end, recv, scoped) in sites {
            let name = &text[start..end];
            let cut = format!("{}{}", &text[..start], &text[end..]);
            // L'éditeur garde un arbre à jour : le membre effacé se réanalyse en incrémental.
            let mut old = tree.clone();
            let row = text[..start].matches('\n').count();
            let col = start - text[..start].rfind('\n').map_or(0, |i| i + 1);
            old.edit(&tree_sitter::InputEdit {
                start_byte: start,
                old_end_byte: end,
                new_end_byte: start,
                start_position: tree_sitter::Point::new(row, col),
                old_end_position: tree_sitter::Point::new(row, col + end - start),
                new_end_position: tree_sitter::Point::new(row, col),
            });
            let Some(cut_tree) = parser.parse(&cut, Some(&old)) else { continue };
            let t0 = Instant::now();
            let res = phptypes::complete_with(&cut, start, &project, Some(&cut_tree));
            let us = t0.elapsed().as_micros();
            times.push(us);
            if us > 200_000 || std::env::var("PROF").is_ok() && us > 100_000 {
                let line = text[..start].matches('\n').count() + 1;
                eprintln!("LENT {us} µs {}:{line} {recv}->{name}", paths[pi].display());
            }
            let s = if scoped {
                &mut stat
            } else if recv == "$this" {
                &mut this
            } else {
                &mut other
            };
            s.total += 1;
            match res {
                None => {
                    s.unknown += 1;
                    if !scoped && recv != "$this" {
                        *unknowns.entry(recv.split("->").next().unwrap_or("").chars().take(30).collect()).or_default() += 1;
                    }
                }
                Some(c) if c.items.iter().any(|i| i.name.eq_ignore_ascii_case(name) || i.name.trim_start_matches('$') == name) => s.hit += 1,
                Some(c) => {
                    s.miss += 1;
                    *misses.entry(format!("{} :: {}", phptypes::short_type(&c.receiver), name)).or_default() += 1;
                    if verbose {
                        let line = text[..start].matches('\n').count() + 1;
                        eprintln!("MISS {}:{line} {recv}->{name} ({})", paths[pi].display(), c.receiver);
                    }
                }
            }
        }
    }
    let show = |label: &str, s: &Stats| {
        let inferred = s.hit + s.miss;
        println!(
            "{label:<10} {:>6} accès  inférés {:>5.1} %  justes {:>5.1} % (sur les inférés)  membre trouvé {:>5.1} % (sur tous)",
            s.total,
            100.0 * inferred as f64 / s.total.max(1) as f64,
            100.0 * s.hit as f64 / inferred.max(1) as f64,
            100.0 * s.hit as f64 / s.total.max(1) as f64
        );
    };
    show("$this->", &this);
    show("$x->", &other);
    show("X::", &stat);
    times.sort();
    let pct = |p: f64| times.get(((times.len() as f64 * p) as usize).min(times.len().saturating_sub(1))).copied().unwrap_or(0);
    println!("temps par complétion (analyse du fichier comprise) : médiane {} µs, p95 {} µs, max {} µs", pct(0.5), pct(0.95), pct(1.0));
    let mut m: Vec<_> = misses.into_iter().collect();
    m.sort_by(|a, b| b.1.cmp(&a.1));
    println!("membres absents les plus fréquents : {:?}", &m[..m.len().min(15)]);
    let mut u: Vec<_> = unknowns.into_iter().collect();
    u.sort_by(|a, b| b.1.cmp(&a.1));
    println!("receveurs inconnus les plus fréquents : {:?}", &u[..u.len().min(25)]);
}
