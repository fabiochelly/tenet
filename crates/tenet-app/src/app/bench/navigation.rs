//! Scénarios de navigation : recherche et remplacement dans le projet (des millions de
//! correspondances), sélecteurs de fichiers, de symboles et de fichiers récents, usages et
//! déclaration, explorateur (dossiers profonds, liens en boucle, fichiers illisibles), panneaux
//! latéraux (modifications git, structure, problèmes, TODO, hiérarchie), et un disque qui
//! change sous l'application (milliers de fichiers créés, renommés, supprimés ; fichier ouvert
//! supprimé, remplacé par du binaire, rendu illisible ; dossier du projet renommé, supprimé).
//!
//! Chaque scénario vérifie qu'il exerce bien ce qu'il dit (fenêtre ouverte, texte tapé arrivé
//! dans le champ, résultats présents) : un échec est noté dans le rapport (« vérification »).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers, pos2};

use super::corpus::Corpus;
use super::{Harness, Report, Scenario, play};
use crate::app::{Overlay, SideView, Tab};
use crate::commands::Cmd;

/// Note une vérification ratée : le scénario n'a pas exercé ce qu'il prétend.
fn check(h: &mut Harness, ok: bool, what: &str) {
    if !ok {
        h.report.unsettled.push(format!("vérification ratée : {what}"));
    }
}

/// Des images, comme un écran à 120 Hz, pendant `d` (les résultats arrivent pendant ce temps).
fn pump(h: &mut Harness, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
}

/// Le temps processeur de chaque fil de ce processus : (nom, tics d'horloge) (Linux).
fn thread_ticks() -> Vec<(String, u64)> {
    let Ok(rd) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let s = std::fs::read_to_string(e.path().join("stat")).ok()?;
            let (head, tail) = s.rsplit_once(')')?;
            let name = head.split_once('(')?.1.to_string();
            let f: Vec<&str> = tail.split_whitespace().collect();
            Some((format!("{name}#{}", e.file_name().to_string_lossy()), f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?))
        })
        .collect()
}

/// L'application calmée ne doit plus rien faire : sans aucune image, ses fils de fond finissent
/// leur travail (analyse du projet au lancement : quelques secondes) puis ne tournent plus.
/// Mesuré par fenêtres de 2 s, pendant 30 s au plus : plus de 10 % d'un cœur jusqu'au bout est
/// noté, avec les fils qui tournent.
fn idle(h: &mut Harness, label: &str) {
    h.act(label);
    h.settle(Duration::from_secs(20));
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let a = thread_ticks();
        std::thread::sleep(Duration::from_secs(2));
        let b = thread_ticks();
        // 100 tics par seconde : 2 s = 200 tics.
        let mut busy: Vec<(String, u64)> = b.iter().map(|(n, t)| (n.clone(), t - a.iter().find(|x| x.0 == *n).map_or(0, |x| x.1))).filter(|x| x.1 > 0).collect();
        busy.sort_by(|x, y| y.1.cmp(&x.1));
        let pct = busy.iter().map(|x| x.1).sum::<u64>() as f64 / 2.0;
        if pct <= 10.0 {
            return;
        }
        if Instant::now() >= until {
            let who: Vec<String> = busy.iter().take(6).map(|(n, t)| format!("{n} {} %", t / 2)).collect();
            h.report.unsettled.push(format!("{label} : {pct:.0} % de processeur au repos après 30 s ({})", who.join(", ")));
            return;
        }
    }
}

/// Des images jusqu'à ce que `cond` soit vraie (au plus `max`) ; puis jusqu'au calme. Le calme
/// seul ne suffit pas : une recherche en cours ne redemande une image que toutes les 50 ms.
fn wait_until(h: &mut Harness, max: Duration, what: &str, cond: impl Fn(&mut Harness) -> bool) {
    let until = Instant::now() + max;
    while !cond(h) && Instant::now() < until {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
    let ok = cond(h);
    check(h, ok, what);
    h.settle(Duration::from_secs(10));
}

/// La recherche de la fenêtre est finie (et a des résultats).
fn find_done(h: &mut Harness) -> bool {
    find_files(h).is_some_and(|f| f.done() && f.count() > 0)
}

/// Le temps, depuis la dernière touche, jusqu'au premier résultat affiché dans la fenêtre de
/// recherche, et jusqu'au dernier (noté dans le rapport).
fn latency(h: &mut Harness) {
    let t = Instant::now();
    let mut first = None;
    while t.elapsed() < Duration::from_secs(30) {
        h.frame(Vec::new());
        if first.is_none() && find_files(h).is_some_and(|f| f.current() && f.count() > 0) {
            first = Some(t.elapsed());
        }
        if find_files(h).is_none_or(|f| f.done()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let ms = |d: Option<Duration>| d.map_or("—".to_string(), |d| format!("{:.0} ms", d.as_secs_f64() * 1000.0));
    let n = find_files(h).map_or(0, |f| f.count());
    let note = format!("recherche : premier résultat affiché {} après la dernière touche, les {n} en {}", ms(first), ms(Some(t.elapsed())));
    h.report.notes.push(note);
}

/// Attend la fin de la recherche de l'onglet actif, lancée à `t` ; note le temps et le nombre
/// de résultats dans le rapport.
fn tab_latency(h: &mut Harness, t: Instant, what: &str) {
    while !tab_done(h) && t.elapsed() < Duration::from_secs(60) {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(2));
    }
    let ok = tab_done(h);
    check(h, ok, "usages trouvés");
    let note = format!("{what} : {} résultats en {:.0} ms", search_tab_count(h).unwrap_or(0), t.elapsed().as_secs_f64() * 1000.0);
    h.report.notes.push(note);
    h.settle(Duration::from_secs(10));
}

/// La recherche de l'onglet actif est finie.
fn tab_done(h: &mut Harness) -> bool {
    match h.app.tabs.get(h.app.active) {
        Some(Tab::Search(s)) => s.job.shared.lock().unwrap().done,
        _ => false,
    }
}

/// Attend l'index du projet (Ctrl-N, usages, hiérarchie en ont besoin).
fn wait_index(h: &mut Harness) {
    let until = Instant::now() + Duration::from_secs(60);
    while h.app.indexer.current().is_none() && Instant::now() < until {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(20));
    }
    let ok = h.app.indexer.current().is_some();
    check(h, ok, "index du projet prêt");
}

fn find_files(h: &mut Harness) -> Option<&mut crate::findfiles::FindFiles> {
    match &mut h.app.overlay {
        Overlay::FindFiles(f) => Some(f),
        _ => None,
    }
}

fn search_tab_count(h: &Harness) -> Option<usize> {
    match h.app.tabs.get(h.app.active) {
        Some(Tab::Search(s)) => Some(s.job.shared.lock().unwrap().items.len()),
        _ => None,
    }
}

fn open_at(h: &mut Harness, path: &Path, line: usize, col: usize) {
    let ctx = h.ctx.clone();
    h.app.open(&ctx, path, Some((line, col)));
    h.frame(Vec::new());
}

/// Ferme tous les onglets.
fn close_all(h: &mut Harness) {
    h.app.tabs.clear();
    h.app.active = 0;
    h.frame(Vec::new());
}

fn active_path(h: &Harness) -> Option<PathBuf> {
    match h.app.tabs.get(h.app.active) {
        Some(Tab::Editor(e)) => e.doc.path.clone(),
        _ => None,
    }
}

/// Rechercher dans le projet : la fenêtre, la frappe, l'affinage pendant l'arrivée des
/// résultats, l'annulation, l'ouverture d'un résultat, l'onglet de résultats.
fn find_in_project(h: &mut Harness, c: &Corpus) {
    h.act("ouvrir la recherche");
    h.cmd(Cmd::FindInProject);
    let ok = find_files(h).is_some();
    check(h, ok, "fenêtre de recherche ouverte");
    h.act("taper needle");
    h.text("needle");
    let typed = find_files(h).map(|f| f.q.text.clone());
    check(h, typed.as_deref() == Some("needle"), "« needle » tapé dans le champ");
    h.act("résultats au fil de l'eau");
    latency(h);
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    let n = find_files(h).map_or(0, |f| f.count());
    check(h, n > 1000, "des milliers de résultats");
    h.act("parcourir les résultats");
    h.keys(Key::ArrowDown, Modifiers::NONE, 40);
    h.keys(Key::PageDown, Modifiers::NONE, 30);
    h.keys(Key::PageUp, Modifiers::NONE, 10);
    // Affiner pendant que les résultats arrivent : chaque touche relance la recherche.
    h.act("affiner pendant la recherche");
    h.text(" 1");
    pump(h, Duration::from_millis(200));
    h.text("2");
    pump(h, Duration::from_millis(160));
    h.key(Key::Backspace, Modifiers::NONE);
    h.key(Key::Backspace, Modifiers::NONE);
    h.key(Key::Backspace, Modifiers::NONE);
    pump(h, Duration::from_millis(250));
    h.text("e");
    latency(h);
    h.settle(Duration::from_secs(20));
    let typed = find_files(h).map(|f| f.q.text.clone());
    check(h, typed.as_deref() == Some("needlee"), "texte affiné « needlee »");
    // Une recherche qui trouve tout (un caractère) : 20 000 résultats au plus, vite.
    h.act("tout trouver");
    h.keys(Key::Backspace, Modifiers::NONE, 7);
    h.text("e");
    pump(h, Duration::from_millis(400));
    // Annuler pendant la recherche.
    h.act("annuler la recherche");
    h.key(Key::Escape, Modifiers::NONE);
    let ok = find_files(h).is_none();
    check(h, ok, "fenêtre fermée par Échap");
    h.settle(Duration::from_secs(10));
    idle(h, "repos après annulation");

    // Ouvrir un résultat (Entrée) : le premier résultat, puis un loin dans la liste.
    h.act("rouvrir la recherche");
    h.cmd(Cmd::FindInProject);
    if let Some(f) = find_files(h) {
        f.q.text.clear();
    }
    h.text("needle");
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    h.act("valider");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    check(h, active_path(h).is_some(), "un résultat ouvert dans l'éditeur");
    close_all(h);
    h.act("rouvrir la recherche");
    h.cmd(Cmd::FindInProject);
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    h.act("descendre loin");
    h.keys(Key::PageDown, Modifiers::NONE, 60);
    h.act("valider loin");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    close_all(h);

    // Tout dans un onglet (Ctrl-Entrée), puis le parcourir.
    h.act("rouvrir la recherche");
    h.cmd(Cmd::FindInProject);
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    h.act("onglet de résultats");
    h.key(Key::Enter, Modifiers::COMMAND);
    wait_until(h, Duration::from_secs(30), "onglet fini", tab_done);
    let n = search_tab_count(h).unwrap_or(0);
    check(h, n > 1000, "onglet de résultats rempli");
    let p = h.editor_point();
    h.move_to(p);
    h.act("molette des résultats");
    h.wheel(-60);
    h.wheel(20);
    h.act("clavier des résultats");
    h.keys(Key::ArrowDown, Modifiers::NONE, 40);
    h.keys(Key::PageDown, Modifiers::NONE, 40);
    h.key(Key::End, Modifiers::COMMAND);
    h.key(Key::Home, Modifiers::COMMAND);
    h.keys(Key::PageDown, Modifiers::NONE, 5);
    h.act("ouvrir depuis l'onglet");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    // Une recherche dans les fichiers du corpus seulement (1 000 000 de correspondances dans
    // matches.txt, coupées à 2 000 lignes par fichier).
    let _ = c;
    close_all(h);
    idle(h, "repos final");
}

/// Remplacer dans le projet : aperçu du remplacement de 20 000 lignes, sans l'appliquer.
fn replace_in_project(h: &mut Harness) {
    h.act("ouvrir le remplacement");
    h.cmd(Cmd::ReplaceInProject);
    let ok = find_files(h).is_some_and(|f| f.replace.is_some());
    check(h, ok, "fenêtre de remplacement ouverte");
    if let Some(f) = find_files(h) {
        f.q.text.clear();
    }
    h.act("taper needle");
    h.text("needle");
    if let Some(f) = find_files(h) {
        f.replace = Some("aiguille $0".into());
    }
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    h.act("parcourir l'aperçu");
    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
    h.keys(Key::PageDown, Modifiers::NONE, 30);
    h.act("regex pendant la recherche");
    if let Some(f) = find_files(h) {
        f.q.regex = true;
        f.replace = Some("[$0]".into());
    }
    h.text("|e");
    wait_until(h, Duration::from_secs(30), "recherche finie", find_done);
    h.act("onglet de remplacement");
    h.key(Key::Enter, Modifiers::COMMAND);
    wait_until(h, Duration::from_secs(30), "onglet fini", tab_done);
    check(h, search_tab_count(h).is_some_and(|n| n > 1000), "onglet de remplacement rempli");
    let p = h.editor_point();
    h.move_to(p);
    h.act("molette de l'aperçu");
    h.wheel(-60);
    h.keys(Key::PageDown, Modifiers::NONE, 30);
    close_all(h);
    idle(h, "repos final");
}

/// Ctrl-Maj-N (fichiers), Ctrl-E (récents).
fn files_picker(h: &mut Harness, c: &Corpus) {
    h.act("ouvrir le sélecteur");
    h.cmd(Cmd::GotoFile);
    let open = matches!(h.app.overlay, Overlay::Files { .. });
    check(h, open, "sélecteur de fichiers ouvert");
    h.act("liste pendant le parcours");
    pump(h, Duration::from_millis(300));
    h.act("taper");
    h.text("file1");
    let ok = matches!(&h.app.overlay, Overlay::Files { query, .. } if query == "file1");
    check(h, ok, "« file1 » tapé dans le champ");
    h.settle(Duration::from_secs(10));
    let shown = match &h.app.overlay {
        Overlay::Files { cache, .. } => cache.2.len(),
        _ => 0,
    };
    check(h, shown > 0, "des fichiers trouvés");
    h.act("parcourir");
    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
    h.keys(Key::PageDown, Modifiers::NONE, 10);
    h.act("affiner");
    h.text("99");
    h.keys(Key::Backspace, Modifiers::NONE, 3);
    h.text("zzqqxx");
    h.keys(Key::Backspace, Modifiers::NONE, 11);
    h.text("p");
    h.act("ouvrir");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    check(h, active_path(h).is_some(), "fichier ouvert");
    // Des fichiers récents : quelques-uns ouverts (sans les cas extrêmes de l'éditeur, qui
    // ont leur propre scénario), dont des fichiers étranges.
    h.act("ouvrir des fichiers récents");
    for f in c.editor_files.iter().take(2) {
        h.open(f);
    }
    h.open(&c.root.join("weird/new\nline.txt"));
    h.settle(Duration::from_secs(10));
    h.act("récents");
    h.cmd(Cmd::RecentFiles);
    let ok = matches!(h.app.overlay, Overlay::Recent { .. });
    check(h, ok, "fichiers récents ouverts");
    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
    h.text("js");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    close_all(h);
    idle(h, "repos final");
}

/// Ctrl-N : symboles du projet (des dizaines de milliers).
fn symbols(h: &mut Harness) {
    wait_index(h);
    h.act("ouvrir les symboles");
    h.cmd(Cmd::GotoSymbol);
    let ok = matches!(h.app.overlay, Overlay::Symbols { .. });
    check(h, ok, "symboles ouverts");
    h.act("taper une lettre");
    h.text("m");
    h.act("taper");
    h.text("ethod12");
    let ok = matches!(&h.app.overlay, Overlay::Symbols { query, cache, .. } if query == "method12" && !cache.1.is_empty());
    check(h, ok, "« method12 » trouvé");
    h.keys(Key::ArrowDown, Modifiers::NONE, 20);
    h.keys(Key::PageDown, Modifiers::NONE, 10);
    h.act("effacer");
    h.keys(Key::Backspace, Modifiers::NONE, 8);
    h.act("taper file");
    h.text("fil");
    h.text("e1");
    h.act("ouvrir le symbole");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    check(h, active_path(h).is_some(), "symbole ouvert");
    close_all(h);
    // Membres du gros fichier (Ctrl-F12).
    idle(h, "repos final");
}

/// Alt-F7 sur une fonction et une méthode appelées 30 000 fois ; aller à la déclaration.
fn usages(h: &mut Harness, c: &Corpus) {
    wait_index(h);
    let helper = c.root.join("usages/Helper.php");
    h.act("ouvrir Helper.php");
    open_at(h, &helper, 2, 12);
    h.settle(Duration::from_secs(10));
    h.act("usages de la fonction");
    let t = Instant::now();
    h.cmd(Cmd::FindUsages);
    let tab = matches!(h.app.tabs.get(h.app.active), Some(Tab::Search(_)));
    check(h, tab, "onglet des usages de la fonction");
    tab_latency(h, t, "usages de shared_helper");
    check(h, search_tab_count(h).is_some_and(|n| n > 1000), "des milliers d'usages de shared_helper");
    let p = h.editor_point();
    h.move_to(p);
    h.act("parcourir les usages");
    h.wheel(-40);
    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
    h.keys(Key::PageDown, Modifiers::NONE, 30);
    h.act("ouvrir un usage");
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    close_all(h);
    h.act("usages de la méthode");
    open_at(h, &helper, 9, 21);
    h.settle(Duration::from_secs(10));
    let t = Instant::now();
    h.cmd(Cmd::FindUsages);
    tab_latency(h, t, "usages de Service::run");
    check(h, search_tab_count(h).is_some_and(|n| n > 1000), "des milliers d'usages de Service::run");
    h.act("usages de la classe");
    open_at(h, &helper, 7, 8);
    h.cmd(Cmd::FindUsages);
    wait_until(h, Duration::from_secs(60), "usages trouvés", tab_done);
    // Une autre recherche d'usages tout de suite après (la première est abandonnée).
    h.act("usages relancés");
    open_at(h, &helper, 2, 12);
    h.cmd(Cmd::FindUsages);
    h.frame(Vec::new());
    h.cmd(Cmd::FindUsages);
    wait_until(h, Duration::from_secs(60), "usages trouvés", tab_done);
    close_all(h);
    // Aller à la déclaration depuis un appelant.
    h.act("aller à la déclaration");
    open_at(h, &c.root.join("usages/u3/caller321.php"), 2, 9);
    h.settle(Duration::from_secs(10));
    h.cmd(Cmd::GotoDeclaration);
    h.settle(Duration::from_secs(10));
    let at = active_path(h);
    check(h, at.as_deref() == Some(helper.as_path()), "déclaration de shared_helper ouverte");
    h.act("aller à la déclaration (méthode)");
    open_at(h, &c.root.join("usages/u3/caller321.php"), 3, 28);
    h.cmd(Cmd::GotoDeclaration);
    h.settle(Duration::from_secs(10));
    // Usages d'une méthode du fichier énorme.
    h.act("usages dans Huge.php");
    open_at(h, &c.root.join("src/Huge.php"), 11, 22);
    h.settle(Duration::from_secs(15));
    h.cmd(Cmd::FindUsages);
    wait_until(h, Duration::from_secs(60), "usages trouvés", tab_done);
    close_all(h);
    idle(h, "repos final");
}

/// Les sélecteurs, image par image : structure d'un fichier de 4 000 méthodes (Ctrl-G), palette
/// des commandes, « aller à » de la palette (symbole d'un fichier, fichier parmi 20 000), fichiers
/// récents. Chacun ouvert sans rien taper (images de repos), parcouru, filtré.
fn pickers(h: &mut Harness, c: &Corpus) {
    // Un fichier de 4 000 méthodes d'une ligne (Huge.php, trop gros, n'a sa structure qu'à part).
    let many = c.root.join("src/Members.php");
    let body: String = (0..4000).map(|i| format!("    public function method{i}(): int {{ return {i}; }}\n")).collect();
    let _ = std::fs::write(&many, format!("<?php\nclass Members\n{{\n{body}}}\n"));
    h.act("ouvrir Members.php");
    h.open(&many);
    h.settle(Duration::from_secs(15));
    h.act("structure : ouvrir");
    h.cmd(Cmd::GotoMember);
    let ok = matches!(&h.app.overlay, Overlay::Members { items, .. } if items.len() > 4000);
    check(h, ok, "structure de Members.php ouverte");
    h.act("structure : images");
    pump(h, Duration::from_millis(300));
    h.act("structure : flèches");
    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
    h.act("structure : frappe");
    h.text("method12");
    h.act("structure : flèches filtrées");
    h.keys(Key::ArrowDown, Modifiers::NONE, 20);
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.act("palette : ouvrir");
    h.cmd(Cmd::Palette);
    check(h, matches!(h.app.overlay, Overlay::Palette { .. }), "palette ouverte");
    h.act("palette : images");
    pump(h, Duration::from_millis(300));
    h.act("palette : flèches");
    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
    h.act("palette : frappe");
    h.text("split");
    h.act("palette : flèches filtrées");
    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
    h.act("palette : effacer");
    h.keys(Key::Backspace, Modifiers::NONE, 5);
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.act("aller à : symbole");
    h.cmd(Cmd::Palette);
    h.text("Members@method12");
    h.settle(Duration::from_secs(10));
    h.act("aller à : symbole, flèches");
    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    h.act("aller à : fichier");
    h.cmd(Cmd::Palette);
    h.text("file1:");
    h.settle(Duration::from_secs(10));
    h.act("aller à : fichier, frappe");
    h.text("2");
    h.settle(Duration::from_secs(10));
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
    close_all(h);
    for f in c.editor_files.iter().take(6) {
        h.open(f);
    }
    h.settle(Duration::from_secs(15));
    close_all(h);
    h.act("récents : ouvrir");
    h.cmd(Cmd::RecentFiles);
    check(h, matches!(h.app.overlay, Overlay::Recent { .. }), "fichiers récents ouverts");
    h.act("récents : images");
    pump(h, Duration::from_millis(300));
    h.act("récents : flèches");
    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));
}

/// L'explorateur : dossier de 60 niveaux, 20 000 fichiers dépliés, liens, illisibles.
fn explorer(h: &mut Harness, c: &Corpus) {
    let root = c.root.clone();
    h.app.show_tree = true;
    h.app.side_view = SideView::Project;
    h.act("arbre");
    h.frame(Vec::new());
    h.app.tree.expanded.insert(root.clone());
    h.act("déplier 60 niveaux");
    let mut d = root.join("deep");
    h.app.tree.expanded.insert(d.clone());
    for i in 0..60 {
        d = d.join(format!("level{i}"));
        h.app.tree.expanded.insert(d.clone());
        h.frame(Vec::new());
    }
    h.settle(Duration::from_secs(5));
    let tree_x = 120.0;
    h.move_to(pos2(tree_x, 400.0));
    h.act("molette de l'arbre profond");
    h.wheel(-30);
    h.wheel(30);
    h.act("déplier 20 000 fichiers");
    h.app.tree.expanded.insert(root.join("many"));
    for i in 0..40 {
        h.app.tree.expanded.insert(root.join(format!("many/d{i}")));
        h.frame(Vec::new());
    }
    h.settle(Duration::from_secs(5));
    let mut rows = Vec::new();
    h.app.tree.flat(&root, &[], &mut rows);
    let rows = rows.len();
    check(h, rows > 20_000, "20 000 lignes dans l'arbre");
    h.act("molette de l'arbre de 20 000 lignes");
    h.wheel(-200);
    h.wheel(100);
    h.act("dossier étrange");
    h.app.tree.expanded.insert(root.join("weird"));
    h.app.tree.expanded.insert(root.join("weird/locked_dir"));
    h.app.tree.expanded.insert(root.join("weird/loop"));
    h.app.tree.expanded.insert(root.join("weird/many_link"));
    h.frame(Vec::new());
    h.settle(Duration::from_secs(5));
    // Cliquer sur les entrées étranges : ce que fait un clic, ouvrir.
    for name in ["loop", "dangling", "many_link", "locked.php", "locked_dir", "new\nline.txt", "back\\slash.txt", "espace et accents é ü ñ.php"] {
        h.act(&format!("ouvrir weird/{}", name.replace('\n', "\\n")));
        h.open(&root.join("weird").join(name));
        h.settle(Duration::from_secs(5));
    }
    close_all(h);
    h.act("relire les dossiers");
    h.app.tree.children.clear();
    h.frame(Vec::new());
    h.settle(Duration::from_secs(5));
    // Supprimer depuis l'explorateur (corbeille), créer des fichiers à côté.
    h.act("supprimer depuis l'explorateur");
    let scratch = root.join("scratch-explorer");
    let _ = std::fs::create_dir_all(&scratch);
    for i in 0..50 {
        let _ = std::fs::write(scratch.join(format!("f{i}.txt")), "x");
    }
    h.app.tree.expanded.insert(scratch.clone());
    h.app.tree.children.remove(&root);
    h.frame(Vec::new());
    let ctx = h.ctx.clone();
    h.open(&scratch.join("f0.txt"));
    let targets: Vec<PathBuf> = (0..50).map(|i| scratch.join(format!("f{i}.txt"))).collect();
    h.app.delete_files(&ctx, targets);
    h.frame(Vec::new());
    let ctx = h.ctx.clone();
    h.app.delete_files(&ctx, vec![scratch.clone()]);
    h.settle(Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&scratch);
    h.app.tree.expanded.clear();
    idle(h, "repos final");
}

/// Les panneaux latéraux.
fn side_panels(h: &mut Harness, c: &Corpus) {
    let root = c.root.clone();
    let p = pos2(120.0, 400.0);
    h.act("modifications git");
    h.cmd(Cmd::ShowChanges);
    check(h, h.app.show_tree && h.app.side_view == SideView::Changes, "vue des modifications");
    pump(h, Duration::from_millis(1500));
    h.settle(Duration::from_secs(15));
    h.move_to(p);
    h.act("molette des modifications");
    h.wheel(-200);
    h.wheel(50);
    // Les non suivis, dépliés.
    h.act("modifications dépliées");
    h.app.changes_collapsed.insert(PathBuf::from("\u{0}untracked-open"));
    h.frame(Vec::new());
    h.wheel(-200);
    h.act("diff de Huge.php");
    let ctx = h.ctx.clone();
    h.app.open_diff(&ctx, &root.join("src/Huge.php"));
    h.settle(Duration::from_secs(15));
    close_all(h);
    h.act("relire git");
    h.app.git_checked = Instant::now() - Duration::from_secs(10);
    pump(h, Duration::from_millis(500));
    h.settle(Duration::from_secs(10));

    h.act("ouvrir Huge.php");
    h.open(&root.join("src/Huge.php"));
    h.settle(Duration::from_secs(15));
    h.act("structure");
    h.cmd(Cmd::ShowStructure);
    check(h, h.app.side_view == SideView::Structure, "vue structure");
    h.settle(Duration::from_secs(10));
    h.move_to(p);
    h.act("molette de la structure");
    h.wheel(-200);
    h.act("membres (Ctrl-F12)");
    h.cmd(Cmd::GotoMember);
    h.text("method4");
    h.keys(Key::ArrowDown, Modifiers::NONE, 5);
    h.key(Key::Escape, Modifiers::NONE);
    h.act("problèmes");
    h.cmd(Cmd::ToggleProblems);
    h.app.show_tree = true;
    h.app.side_view = SideView::Problems;
    h.settle(Duration::from_secs(10));
    h.move_to(p);
    h.wheel(-100);
    h.act("TODO");
    h.cmd(Cmd::ShowTodo);
    check(h, h.app.side_view == SideView::Todo, "vue TODO");
    pump(h, Duration::from_millis(2500));
    h.settle(Duration::from_secs(20));
    h.move_to(p);
    h.act("molette des TODO");
    h.wheel(-300);
    h.wheel(100);
    h.act("hiérarchie des types");
    wait_index(h);
    open_at(h, &root.join("src/Huge.php"), 6, 8);
    h.cmd(Cmd::TypeHierarchy);
    h.settle(Duration::from_secs(10));
    h.act("hiérarchie des appels");
    open_at(h, &root.join("src/Huge.php"), 11, 22);
    h.cmd(Cmd::CallHierarchy);
    h.settle(Duration::from_secs(15));
    h.move_to(p);
    h.wheel(-50);
    close_all(h);
    h.cmd(Cmd::ToggleProblems);
    idle(h, "repos final");
}

/// Crée, modifie, renomme, supprime `n` fichiers sous `dir`.
fn churn_files(dir: &Path, n: usize) {
    let _ = std::fs::create_dir_all(dir);
    for i in 0..n {
        let _ = std::fs::write(dir.join(format!("c{i}.php")), format!("<?php\nfunction churn{i}() {{ return 'needle'; }}\n"));
    }
    for i in (0..n).step_by(3) {
        let _ = std::fs::write(dir.join(format!("c{i}.php")), format!("<?php\nclass Churn{i} {{}}\n"));
    }
    for i in (1..n).step_by(3) {
        let _ = std::fs::rename(dir.join(format!("c{i}.php")), dir.join(format!("r{i}.js")));
    }
    for i in (2..n).step_by(3) {
        let _ = std::fs::remove_file(dir.join(format!("c{i}.php")));
    }
}

/// Joue des images pendant qu'un fil change le disque.
fn while_running(h: &mut Harness, label: &str, work: impl FnOnce() + Send + 'static) {
    h.act(label);
    let t = std::thread::spawn(work);
    while !t.is_finished() {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
    let _ = t.join();
    h.settle(Duration::from_secs(20));
}

#[cfg(unix)]
fn chmod(p: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
fn chmod(_: &Path, _: u32) {}

/// Le disque change sous l'application.
fn disk_churn(h: &mut Harness, c: &Corpus) {
    let root = c.root.clone();
    let churn = root.join("churn");
    // Pendant une recherche dans le projet et avec l'arbre déplié sur le dossier.
    h.app.show_tree = true;
    h.app.side_view = SideView::Project;
    h.app.tree.expanded.insert(root.clone());
    h.app.tree.expanded.insert(churn.clone());
    h.act("recherche pendant les changements");
    h.cmd(Cmd::FindInProject);
    if let Some(f) = find_files(h) {
        f.q.text.clear();
    }
    h.text("needle");
    let dir = churn.clone();
    while_running(h, "5 000 fichiers créés, renommés, supprimés", move || churn_files(&dir, 5000));
    h.key(Key::Escape, Modifiers::NONE);
    h.act("réindexer");
    h.cmd(Cmd::Reindex);
    let dir = churn.clone();
    while_running(h, "changements pendant la réindexation", move || {
        let _ = std::fs::remove_dir_all(&dir);
        churn_files(&dir, 3000);
    });
    h.app.tree.children.clear();
    h.act("sélecteur de fichiers après les changements");
    h.cmd(Cmd::GotoFile);
    h.text("churn");
    h.settle(Duration::from_secs(10));
    h.key(Key::Escape, Modifiers::NONE);
    let dir = churn.clone();
    while_running(h, "dossier supprimé", move || {
        let _ = std::fs::remove_dir_all(&dir);
    });
    h.app.tree.children.clear();
    h.frame(Vec::new());

    // Un fichier ouvert : supprimé, recréé, remplacé par du binaire, illisible, un dossier.
    let f = root.join("churn-open.php");
    let _ = std::fs::write(&f, "<?php\nfunction ouvert() { return 1; }\n".repeat(200));
    h.act("ouvrir le fichier");
    h.open(&f);
    h.settle(Duration::from_secs(10));
    let g = f.clone();
    while_running(h, "fichier ouvert modifié", move || {
        let _ = std::fs::write(&g, "<?php\nfunction change() { return 2; }\n".repeat(300));
        std::thread::sleep(Duration::from_millis(1300));
    });
    let g = f.clone();
    while_running(h, "fichier ouvert supprimé", move || {
        let _ = std::fs::remove_file(&g);
        std::thread::sleep(Duration::from_millis(1300));
    });
    let g = f.clone();
    while_running(h, "fichier ouvert remplacé par du binaire", move || {
        let mut x: u64 = 0x1234_5678;
        let bytes: Vec<u8> = (0..3_000_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let _ = std::fs::write(&g, bytes);
        std::thread::sleep(Duration::from_millis(1300));
    });
    let g = f.clone();
    while_running(h, "fichier ouvert énorme", move || {
        let _ = std::fs::write(&g, "ligne needle\n".repeat(2_000_000));
        std::thread::sleep(Duration::from_millis(1300));
    });
    let g = f.clone();
    while_running(h, "fichier ouvert illisible", move || {
        let _ = std::fs::write(&g, "<?php\n// illisible\n");
        chmod(&g, 0o000);
        std::thread::sleep(Duration::from_millis(1300));
    });
    let g = f.clone();
    while_running(h, "fichier ouvert devenu dossier", move || {
        chmod(&g, 0o644);
        let _ = std::fs::remove_file(&g);
        let _ = std::fs::create_dir_all(g.join("dedans"));
        std::thread::sleep(Duration::from_millis(1300));
    });
    h.act("enregistrer par-dessus un dossier");
    if let Some(Tab::Editor(e)) = h.app.tabs.get_mut(h.app.active) {
        e.doc.type_text("x");
    }
    h.cmd(Cmd::Save);
    h.settle(Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&f);
    close_all(h);
    idle(h, "repos final");
}

/// Le dossier du projet lui-même renommé, puis supprimé, l'application ouverte dessus.
fn project_gone(h: &mut Harness, dir: &Path) {
    h.act("ouvrir un fichier");
    h.open(&dir.join("src/a.php"));
    h.app.show_tree = true;
    h.app.side_view = SideView::Project;
    h.app.tree.expanded.insert(dir.join("src"));
    h.settle(Duration::from_secs(10));
    let moved = dir.with_file_name("projet-renomme");
    let (a, b) = (dir.to_path_buf(), moved.clone());
    while_running(h, "projet renommé", move || {
        let _ = std::fs::rename(&a, &b);
        std::thread::sleep(Duration::from_millis(1500));
    });
    h.app.tree.children.clear();
    h.act("chercher dans un projet disparu");
    h.cmd(Cmd::FindInProject);
    h.text("x");
    h.settle(Duration::from_secs(5));
    h.key(Key::Escape, Modifiers::NONE);
    h.cmd(Cmd::GotoFile);
    h.text("a");
    h.settle(Duration::from_secs(5));
    h.key(Key::Escape, Modifiers::NONE);
    h.cmd(Cmd::ShowChanges);
    h.settle(Duration::from_secs(5));
    h.cmd(Cmd::ShowTodo);
    h.settle(Duration::from_secs(5));
    h.cmd(Cmd::Reindex);
    h.settle(Duration::from_secs(5));
    let b = moved.clone();
    while_running(h, "projet supprimé", move || {
        let _ = std::fs::remove_dir_all(&b);
        std::thread::sleep(Duration::from_millis(1500));
    });
    h.app.tree.children.clear();
    h.act("enregistrer dans un projet supprimé");
    if let Some(Tab::Editor(e)) = h.app.tabs.get_mut(h.app.active) {
        e.doc.type_text("x");
    }
    h.cmd(Cmd::Save);
    h.cmd(Cmd::ShowChanges);
    h.cmd(Cmd::FindInProject);
    h.text("y");
    h.settle(Duration::from_secs(5));
    h.key(Key::Escape, Modifiers::NONE);
    idle(h, "repos final");
    let _ = std::fs::remove_dir_all(&moved);
}

/// Un petit projet jetable, à côté du corpus.
fn small_project(c: &Corpus) -> PathBuf {
    let dir = c.root.with_file_name("projet-jetable");
    let _ = std::fs::remove_dir_all(&dir);
    for i in 0..200 {
        let p = dir.join(format!("src/f{i}.php"));
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, format!("<?php\nfunction f{i}() {{ return 'x'; }} // TODO {i}\n"));
    }
    let _ = std::fs::write(dir.join("src/a.php"), "<?php\nfunction a() { return 1; }\n");
    let _ = std::process::Command::new("git").args(["init", "-q"]).current_dir(&dir).output();
    dir
}

/// Rechercher dans un vrai projet (TENET_BENCH_PROJECT=dossier, une copie : l'application peut y
/// écrire) : la latence de chaque recherche tapée (TENET_BENCH_QUERY, des mots séparés par des
/// virgules, « function,load_clients » par défaut), une lettre toutes les 120 ms, trois fois.
fn real_project_search(h: &mut Harness) {
    let queries = std::env::var("TENET_BENCH_QUERY").unwrap_or_else(|_| "function,load_clients".into());
    h.act("ouvrir la recherche");
    h.cmd(Cmd::FindInProject);
    if let Some(f) = find_files(h) {
        f.q.text.clear();
    }
    for round in 0..3 {
        for query in queries.split(',') {
            h.act(&format!("taper {query}"));
            for (i, c) in query.chars().enumerate() {
                if i > 0 {
                    pump(h, Duration::from_millis(120));
                }
                h.text(&c.to_string());
            }
            latency(h);
            h.settle(Duration::from_secs(10));
            h.act(&format!("effacer {query} (tour {round})"));
            h.keys(Key::Backspace, Modifiers::NONE, query.chars().count());
            h.settle(Duration::from_secs(10));
        }
    }
    h.key(Key::Escape, Modifiers::NONE);
}

/// Le premier « motif » du fichier : (ligne, colonne) du nom qui le suit (0, 0 sinon).
fn first_after(path: &Path, motif: &str) -> (usize, usize) {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines().enumerate().find_map(|(l, line)| line.find(motif).map(|c| (l, line[..c + motif.len()].chars().count()))).unwrap_or((0, 0))
}

/// Taper `s` lettre par lettre, une toutes les 120 ms (des images entre les deux).
fn type_slowly(h: &mut Harness, s: &str) {
    for (i, c) in s.chars().enumerate() {
        if i > 0 {
            pump(h, Duration::from_millis(120));
        }
        h.text(&c.to_string());
    }
    pump(h, Duration::from_millis(300));
}

/// La navigation dans un vrai projet (TENET_BENCH_PROJECT, copié dans le dossier du banc), à
/// l'échelle d'un écran dense (TENET_BENCH_PPP, 2,14 par défaut) : Ctrl-Maj-N, Ctrl-N, la
/// palette et son « aller à », la recherche dans les fichiers et l'ouverture d'un résultat, les
/// usages (Alt-F7) d'une méthode et leur multibuffer, aller à la déclaration, la liste des
/// projets (TENET_BENCH_RECENT : de vrais projets récents, lus seulement). Le fichier ouvert :
/// TENET_BENCH_NAV_FILE (relatif au projet, classes/invoice.php par défaut).
fn real_navigation(h: &mut Harness, root: &Path) {
    let ppp: f32 = std::env::var("TENET_BENCH_PPP").ok().and_then(|v| v.parse().ok()).unwrap_or(2.142857);
    h.ctx.set_pixels_per_point(ppp);
    wait_index(h);
    let file = root.join(std::env::var("TENET_BENCH_NAV_FILE").unwrap_or_else(|_| "classes/invoice.php".into()));
    h.act("ouvrir le fichier");
    h.open(&file);
    h.settle(Duration::from_secs(15));
    h.settle(Duration::from_secs(15));

    // Deux tours : le premier, polices et caches froids ; le second, comme dans une session
    // qui dure.
    for round in 0..2 {
        let sfx = if round == 0 { "" } else { " (2)" };
        nav_round(h, &file, sfx);
    }
}

fn nav_round(h: &mut Harness, file: &Path, sfx: &str) {
    let file = file.to_path_buf();
    h.act(&format!("fichiers : ouvrir{sfx}"));
    h.cmd(Cmd::GotoFile);
    pump(h, Duration::from_millis(400));
    h.act(&format!("fichiers : taper{sfx}"));
    type_slowly(h, "invoice");
    h.act(&format!("fichiers : flèches{sfx}"));
    for _ in 0..10 {
        h.key(Key::ArrowDown, Modifiers::NONE);
    }
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));

    h.act(&format!("symboles : ouvrir{sfx}"));
    h.cmd(Cmd::GotoSymbol);
    pump(h, Duration::from_millis(400));
    h.act(&format!("symboles : taper{sfx}"));
    type_slowly(h, "get_bal");
    h.act(&format!("symboles : flèches{sfx}"));
    for _ in 0..10 {
        h.key(Key::ArrowDown, Modifiers::NONE);
    }
    h.act(&format!("symboles : choisir{sfx}"));
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    check(h, active_path(h).is_some(), "symbole ouvert");

    h.act(&format!("palette : ouvrir{sfx}"));
    h.cmd(Cmd::Palette);
    pump(h, Duration::from_millis(400));
    h.act(&format!("palette : taper{sfx}"));
    type_slowly(h, "split");
    h.act(&format!("palette : flèches{sfx}"));
    for _ in 0..10 {
        h.key(Key::ArrowDown, Modifiers::NONE);
    }
    h.act(&format!("palette : effacer{sfx}"));
    for _ in 0..5 {
        h.key(Key::Backspace, Modifiers::NONE);
        pump(h, Duration::from_millis(60));
    }
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));

    h.act(&format!("aller à : taper{sfx}"));
    h.cmd(Cmd::Palette);
    type_slowly(h, "client@get");
    h.act(&format!("aller à : flèches (aperçu){sfx}"));
    for _ in 0..8 {
        h.key(Key::ArrowDown, Modifiers::NONE);
        pump(h, Duration::from_millis(60));
    }
    h.key(Key::Escape, Modifiers::NONE);
    h.settle(Duration::from_secs(5));

    h.open(&file);
    h.settle(Duration::from_secs(5));
    h.act(&format!("recherche : ouvrir{sfx}"));
    h.cmd(Cmd::FindInProject);
    if let Some(f) = find_files(h) {
        f.q.text.clear();
    }
    pump(h, Duration::from_millis(300));
    h.act(&format!("recherche : taper{sfx}"));
    type_slowly(h, "get_balance");
    latency(h);
    h.settle(Duration::from_secs(10));
    h.act(&format!("recherche : flèches (aperçu){sfx}"));
    for _ in 0..10 {
        h.key(Key::ArrowDown, Modifiers::NONE);
        pump(h, Duration::from_millis(60));
    }
    h.act(&format!("recherche : ouvrir le résultat{sfx}"));
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));
    let closed = find_files(h).is_none();
    check(h, closed, "résultat ouvert");

    // Usages d'une méthode de la classe, puis leur multibuffer.
    let (l, c) = first_after(&file, "tools::");
    h.act(&format!("usages : lancer{sfx}"));
    open_at(h, &file, l, c + 1);
    h.settle(Duration::from_secs(5));
    let t = Instant::now();
    h.cmd(Cmd::FindUsages);
    tab_latency(h, t, "usages");
    h.act(&format!("usages : parcourir{sfx}"));
    let p = h.editor_point();
    h.move_to(p);
    h.wheel(-10);
    for _ in 0..15 {
        h.key(Key::ArrowDown, Modifiers::NONE);
    }
    h.act(&format!("usages : multibuffer{sfx}"));
    h.cmd(Cmd::OpenMultibuffer);
    pump(h, Duration::from_millis(600));
    h.settle(Duration::from_secs(10));
    h.act(&format!("multibuffer : molette{sfx}"));
    h.move_to(p);
    h.wheel(-30);
    h.wheel(10);
    h.act(&format!("usages : ouvrir{sfx}"));
    for _ in 0..h.app.tabs.len() {
        if matches!(h.app.tabs.get(h.app.active), Some(Tab::Search(_))) {
            break;
        }
        h.cmd(Cmd::NextTab);
    }
    h.key(Key::Enter, Modifiers::NONE);
    h.settle(Duration::from_secs(10));

    // Aller à la déclaration d'une méthode appelée par $this->.
    let (l, c) = first_after(&file, "$this->");
    h.act(&format!("déclaration{sfx}"));
    open_at(h, &file, l, c + 1);
    h.settle(Duration::from_secs(5));
    h.cmd(Cmd::GotoDeclaration);
    h.settle(Duration::from_secs(10));

    if let Ok(v) = std::env::var("TENET_BENCH_RECENT") {
        h.app.state.recent_projects = v.split(',').map(PathBuf::from).filter(|p| p.is_dir()).collect();
    }
    for k in 0..2 {
        h.act(&format!("{}{sfx}", if k == 0 { "projets : ouvrir (premier)" } else { "projets : ouvrir" }));
        h.cmd(Cmd::OpenProject);
        pump(h, Duration::from_millis(800));
        h.act(&format!("projets : taper{sfx}"));
        type_slowly(h, "te");
        h.keys(Key::ArrowDown, Modifiers::NONE, 3);
        h.key(Key::Escape, Modifiers::NONE);
        h.settle(Duration::from_secs(3));
    }
}

pub(super) fn scenarios() -> Vec<Scenario> {
    fn s(name: &'static str, run: fn(&Corpus) -> Report) -> Scenario {
        Scenario { name, run }
    }
    vec![
        s("nav_recherche", |c| play("nav_recherche", &c.root, None, |h| find_in_project(h, c))),
        s("nav_remplacer", |c| play("nav_remplacer", &c.root, None, replace_in_project)),
        s("nav_fichiers", |c| play("nav_fichiers", &c.root, None, |h| files_picker(h, c))),
        s("nav_symboles", |c| play("nav_symboles", &c.root, None, symbols)),
        s("nav_selecteurs", |c| play("nav_selecteurs", &c.root, None, |h| pickers(h, c))),
        s("nav_usages", |c| play("nav_usages", &c.root, None, |h| usages(h, c))),
        s("nav_explorateur", |c| play("nav_explorateur", &c.root, None, |h| explorer(h, c))),
        s("nav_panneaux", |c| play("nav_panneaux", &c.root, None, |h| side_panels(h, c))),
        s("nav_disque", |c| {
            // Des fichiers changent dès le lancement, pendant l'indexation.
            let dir = c.root.join("churn-start");
            let t = std::thread::spawn({
                let dir = dir.clone();
                move || {
                    std::thread::sleep(Duration::from_millis(30));
                    churn_files(&dir, 5000);
                }
            });
            let r = play("nav_disque", &c.root, None, |h| disk_churn(h, c));
            let _ = t.join();
            let _ = std::fs::remove_dir_all(&dir);
            r
        }),
        s("nav_recherche_reelle", |_| match std::env::var_os("TENET_BENCH_PROJECT") {
            Some(dir) => play("nav_recherche_reelle", Path::new(&dir), None, real_project_search),
            None => Report { name: "nav_recherche_reelle (TENET_BENCH_PROJECT absent)".into(), ..Default::default() },
        }),
        s("nav_reel", |c| match super::reel::copy_project(c) {
            Some(dir) => play("nav_reel", &dir, None, |h| real_navigation(h, &dir)),
            None => Report { name: "nav_reel (TENET_BENCH_PROJECT absent)".into(), ..Default::default() },
        }),
        s("nav_projet_disparu", |c| {
            let dir = small_project(c);
            play("nav_projet_disparu", &dir, None, |h| project_gone(h, &dir))
        }),
    ]
}
