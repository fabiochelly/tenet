//! Essai de torture : des suites de modifications du code (méthode ajoutée, supprimée,
//! renommée avec ou sans ses appels, signature changée, lignes ajoutées ou retirées au milieu,
//! fichier créé, déplacé, supprimé, texte en cours de frappe, onglet modifié non enregistré,
//! changement fait hors de Tenet, retour en arrière), et après chaque étape, tout ce que Tenet
//! tient à jour au fil des modifications comparé à la même chose refaite de zéro sur les
//! fichiers du moment (l'oracle) :
//!
//! - l'index du projet mis à jour fichier par fichier, contre l'index reconstruit ;
//! - les compteurs d'usages et les recherches d'usages, avec les références gardées
//!   (`RefCache`) d'une étape à l'autre, contre un index neuf et un cache vide ;
//! - dans l'intervalle où un fichier est enregistré mais pas encore réindexé (et pour un onglet
//!   modifié non enregistré), les mêmes réponses avec le cache gardé qu'avec un cache vide ;
//! - les inspections de Tenet balayées au fil des index (résultats gardés, fichiers revus seuls),
//!   contre un balayage complet, et la vérification du fichier affiché contre le balayage.
//!
//! Le projet est tiré d'un modèle (classes, méthodes, fonctions, appels, en PHP, JavaScript et
//! Python), rendu en texte à chaque étape. En cas d'écart, la suite d'étapes est réduite
//! (chaque étape retirée tant que l'écart demeure) et affichée.
//!
//! Version longue : `TENET_TORTURE_SEEDS=200 TENET_TORTURE_STEPS=120 cargo test --profile fast
//! -p tenet-app torture_long -- --ignored --nocapture` ; `TENET_TORTURE_SEED=n` rejoue une graine.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tenet_core::hierarchy::Family;
use tenet_core::index::SymbolKind;
use tenet_core::usages::{MemberFilter, Want};

use crate::project::ProjectIndex;
use crate::usagesearch::{Counted, RefCache, Target};

// ---------------------------------------------------------------- modèle

#[derive(Clone, Debug, PartialEq)]
enum Call {
    /// `$this->m(…)` (dans une méthode), `C::m(…)` ailleurs.
    This(String, usize),
    Static(String, String, usize),
    New(String),
    /// `$o = new C(); $o->m(…)`.
    Via(String, String, usize),
    Fn(String, usize),
}

#[derive(Clone, Debug)]
struct Meth {
    name: String,
    params: usize,
    stat: bool,
    ret: bool,
    calls: Vec<Call>,
    pad: usize,
}

#[derive(Clone, Debug)]
struct Class {
    name: String,
    parent: Option<String>,
    meths: Vec<Meth>,
    pad: usize,
}

#[derive(Clone, Debug)]
struct Func {
    name: String,
    params: usize,
    calls: Vec<Call>,
    pad: usize,
}

#[derive(Clone, Debug, Default)]
struct SrcFile {
    classes: Vec<Class>,
    funcs: Vec<Func>,
    top: Vec<Call>,
    pad: usize,
    /// PHP : les fichiers inclus (chemins relatifs à la racine).
    includes: Vec<String>,
    /// Texte coupé à cette fraction (en millièmes) : frappe en cours, code illisible.
    cut: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct Model {
    files: BTreeMap<String, SrcFile>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lang {
    Php,
    Js,
    Py,
}

fn lang_of(path: &str) -> Lang {
    if path.ends_with(".php") {
        Lang::Php
    } else if path.ends_with(".js") {
        Lang::Js
    } else {
        Lang::Py
    }
}

const CLASSES: &[&str] = &["Alpha", "Beta", "Gamma", "Delta", "Omega"];
const METHODS: &[&str] = &["run", "go", "load", "save", "fetch", "build", "size", "go2"];
const FUNCS: &[&str] = &["helper", "make", "boot", "tick", "helper_x"];
const PATHS: &[&str] = &["a.php", "b.php", "c.php", "sub/d.php", "sub/e.php", "lib/f.php", "g.js", "sub/h.js", "i.py", "sub/j.py"];

/// Le chemin de `to` vu du dossier de `from` (chemins relatifs à la racine).
fn relative(from: &str, to: &str) -> String {
    let depth = from.matches('/').count();
    format!("{}{to}", "../".repeat(depth))
}

fn args(n: usize) -> String {
    (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
}

fn params(lang: Lang, n: usize, method: bool, stat: bool) -> String {
    let mut v: Vec<String> = (0..n).map(|i| if lang == Lang::Php { format!("$p{i}") } else { format!("p{i}") }).collect();
    if lang == Lang::Py && method && !stat {
        v.insert(0, "self".into());
    }
    v.join(", ")
}

fn render_call(lang: Lang, c: &Call, in_method: bool, ind: &str, out: &mut String) {
    let line = match (lang, c) {
        (Lang::Php, Call::This(m, n)) if in_method => format!("$this->{m}({});", args(*n)),
        (Lang::Php, Call::This(m, n)) => format!("{m}({});", args(*n)),
        (Lang::Php, Call::Static(c, m, n)) => format!("{c}::{m}({});", args(*n)),
        (Lang::Php, Call::New(c)) => format!("$n = new {c}();"),
        (Lang::Php, Call::Via(c, m, n)) => format!("$o = new {c}(); $o->{m}({});", args(*n)),
        (Lang::Php, Call::Fn(f, n)) => format!("{f}({});", args(*n)),
        (Lang::Js, Call::This(m, n)) if in_method => format!("this.{m}({});", args(*n)),
        (Lang::Js, Call::This(m, n)) => format!("{m}({});", args(*n)),
        (Lang::Js, Call::Static(c, m, n)) => format!("{c}.{m}({});", args(*n)),
        (Lang::Js, Call::New(c)) => format!("new {c}();"),
        (Lang::Js, Call::Via(c, m, n)) => format!("{{ const o = new {c}(); o.{m}({}); }}", args(*n)),
        (Lang::Js, Call::Fn(f, n)) => format!("{f}({});", args(*n)),
        (Lang::Py, Call::This(m, n)) if in_method => format!("self.{m}({})", args(*n)),
        (Lang::Py, Call::This(m, n)) => format!("{m}({})", args(*n)),
        (Lang::Py, Call::Static(c, m, n)) => format!("{c}.{m}({})", args(*n)),
        (Lang::Py, Call::New(c)) => format!("{c}()"),
        (Lang::Py, Call::Via(c, m, n)) => format!("o = {c}(); o.{m}({})", args(*n)),
        (Lang::Py, Call::Fn(f, n)) => format!("{f}({})", args(*n)),
    };
    out.push_str(ind);
    out.push_str(&line);
    out.push('\n');
}

fn pad(lang: Lang, n: usize, ind: &str, out: &mut String) {
    for i in 0..n {
        if i % 2 == 0 {
            out.push('\n');
        } else {
            out.push_str(ind);
            out.push_str(if lang == Lang::Py { "# remplissage\n" } else { "// remplissage\n" });
        }
    }
}

fn render(path: &str, f: &SrcFile) -> String {
    let lang = lang_of(path);
    let mut out = String::new();
    if lang == Lang::Php {
        out.push_str("<?php\n");
    }
    pad(lang, f.pad, "", &mut out);
    for inc in f.includes.iter().filter(|_| lang == Lang::Php) {
        out.push_str(&format!("require_once __DIR__ . '/{}';\n", relative(path, inc)));
    }
    for c in &f.classes {
        match lang {
            Lang::Php | Lang::Js => {
                let ext = c.parent.as_ref().map(|p| format!(" extends {p}")).unwrap_or_default();
                out.push_str(&format!("class {}{ext} {{\n", c.name));
            }
            Lang::Py => {
                let ext = c.parent.as_ref().map(|p| format!("({p})")).unwrap_or_default();
                out.push_str(&format!("class {}{ext}:\n", c.name));
                if c.meths.is_empty() {
                    out.push_str("    pass\n");
                }
            }
        }
        pad(lang, c.pad, "    ", &mut out);
        for m in &c.meths {
            let p = params(lang, m.params, true, m.stat);
            match lang {
                Lang::Php => {
                    let st = if m.stat { "static " } else { "" };
                    let ret = if m.ret { ": int" } else { "" };
                    out.push_str(&format!("    public {st}function {}({p}){ret} {{\n", m.name));
                }
                Lang::Js => {
                    let st = if m.stat { "static " } else { "" };
                    out.push_str(&format!("    {st}{}({p}) {{\n", m.name));
                }
                Lang::Py => {
                    if m.stat {
                        out.push_str("    @staticmethod\n");
                    }
                    out.push_str(&format!("    def {}({p}):\n", m.name));
                }
            }
            pad(lang, m.pad, "        ", &mut out);
            for call in &m.calls {
                render_call(lang, call, !m.stat, "        ", &mut out);
            }
            match lang {
                Lang::Php | Lang::Js if m.ret => out.push_str("        return 1;\n    }\n"),
                Lang::Php | Lang::Js => out.push_str("    }\n"),
                Lang::Py => out.push_str(if m.ret { "        return 1\n" } else { "        pass\n" }),
            }
        }
        if lang != Lang::Py {
            out.push_str("}\n");
        }
    }
    for f in &f.funcs {
        let p = params(lang, f.params, false, false);
        match lang {
            Lang::Php | Lang::Js => out.push_str(&format!("function {}({p}) {{\n", f.name)),
            Lang::Py => out.push_str(&format!("def {}({p}):\n", f.name)),
        }
        pad(lang, f.pad, "    ", &mut out);
        for call in &f.calls {
            render_call(lang, call, false, "    ", &mut out);
        }
        out.push_str(if lang == Lang::Py { "    pass\n" } else { "}\n" });
    }
    for call in &f.top {
        render_call(lang, call, false, "", &mut out);
    }
    if let Some(cut) = f.cut {
        // Coupé au milieu d'une ligne : du code qui ne se lit plus.
        let at = out.len() * cut / 1000;
        let at = (0..=at).rev().find(|&i| out.is_char_boundary(i)).unwrap_or(0);
        out.truncate(at.max(if lang == Lang::Php { 6 } else { 0 }));
    }
    out
}

// ---------------------------------------------------------------- étapes

#[derive(Clone, Debug)]
enum Loc {
    Top,
    Func(String),
    Meth(String, String),
}

#[derive(Clone, Debug)]
enum Op {
    AddMethod { file: String, class: String, m: Meth },
    DelMethod { file: String, class: String, name: String },
    RenameMethod { file: String, class: String, from: String, to: String, sites: bool },
    AddCall { file: String, at: Loc, call: Call },
    DelCall { file: String, at: Loc, i: usize },
    AddFunc { file: String, f: Func },
    DelFunc { file: String, name: String },
    RenameFunc { file: String, from: String, to: String, sites: bool },
    AddClass { file: String, c: Class },
    DelClass { file: String, name: String },
    RenameClass { file: String, from: String, to: String, sites: bool },
    Params { file: String, class: Option<String>, name: String, params: usize },
    Ret { file: String, class: String, name: String },
    Pad { file: String, at: Loc, pad: usize },
    Parent { file: String, class: String, parent: Option<String> },
    Include { file: String, target: String },
    Move { from: String, to: String },
    Delete { file: String },
    Create { file: String, f: SrcFile },
    Cut { file: String, cut: Option<usize> },
    /// Le modèle d'avant l'étape précédente (Ctrl-Z, `git checkout` d'un fichier).
    Undo,
}

/// Comment la modification arrive à Tenet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// Enregistrée dans Tenet : écrite, puis réindexée (vérifiée aussi entre les deux).
    Save,
    /// Faite hors de Tenet (git, terminal, autre éditeur) : écrite, puis Tenet relit le disque.
    External,
    /// Onglet modifié non enregistré (vérifiée avec son texte), puis enregistrée.
    Dirty,
}

#[derive(Clone, Debug)]
struct Step {
    op: Op,
    how: How,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn rand_call(r: &mut Rng, m: &Model) -> Call {
    // Surtout des noms qui existent (des usages à compter), parfois d'autres (appels cassés).
    let class = |r: &mut Rng| {
        let existing: Vec<&String> = m.files.values().flat_map(|f| f.classes.iter().map(|c| &c.name)).collect();
        if !existing.is_empty() && r.chance(80) { (*r.pick(&existing)).clone() } else { r.pick(CLASSES).to_string() }
    };
    let method = |r: &mut Rng| r.pick(METHODS).to_string();
    let n = r.below(3);
    match r.below(5) {
        0 => Call::This(method(r), n),
        1 => Call::Static(class(r), method(r), n),
        2 => Call::New(class(r)),
        3 => Call::Via(class(r), method(r), n),
        _ => Call::Fn(r.pick(FUNCS).to_string(), n),
    }
}

fn rand_meth(r: &mut Rng, m: &Model) -> Meth {
    let calls = (0..r.below(3)).map(|_| rand_call(r, m)).collect();
    Meth { name: r.pick(METHODS).to_string(), params: r.below(3), stat: r.chance(20), ret: r.chance(40), calls, pad: r.below(3) }
}

fn rand_class(r: &mut Rng, m: &Model) -> Class {
    let meths = (0..1 + r.below(3)).map(|_| rand_meth(r, m)).collect();
    let parent = r.chance(30).then(|| r.pick(CLASSES).to_string());
    Class { name: r.pick(CLASSES).to_string(), parent, meths, pad: r.below(2) }
}

fn rand_func(r: &mut Rng, m: &Model) -> Func {
    let calls = (0..r.below(3)).map(|_| rand_call(r, m)).collect();
    Func { name: r.pick(FUNCS).to_string(), params: r.below(3), calls, pad: r.below(2) }
}

fn rand_file(r: &mut Rng, m: &Model) -> SrcFile {
    let classes = (0..r.below(3)).map(|_| rand_class(r, m)).collect();
    let funcs = (0..r.below(2)).map(|_| rand_func(r, m)).collect();
    let top = (0..r.below(3)).map(|_| rand_call(r, m)).collect();
    SrcFile { classes, funcs, top, pad: r.below(3), includes: Vec::new(), cut: None }
}

fn rand_loc(r: &mut Rng, f: &SrcFile) -> Loc {
    match r.below(3) {
        0 if !f.funcs.is_empty() => Loc::Func(r.pick(&f.funcs).name.clone()),
        1 if f.classes.iter().any(|c| !c.meths.is_empty()) => {
            let with: Vec<&Class> = f.classes.iter().filter(|c| !c.meths.is_empty()).collect();
            let c = r.pick(&with);
            Loc::Meth(c.name.clone(), r.pick(&c.meths).name.clone())
        }
        _ => Loc::Top,
    }
}

/// Une étape tirée au hasard, applicable au modèle.
fn rand_step(r: &mut Rng, m: &Model) -> Step {
    let files: Vec<&String> = m.files.keys().collect();
    let how = match r.below(10) {
        0..=5 => How::Save,
        6..=7 => How::External,
        _ => How::Dirty,
    };
    let file = (*r.pick(&files)).clone();
    let f = &m.files[&file];
    let class = (!f.classes.is_empty()).then(|| r.pick(&f.classes).clone());
    let op = match r.below(22) {
        0 | 1 if class.is_some() => {
            let c = class.unwrap();
            Op::AddMethod { file, class: c.name, m: rand_meth(r, m) }
        }
        2 if class.as_ref().is_some_and(|c| !c.meths.is_empty()) => {
            let c = class.unwrap();
            let name = r.pick(&c.meths).name.clone();
            Op::DelMethod { file, class: c.name, name }
        }
        3 | 4 if class.as_ref().is_some_and(|c| !c.meths.is_empty()) => {
            let c = class.unwrap();
            let from = r.pick(&c.meths).name.clone();
            Op::RenameMethod { file, class: c.name, from, to: r.pick(METHODS).to_string(), sites: r.chance(60) }
        }
        5..=7 => Op::AddCall { at: rand_loc(r, f), file, call: rand_call(r, m) },
        8 => Op::DelCall { at: rand_loc(r, f), file, i: r.below(3) },
        9 => Op::AddFunc { file, f: rand_func(r, m) },
        10 if !f.funcs.is_empty() => Op::DelFunc { name: r.pick(&f.funcs).name.clone(), file },
        11 if !f.funcs.is_empty() => Op::RenameFunc { from: r.pick(&f.funcs).name.clone(), file, to: r.pick(FUNCS).to_string(), sites: r.chance(60) },
        12 => Op::AddClass { file, c: rand_class(r, m) },
        13 if class.is_some() => Op::DelClass { file, name: class.unwrap().name },
        14 if class.is_some() => Op::RenameClass { file, from: class.unwrap().name, to: r.pick(CLASSES).to_string(), sites: r.chance(60) },
        15 if class.as_ref().is_some_and(|c| !c.meths.is_empty()) => {
            let c = class.unwrap();
            let name = r.pick(&c.meths).name.clone();
            Op::Params { file, class: Some(c.name), name, params: r.below(3) }
        }
        15 if !f.funcs.is_empty() => Op::Params { name: r.pick(&f.funcs).name.clone(), file, class: None, params: r.below(3) },
        16 if class.as_ref().is_some_and(|c| !c.meths.is_empty()) => {
            let c = class.unwrap();
            let name = r.pick(&c.meths).name.clone();
            Op::Ret { file, class: c.name, name }
        }
        17 => Op::Pad { at: rand_loc(r, f), file, pad: r.below(5) },
        18 if class.is_some() => Op::Parent { file, class: class.unwrap().name, parent: r.chance(70).then(|| r.pick(CLASSES).to_string()) },
        19 => {
            let to = r.pick(PATHS).to_string();
            if m.files.contains_key(&to) || lang_of(&to) != lang_of(&file) {
                Op::Include { target: (*r.pick(&files)).clone(), file }
            } else {
                return Step { op: Op::Move { from: file, to }, how: if r.chance(50) { How::External } else { How::Save } };
            }
        }
        20 => {
            let to = r.pick(PATHS).to_string();
            let how = if r.chance(50) { How::External } else { How::Save };
            if m.files.contains_key(&to) {
                return Step { op: Op::Delete { file: to }, how };
            }
            return Step { op: Op::Create { file: to, f: rand_file(r, m) }, how };
        }
        21 => Op::Cut { file, cut: (f.cut.is_none()).then(|| 200 + r.below(700)) },
        _ => {
            if r.chance(50) {
                return Step { op: Op::Undo, how: if r.chance(50) { How::External } else { How::Save } };
            }
            Op::AddCall { at: rand_loc(r, f), file, call: rand_call(r, m) }
        }
    };
    Step { op, how }
}

fn rename_call(c: &mut Call, class_from: Option<&str>, meth_from: Option<&str>, fn_from: Option<&str>, to: &str) {
    match c {
        Call::This(m, _) if meth_from == Some(m.as_str()) && class_from.is_none() => *m = to.into(),
        Call::Static(cl, m, _) | Call::Via(cl, m, _) => {
            if meth_from == Some(m.as_str()) && class_from.is_none() {
                *m = to.into();
            } else if class_from == Some(cl.as_str()) && meth_from.is_none() {
                *cl = to.into();
            }
        }
        Call::New(cl) if class_from == Some(cl.as_str()) && meth_from.is_none() => *cl = to.into(),
        Call::Fn(f, _) if fn_from == Some(f.as_str()) => *f = to.into(),
        _ => {}
    }
}

fn each_call(m: &mut Model, mut f: impl FnMut(&mut Call)) {
    for file in m.files.values_mut() {
        file.top.iter_mut().for_each(&mut f);
        for fun in &mut file.funcs {
            fun.calls.iter_mut().for_each(&mut f);
        }
        for c in &mut file.classes {
            for me in &mut c.meths {
                me.calls.iter_mut().for_each(&mut f);
            }
        }
    }
}

fn calls_at<'a>(f: &'a mut SrcFile, at: &Loc) -> Option<&'a mut Vec<Call>> {
    match at {
        Loc::Top => Some(&mut f.top),
        Loc::Func(n) => f.funcs.iter_mut().find(|x| &x.name == n).map(|x| &mut x.calls),
        Loc::Meth(c, n) => f.classes.iter_mut().find(|x| &x.name == c)?.meths.iter_mut().find(|x| &x.name == n).map(|x| &mut x.calls),
    }
}

/// Applique l'étape au modèle ; rend les fichiers touchés (chemins relatifs), ou None si elle
/// ne s'applique pas (suite réduite : ce qu'elle visait n'existe plus).
fn apply(m: &mut Model, history: &mut Vec<Model>, op: &Op) -> Option<Vec<String>> {
    let before = m.clone();
    let touched = match op {
        Op::Undo => {
            let prev = history.pop()?;
            let mut t: Vec<String> = prev.files.keys().chain(m.files.keys()).cloned().collect();
            t.sort();
            t.dedup();
            *m = prev;
            return Some(t);
        }
        Op::AddMethod { file, class, m: me } => {
            m.files.get_mut(file)?.classes.iter_mut().find(|c| &c.name == class)?.meths.push(me.clone());
            vec![file.clone()]
        }
        Op::DelMethod { file, class, name } => {
            let c = m.files.get_mut(file)?.classes.iter_mut().find(|c| &c.name == class)?;
            let i = c.meths.iter().position(|x| &x.name == name)?;
            c.meths.remove(i);
            vec![file.clone()]
        }
        Op::RenameMethod { file, class, from, to, sites } => {
            m.files.get_mut(file)?.classes.iter_mut().find(|c| &c.name == class)?.meths.iter_mut().find(|x| &x.name == from)?.name = to.clone();
            if *sites {
                each_call(m, |c| rename_call(c, None, Some(from), None, to));
                m.files.keys().cloned().collect()
            } else {
                vec![file.clone()]
            }
        }
        Op::AddCall { file, at, call } => {
            calls_at(m.files.get_mut(file)?, at)?.push(call.clone());
            vec![file.clone()]
        }
        Op::DelCall { file, at, i } => {
            let v = calls_at(m.files.get_mut(file)?, at)?;
            if *i >= v.len() {
                return None;
            }
            v.remove(*i);
            vec![file.clone()]
        }
        Op::AddFunc { file, f } => {
            m.files.get_mut(file)?.funcs.push(f.clone());
            vec![file.clone()]
        }
        Op::DelFunc { file, name } => {
            let fs = &mut m.files.get_mut(file)?.funcs;
            let i = fs.iter().position(|x| &x.name == name)?;
            fs.remove(i);
            vec![file.clone()]
        }
        Op::RenameFunc { file, from, to, sites } => {
            m.files.get_mut(file)?.funcs.iter_mut().find(|x| &x.name == from)?.name = to.clone();
            if *sites {
                each_call(m, |c| rename_call(c, None, None, Some(from), to));
                m.files.keys().cloned().collect()
            } else {
                vec![file.clone()]
            }
        }
        Op::AddClass { file, c } => {
            m.files.get_mut(file)?.classes.push(c.clone());
            vec![file.clone()]
        }
        Op::DelClass { file, name } => {
            let cs = &mut m.files.get_mut(file)?.classes;
            let i = cs.iter().position(|x| &x.name == name)?;
            cs.remove(i);
            vec![file.clone()]
        }
        Op::RenameClass { file, from, to, sites } => {
            m.files.get_mut(file)?.classes.iter_mut().find(|x| &x.name == from)?.name = to.clone();
            if *sites {
                each_call(m, |c| rename_call(c, Some(from), None, None, to));
                for f in m.files.values_mut() {
                    for c in &mut f.classes {
                        if c.parent.as_deref() == Some(from) {
                            c.parent = Some(to.clone());
                        }
                    }
                }
                m.files.keys().cloned().collect()
            } else {
                vec![file.clone()]
            }
        }
        Op::Params { file, class, name, params } => {
            let f = m.files.get_mut(file)?;
            match class {
                Some(c) => f.classes.iter_mut().find(|x| &x.name == c)?.meths.iter_mut().find(|x| &x.name == name)?.params = *params,
                None => f.funcs.iter_mut().find(|x| &x.name == name)?.params = *params,
            }
            vec![file.clone()]
        }
        Op::Ret { file, class, name } => {
            let me = m.files.get_mut(file)?.classes.iter_mut().find(|x| &x.name == class)?.meths.iter_mut().find(|x| &x.name == name)?;
            me.ret = !me.ret;
            vec![file.clone()]
        }
        Op::Pad { file, at, pad } => {
            let f = m.files.get_mut(file)?;
            match at {
                Loc::Top => f.pad = *pad,
                Loc::Func(n) => f.funcs.iter_mut().find(|x| &x.name == n)?.pad = *pad,
                Loc::Meth(c, n) => f.classes.iter_mut().find(|x| &x.name == c)?.meths.iter_mut().find(|x| &x.name == n)?.pad = *pad,
            }
            vec![file.clone()]
        }
        Op::Parent { file, class, parent } => {
            m.files.get_mut(file)?.classes.iter_mut().find(|x| &x.name == class)?.parent = parent.clone();
            vec![file.clone()]
        }
        Op::Include { file, target } => {
            if !m.files.contains_key(target) || file == target {
                return None;
            }
            let f = m.files.get_mut(file)?;
            if f.includes.contains(target) {
                f.includes.retain(|t| t != target);
            } else {
                f.includes.push(target.clone());
            }
            vec![file.clone()]
        }
        Op::Move { from, to } => {
            if m.files.contains_key(to) || lang_of(from) != lang_of(to) {
                return None;
            }
            let f = m.files.remove(from)?;
            m.files.insert(to.clone(), f);
            vec![from.clone(), to.clone()]
        }
        Op::Delete { file } => {
            m.files.remove(file)?;
            vec![file.clone()]
        }
        Op::Create { file, f } => {
            if m.files.contains_key(file) {
                return None;
            }
            m.files.insert(file.clone(), f.clone());
            vec![file.clone()]
        }
        Op::Cut { file, cut } => {
            m.files.get_mut(file)?.cut = *cut;
            vec![file.clone()]
        }
    };
    history.push(before);
    Some(touched)
}

/// Le projet de départ.
fn start_model(r: &mut Rng) -> Model {
    let mut m = Model::default();
    let n = 4 + r.below(4);
    let mut paths: Vec<&str> = PATHS.to_vec();
    for _ in 0..n {
        let p = paths.remove(r.below(paths.len()));
        let f = rand_file(r, &m);
        m.files.insert(p.to_string(), f);
    }
    // Des classes et des fonctions à appeler d'un fichier à l'autre.
    let php: Vec<String> = m.files.keys().filter(|p| lang_of(p) == Lang::Php).cloned().collect();
    if let Some(first) = php.first() {
        let c = rand_class(r, &m);
        m.files.get_mut(first).unwrap().classes.push(c);
        if let Some(second) = php.get(1) {
            m.files.get_mut(second).unwrap().includes.push(first.clone());
        }
    }
    m
}

// ---------------------------------------------------------------- état suivi et oracle

/// Ce que Tenet tient à jour au fil des étapes.
struct World {
    root: PathBuf,
    index: Arc<ProjectIndex>,
    cache: RefCache,
    sweep: crate::inspect::SweepSim,
    /// Date des fichiers écrits : chaque écriture avance d'une seconde, pour que deux
    /// écritures rapprochées (même taille) ne gardent jamais la même date.
    clock: std::time::SystemTime,
}

fn settings() -> crate::settings::Settings {
    crate::settings::Settings::default()
}

impl World {
    fn write(&mut self, model: &Model, touched: &[String]) {
        for rel in touched {
            let p = self.root.join(rel);
            match model.files.get(rel) {
                Some(f) => {
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(&p, render(rel, f)).unwrap();
                    self.clock += std::time::Duration::from_secs(1);
                    let file = std::fs::File::options().write(true).open(&p).unwrap();
                    file.set_modified(self.clock).unwrap();
                }
                None => {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }

    fn reindex(&mut self, touched: &[String]) {
        let rels = touched.iter().map(PathBuf::from).collect();
        self.index = Arc::new(crate::project::reindexed(&self.index, &self.root, rels).0);
    }

    fn refresh(&mut self) {
        if let Some(next) = crate::project::refreshed(&self.index, &self.root, &settings(), &[]) {
            self.index = Arc::new(next);
        }
    }
}

/// Les déclarations à compter de chaque famille, comme les compteurs d'usages de l'éditeur
/// (classes, méthodes avec le filtre de leur receveur, fonctions libres).
fn decls(ix: &ProjectIndex) -> Vec<(Family, Vec<Counted>)> {
    let mut by: BTreeMap<u8, (Family, Vec<Counted>)> = BTreeMap::new();
    let h = &ix.hierarchy;
    let mut syms: Vec<_> = ix.symbols.iter().collect();
    syms.sort_by(|a, b| (&a.path, a.line, &a.name).cmp(&(&b.path, b.line, &b.name)));
    for s in syms {
        let Some(family) = Family::of(tenet_core::Language::from_path(&s.path)) else { continue };
        let name = s.name.to_string();
        let target = match (s.kind, &s.container) {
            (SymbolKind::Class, _) => Target { want: Want::Class { name: name.clone() }, family, filter: None },
            (SymbolKind::Method, Some(c)) => {
                let id = h.find_one(family, c, Some(&s.path));
                let decl = id.and_then(|id| h.resolve_method(id, &name));
                let filter = Some(MemberFilter::new(h, family, &name, decl, Some(c)));
                Target { want: Want::Member { name: name.clone(), decl, class: Some(c.to_string()) }, family, filter }
            }
            (SymbolKind::Function, None) => Target { want: Want::Function { name: name.clone() }, family, filter: None },
            _ => continue,
        };
        let key = (s.container.as_ref().map(|c| format!("{}@{}", s.path.display(), c)), format!("{name}@{}:{}", s.path.display(), s.line));
        by.entry(family as u8).or_insert_with(|| (family, Vec::new())).1.push(Counted { key, target });
    }
    by.into_values().collect()
}

fn counts(ix: &Arc<ProjectIndex>, cache: &RefCache, root: &Path) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for (_, list) in decls(ix) {
        for ((c, n), k) in crate::usagesearch::count(ix.clone(), cache.clone(), root.to_path_buf(), list, &[], &AtomicBool::new(false)) {
            out.insert(format!("{}::{n}", c.unwrap_or_default()), k);
        }
    }
    out
}

/// Les cibles des recherches d'usages : chaque nom du modèle, en méthode, classe et fonction.
fn targets() -> Vec<(String, Family, Want)> {
    let mut v = Vec::new();
    for family in [Family::Php, Family::Js, Family::Python] {
        for m in METHODS {
            v.push((format!("{family:?} ->{m}"), family, Want::Member { name: m.to_string(), decl: None, class: None }));
        }
        for c in CLASSES {
            v.push((format!("{family:?} class {c}"), family, Want::Class { name: c.to_string() }));
        }
        for f in FUNCS {
            v.push((format!("{family:?} {f}()"), family, Want::Function { name: f.to_string() }));
        }
    }
    v
}

fn searches(ix: &Arc<ProjectIndex>, cache: &RefCache, root: &Path, dirty: &HashMap<PathBuf, String>) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for (label, family, want) in targets() {
        let hits = crate::usagesearch::search(ix.clone(), cache.clone(), root.to_path_buf(), Target { want, family, filter: None }, dirty.clone(), &[], &AtomicBool::new(false));
        let v: Vec<String> = hits.iter().map(|h| format!("{}:{}:{} {:?} « {} » {:?}", h.path.display(), h.line + 1, h.col, h.group, h.text, h.ranges)).collect();
        if !v.is_empty() {
            out.insert(label, v);
        }
    }
    out
}

fn show_diags(d: &HashMap<PathBuf, Vec<crate::editor::Diagnostic>>, root: &Path) -> BTreeMap<String, Vec<String>> {
    d.iter()
        .map(|(p, list)| {
            let mut v: Vec<String> = list.iter().map(|d| format!("{}:{}-{}:{} {:?} {} {:?}", d.line + 1, d.col, d.end_line + 1, d.end_col, d.severity, d.message.lines().next().unwrap_or(""), d.related.iter().map(|r| (r.path.as_ref().map(|p| p.strip_prefix(root).unwrap_or(p).to_path_buf()), r.line + 1, r.label.clone())).collect::<Vec<_>>())).collect();
            v.sort();
            (p.strip_prefix(root).unwrap_or(p).display().to_string(), v)
        })
        .collect()
}

/// La première différence entre deux tables, en clair.
fn first_diff<V: PartialEq + std::fmt::Debug>(what: &str, got: &BTreeMap<String, V>, want: &BTreeMap<String, V>) -> Option<String> {
    for (k, v) in got {
        match want.get(k) {
            Some(w) if w == v => {}
            Some(w) => return Some(format!("{what} « {k} » :\n  suivi  : {v:?}\n  oracle : {w:?}")),
            None => return Some(format!("{what} « {k} » en trop :\n  suivi  : {v:?}")),
        }
    }
    want.iter().find(|(k, _)| !got.contains_key(*k)).map(|(k, w)| format!("{what} « {k} » manquant :\n  oracle : {w:?}"))
}

/// Ce qui est tenu à jour, contre l'oracle refait de zéro sur les fichiers du moment.
fn check_settled(w: &mut World, deep: bool) -> Option<String> {
    let fresh = Arc::new(crate::project::build(&w.root, &settings()));
    if let Some(d) = crate::project::index_diff(&w.index, &fresh) {
        return Some(format!("index : {d}"));
    }
    let cold = RefCache::default();
    if let Some(d) = first_diff("compteur d'usages", &counts(&w.index, &w.cache, &w.root), &counts(&fresh, &cold, &w.root)) {
        return Some(d);
    }
    if deep && let Some(d) = first_diff("usages", &searches(&w.index, &w.cache, &w.root, &HashMap::new()), &searches(&fresh, &RefCache::default(), &w.root, &HashMap::new())) {
        return Some(d);
    }
    w.sweep.step(&w.index, &w.root);
    // Les fichiers supprimés emportent leurs constats (`prune_vanished_diags`).
    w.sweep.diags.retain(|p, _| p.exists());
    let oracle = crate::inspect::fresh_sweep(&fresh, &w.root);
    if let Some(d) = first_diff("inspections", &show_diags(&w.sweep.diags, &w.root), &show_diags(&oracle, &w.root)) {
        return Some(d);
    }
    // Le fichier affiché, vérifié en direct : comme le balayage.
    if deep {
        for (rel, _) in w.index.files.iter().filter(|(p, _)| p.extension().is_some_and(|e| e == "php")) {
            let path = w.root.join(rel);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let live: HashMap<PathBuf, Vec<crate::editor::Diagnostic>> = [(path.clone(), crate::inspect::check_live(&w.index, &w.root, &path, &text))].into_iter().filter(|(_, d)| !d.is_empty()).collect();
            let swept: HashMap<PathBuf, Vec<crate::editor::Diagnostic>> = oracle.get(&path).map(|d| (path.clone(), d.clone())).into_iter().collect();
            if let Some(d) = first_diff("vérification en direct", &show_diags(&live, &w.root), &show_diags(&swept, &w.root)) {
                return Some(d);
            }
        }
    }
    None
}

/// Entre l'écriture et la réindexation (ou avec un onglet modifié `dirty`) : avec le même
/// index, le cache gardé donne les mêmes réponses qu'un cache vide.
fn check_window(w: &World, dirty: &HashMap<PathBuf, String>, deep: bool) -> Option<String> {
    if dirty.is_empty() && let Some(d) = first_diff("compteur d'usages (avant réindexation)", &counts(&w.index, &w.cache, &w.root), &counts(&w.index, &RefCache::default(), &w.root)) {
        return Some(d);
    }
    if deep || !dirty.is_empty() {
        return first_diff("usages (avant réindexation)", &searches(&w.index, &w.cache, &w.root, dirty), &searches(&w.index, &RefCache::default(), &w.root, dirty));
    }
    None
}

// ---------------------------------------------------------------- exécution

static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Joue la suite sur un projet neuf ; rend l'étape fautive et l'écart.
fn run(start: &Model, steps: &[Step], deep: bool) -> Option<(usize, String)> {
    let n = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("tenet-torture-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let out = run_in(&root, start, steps, deep);
    let _ = std::fs::remove_dir_all(&root);
    out
}

fn run_in(root: &Path, start: &Model, steps: &[Step], deep: bool) -> Option<(usize, String)> {
    let mut model = start.clone();
    let mut history = Vec::new();
    let clock = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let index = Arc::new(ProjectIndex::default());
    let mut w = World { root: root.to_path_buf(), index, cache: RefCache::default(), sweep: Default::default(), clock };
    let all: Vec<String> = model.files.keys().cloned().collect();
    w.write(&model, &all);
    w.index = Arc::new(crate::project::build(root, &settings()));
    if let Some(d) = check_settled(&mut w, deep) {
        return Some((0, d));
    }
    for (i, step) in steps.iter().enumerate() {
        let Some(touched) = apply(&mut model, &mut history, &step.op) else { continue };
        let fail = |d: String| Some((i + 1, d));
        match step.how {
            How::Dirty if touched.len() == 1 && model.files.contains_key(&touched[0]) => {
                let rel = &touched[0];
                let dirty: HashMap<PathBuf, String> = [(PathBuf::from(rel), render(rel, &model.files[rel]))].into();
                if let Some(d) = check_window(&w, &dirty, deep) {
                    return fail(d);
                }
                w.write(&model, &touched);
                w.reindex(&touched);
            }
            How::External => {
                w.write(&model, &touched);
                if let Some(d) = check_window(&w, &HashMap::new(), deep) {
                    return fail(d);
                }
                w.refresh();
            }
            _ => {
                w.write(&model, &touched);
                if let Some(d) = check_window(&w, &HashMap::new(), deep) {
                    return fail(d);
                }
                w.reindex(&touched);
            }
        }
        if let Some(d) = check_settled(&mut w, deep) {
            return fail(d);
        }
    }
    None
}

/// Retire chaque étape tant que l'écart demeure : la plus courte suite qui le montre encore.
fn shrink(start: &Model, mut steps: Vec<Step>, deep: bool) -> (Vec<Step>, String) {
    let (at, mut why) = run(start, &steps, deep).expect("écart");
    steps.truncate(at);
    let mut i = 0;
    while i < steps.len() {
        let mut fewer = steps.clone();
        fewer.remove(i);
        match run(start, &fewer, deep) {
            Some((at, d)) => {
                fewer.truncate(at);
                steps = fewer;
                why = d;
            }
            None => i += 1,
        }
    }
    (steps, why)
}

fn seed_run(seed: u64, n_steps: usize, deep: bool) -> Result<(), String> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let start = start_model(&mut r);
    let mut model = start.clone();
    let mut history = Vec::new();
    let mut steps = Vec::new();
    for _ in 0..n_steps {
        let s = rand_step(&mut r, &model);
        if apply(&mut model, &mut history, &s.op).is_some() {
            steps.push(s);
        }
    }
    if run(&start, &steps, deep).is_none() {
        return Ok(());
    }
    let (steps, why) = shrink(&start, steps, deep);
    let mut msg = format!("graine {seed} : écart après {} étape(s)\n{why}\n\nProjet de départ :\n", steps.len());
    for (p, f) in &start.files {
        msg.push_str(&format!("--- {p}\n{}", render(p, f)));
    }
    msg.push_str("\nÉtapes :\n");
    for (i, s) in steps.iter().enumerate() {
        msg.push_str(&format!("{:>3}. {:?} {:?}\n", i + 1, s.how, s.op));
    }
    Err(msg)
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Quelques graines, peu d'étapes : dans `cargo test`.
#[test]
fn torture_short() {
    for seed in 1..=6 {
        if let Err(msg) = seed_run(seed, 30, seed % 2 == 0) {
            panic!("{msg}");
        }
    }
}

/// Beaucoup de graines, beaucoup d'étapes, toutes les vérifications à chaque étape.
#[test]
#[ignore]
fn torture_long() {
    if let Ok(seed) = std::env::var("TENET_TORTURE_SEED") {
        let seed: u64 = seed.parse().expect("graine");
        if let Err(msg) = seed_run(seed, env_num("TENET_TORTURE_STEPS", 120) as usize, true) {
            panic!("{msg}");
        }
        return;
    }
    let seeds = env_num("TENET_TORTURE_SEEDS", 100);
    let steps = env_num("TENET_TORTURE_STEPS", 120) as usize;
    let failures: Vec<String> = (1..=seeds).filter_map(|s| seed_run(1000 + s, steps, true).err()).collect();
    if !failures.is_empty() {
        panic!("{} graine(s) sur {seeds} en écart ; la première :\n{}", failures.len(), failures[0]);
    }
}
