//! SQL text without a server (lexing, statements, completion, lint) and the catalog the
//! completion reads. No network, no runtime: the database module and Tenet both build on it.

pub mod catalog;
pub mod sql;
