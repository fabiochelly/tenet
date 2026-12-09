//! Mesure des inspections sur un projet entier : cargo run --profile fast -p tenet-core --example phpcheck_project -- <racine>
use tenet_core::phpcheck::{self, ClassInfo, Decls, FnInfo, Lookup, key};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

struct Proj { fns: HashMap<String, Vec<FnInfo>>, classes: HashMap<String, Vec<ClassInfo>>, vendor: String }
impl Lookup for Proj {
    fn functions(&self, k: &str) -> Vec<&FnInfo> { self.fns.get(k).map(|v| v.iter().collect()).unwrap_or_default() }
    fn classes(&self, k: &str) -> Vec<&ClassInfo> { self.classes.get(k).map(|v| v.iter().collect()).unwrap_or_default() }
    fn in_vendor(&self, k: &str) -> bool { k.len() > 3 && self.vendor.contains(k) }
}

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        let n = e.file_name().to_string_lossy().to_string();
        if p.is_dir() { if !matches!(n.as_str(), ".git" | "vendor" | "node_modules" | ".venv" | "temp" | "storage") { walk(&p, out) } }
        else if n.ends_with(".php") { out.push(p) }
    }
}

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).unwrap());
    let mut files = Vec::new(); walk(&root, &mut files);
    let t0 = Instant::now();
    let decls: Vec<Decls> = files.par_iter().map(|p| {
        let text = std::fs::read_to_string(p).unwrap_or_default();
        let mut parser = tree_sitter::Parser::new(); parser.set_language(&tenet_core::syntax::php_language()).unwrap();
        let tree = parser.parse(&text, None).unwrap();
        phpcheck::declarations(tree.root_node(), text.as_bytes())
    }).collect();
    let t1 = t0.elapsed();
    let mut proj = Proj { fns: HashMap::new(), classes: HashMap::new(), vendor: std::fs::read_to_string(root.join("composer.lock")).unwrap_or_default().to_ascii_lowercase() };
    for d in decls { for f in d.functions { proj.fns.entry(key(&f.name)).or_default().push(f) } for c in d.classes { proj.classes.entry(key(&c.name)).or_default().push(c) } }
    let t2 = Instant::now();
    let res = phpcheck::check_all(&files, &proj);
    let t3 = t2.elapsed();
    let mut by: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (i, fs) in &res {
        let text = std::fs::read_to_string(&files[*i]).unwrap_or_default();
        for f in fs {
            let line = text[..f.range.start].matches('\n').count() + 1;
            by.entry(f.code).or_default().push(format!("{}:{} {:?} {}", files[*i].strip_prefix(&root).unwrap().display(), line, f.args, text[f.range.clone()].chars().take(60).collect::<String>()));
        }
    }
    println!("{} fichiers ; déclarations {:?} ; vérifications {:?} ; {} cœurs", files.len(), t1, t3, rayon::current_num_threads());
    for (c, v) in &by { println!("== {c} : {}", v.len()); for x in v.iter().take(std::env::args().nth(2).and_then(|n| n.parse().ok()).unwrap_or(6)) { println!("   {x}") } }
}
