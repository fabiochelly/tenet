//! Cœur de tenet : le texte (ropey), les sélections multiples, l'historique et la syntaxe
//! (Tree-sitter incrémental). Aucune dépendance graphique : tout se teste et se mesure sans fenêtre.

pub mod align;
pub mod arraykeys;
pub mod beliefs;
#[cfg(test)]
mod deep_torture;
pub mod diff;
pub mod constdecl;
pub mod dirscan;
pub mod encoding;
pub mod docs;
pub mod emmet;
pub mod document;
pub mod flat;
pub mod fold;
pub mod hierarchy;
pub mod generate;
pub mod history;
pub mod htmltpl;
pub mod http;
pub mod ignore_rules;
pub mod imports;
pub mod inject;
pub mod index;
pub mod index_cache;
pub mod language;
pub mod locals;
pub mod outline;
pub mod phpcheck;
pub mod phpflow;
pub mod phppath;
pub mod phplogic;
pub mod apiknow;
pub mod phpsec;
pub mod phptypes;
pub mod quickinfo;
pub mod selection;
pub mod intentions;
pub mod refactor;
pub mod signature;
pub mod strmanip;
pub mod templates;
pub mod simple;
pub mod sticky;
pub mod syntax;
pub mod todo;
pub mod typeinfer;
pub mod usages;
pub mod window;
pub mod wrap;

pub use document::Document;
pub use language::Language;
pub use ropey::{Rope, RopeSlice};
pub use tree_sitter;
pub use selection::Selection;
pub use syntax::Highlight;
