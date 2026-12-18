//! Les commandes propres au tableau dans la palette de Tenet (Ctrl-Maj-A) : elles remplacent
//! l'ancien menu de l'onglet. Présentes seulement quand un tableau est l'onglet actif, grisées
//! quand elles ne s'appliquent pas à lui tel qu'il est. Les commandes communes (enregistrer,
//! rechercher, aller à la ligne, annuler, rétablir) sont celles de Tenet, avec leurs
//! raccourcis de la carte des touches : elles ne sont pas répétées ici.

use crate::i18n::t;
use crate::icons::Icon;
use crate::sheet::tab::Tab;
use crate::sheet::tools;
use std::sync::OnceLock;

/// Une commande du tableau : l'indice d'une commande d'outil (`tools::commands`), ou les
/// raccourcis de la grille.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Id {
    Tool(usize),
    Shortcuts,
}

/// Une ligne de la palette.
pub struct Entry {
    pub id: Id,
    /// Le libellé dans la langue de l'interface, et en français (toujours trouvable).
    pub label: &'static str,
    pub fr: &'static str,
    /// Le groupe : « Tableau · Lignes », « Tableau · Colonnes »…
    pub group: &'static str,
    /// Le raccourci, écrit comme ceux de Tenet (« Ctrl-E »).
    pub keys: &'static str,
    pub icon: Icon,
    pub enabled: bool,
}

/// Les commandes d'outil qui font double emploi avec celles de Tenet : laissées à Tenet.
const COMMON: &[&str] = &["Find & replace"];

/// Les raccourcis des commandes d'outil, écrits comme ceux de Tenet, faits une fois.
fn keys_of(k: usize) -> &'static str {
    static KEYS: OnceLock<Vec<&'static str>> = OnceLock::new();
    let all = KEYS.get_or_init(|| tools::commands().iter().map(|c| c.keys.map_or("", |k| &*Box::leak(crate::sheet::chrome::keys_label_fr(k).into_boxed_str()))).collect());
    all.get(k).copied().unwrap_or("")
}

/// Le groupe d'une commande d'outil, dans la langue de l'interface.
fn group_of(g: &'static str) -> &'static str {
    match g {
        "Columns" => t("Tableau · Colonnes"),
        "Rows" => t("Tableau · Lignes"),
        "View" => t("Tableau · Affichage"),
        "Save" => t("Tableau · Enregistrer"),
        "Edit" => t("Tableau · Édition"),
        _ => t("Tableau · Transformer"),
    }
}

/// Les commandes du tableau `tab`, dans l'ordre de l'ancien menu (rien de proportionnel au
/// fichier : chaque `enabled` regarde l'état de l'onglet).
pub fn entries(tab: &Tab) -> Vec<Entry> {
    let mut v: Vec<Entry> = tools::commands()
        .iter()
        .enumerate()
        .filter(|(_, c)| !COMMON.contains(&c.name))
        .map(|(k, c)| Entry {
            id: Id::Tool(k),
            label: tools::label(c.name),
            fr: tools::names::NAMES.iter().find(|n| n.0 == c.name).map_or(c.name, |n| n.1),
            group: group_of(c.group),
            keys: keys_of(k),
            icon: crate::sheet::chrome::command_icon(c.name).unwrap_or(Icon::Command),
            enabled: (c.enabled)(tab),
        })
        .collect();
    v.push(Entry { id: Id::Shortcuts, label: t("Raccourcis clavier du tableau"), fr: "Raccourcis clavier du tableau", group: t("Tableau · Aide"), keys: "F1", icon: Icon::Keyboard, enabled: true });
    v
}

/// Lance la commande `id` sur le tableau.
pub fn run(s: &mut crate::sheet::Sheet, id: Id, ctx: &egui::Context) {
    match id {
        Id::Tool(k) => {
            if let Some(c) = tools::commands().get(k).filter(|c| (c.enabled)(&s.tab)) {
                s.run_command(c.run, ctx);
            }
        }
        Id::Shortcuts => s.command(crate::sheet::app::Command::Shortcuts, ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque commande d'outil (sauf les communes) est dans la palette, avec son libellé et son
    /// groupe traduits ; ses touches écrites comme celles de Tenet.
    #[test]
    fn every_tool_command_is_listed() {
        let tab = Tab::blank();
        let e = entries(&tab);
        assert_eq!(e.len(), tools::commands().len() - COMMON.len() + 1);
        assert!(e.iter().all(|x| !x.label.is_empty() && x.group.starts_with(t("Tableau"))));
        let fill = e.iter().find(|x| x.fr == "Remplir d'après un exemple").expect("Ctrl-E");
        assert_eq!(fill.keys, "Ctrl-E");
        // Un onglet sans tableau : les commandes qui en demandent un sont grisées.
        assert!(!fill.enabled);
        assert!(e.iter().any(|x| x.id == Id::Shortcuts && x.enabled));
    }
}
