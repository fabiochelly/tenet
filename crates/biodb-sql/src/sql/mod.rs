//! SQL text: lexing, statements, completion and safety, all without a server.

pub mod classify;
pub mod complete;
pub mod insert_pairs;
pub mod lint;
pub mod lexer;
pub mod paging;
pub mod split;
pub mod words;
