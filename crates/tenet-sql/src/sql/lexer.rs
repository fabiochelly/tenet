//! A MySQL / MariaDB lexer: one pass over the bytes, no allocation per token. It feeds the
//! highlighting, the completion and the statement splitter, so it never fails: an unclosed
//! string or comment runs to the end of the text, as the server would read it.

use super::words;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Space,
    /// `-- …`, `# …` and `/* … */`.
    Comment,
    /// `'…'` and `"…"` (MySQL reads double quotes as strings unless ANSI_QUOTES).
    String,
    /// `` `…` ``.
    QuotedIdent,
    Number,
    Keyword,
    /// A data type: INT, VARCHAR, DATETIME…
    Type,
    /// A known function, or any name directly followed by `(`.
    Function,
    Ident,
    /// `@user` and `@@system` variables.
    Variable,
    /// `?` and `:name`.
    Placeholder,
    Operator,
    /// `,` `;` `(` `)` `.`
    Punct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.start..self.end]
    }

    pub fn is_word(&self) -> bool {
        matches!(self.kind, Kind::Keyword | Kind::Type | Kind::Function | Kind::Ident)
    }

    pub fn is_trivia(&self) -> bool {
        matches!(self.kind, Kind::Space | Kind::Comment)
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn is_ident_part(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// The end of a quoted run opened at `start` by `quote`: backslash escapes (strings only) and
/// doubled quotes are inside it. Unclosed: the end of the text.
fn quoted_end(bytes: &[u8], start: usize, quote: u8, backslash: bool) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if backslash && b == b'\\' {
            i += 2;
            continue;
        }
        if b == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// Calls `emit` for every token in order, trivia included. Ranges cover the whole text.
pub fn scan(source: &str, mut emit: impl FnMut(Token)) {
    let bytes = source.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        let b = bytes[i];
        let start = i;
        let kind;
        if b.is_ascii_whitespace() {
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            kind = Kind::Space;
        } else if b == b'#' || (b == b'-' && bytes.get(i + 1) == Some(&b'-') && bytes.get(i + 2).is_none_or(|c| c.is_ascii_whitespace())) {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            kind = Kind::Comment;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(n);
            kind = Kind::Comment;
        } else if b == b'\'' || b == b'"' {
            i = quoted_end(bytes, i, b, true);
            kind = Kind::String;
        } else if b == b'`' {
            i = quoted_end(bytes, i, b'`', false);
            kind = Kind::QuotedIdent;
        } else if b.is_ascii_digit() || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) && !prev_is_name(bytes, i)) {
            if b == b'0' && matches!(bytes.get(i + 1), Some(b'x' | b'X' | b'b' | b'B')) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit) {
                i += 2;
                while i < n && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                if i < n && matches!(bytes[i], b'e' | b'E') {
                    let mut j = i + 1;
                    if j < n && matches!(bytes[j], b'+' | b'-') {
                        j += 1;
                    }
                    if j < n && bytes[j].is_ascii_digit() {
                        i = j;
                        while i < n && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
            }
            // `1abc` is a name in MySQL.
            if i < n && is_ident_start(bytes[i]) && !bytes[start..i].contains(&b'.') {
                while i < n && is_ident_part(bytes[i]) {
                    i += 1;
                }
                kind = Kind::Ident;
            } else {
                kind = Kind::Number;
            }
        } else if (b == b'x' || b == b'X' || b == b'b' || b == b'B' || b == b'N' || b == b'n') && bytes.get(i + 1) == Some(&b'\'') {
            i = quoted_end(bytes, i + 1, b'\'', true);
            kind = Kind::String;
        } else if is_ident_start(b) {
            while i < n && is_ident_part(bytes[i]) {
                i += 1;
            }
            kind = classify_word(source, start, i);
        } else if b == b'@' {
            i += 1;
            if i < n && bytes[i] == b'@' {
                i += 1;
            }
            if i < n && matches!(bytes[i], b'\'' | b'"' | b'`') {
                i = quoted_end(bytes, i, bytes[i], bytes[i] != b'`');
            } else {
                while i < n && (is_ident_part(bytes[i]) || bytes[i] == b'.') {
                    i += 1;
                }
            }
            kind = Kind::Variable;
        } else if b == b'?' {
            i += 1;
            kind = Kind::Placeholder;
        } else if b == b':' && bytes.get(i + 1).is_some_and(|c| is_ident_start(*c)) && !prev_is_name(bytes, i) {
            i += 1;
            while i < n && is_ident_part(bytes[i]) {
                i += 1;
            }
            kind = Kind::Placeholder;
        } else if matches!(b, b',' | b';' | b'(' | b')' | b'.') {
            i += 1;
            kind = Kind::Punct;
        } else {
            // Operators, longest first: <=> << >> <= >= <> != := || && -> ->>
            let two = bytes.get(i..i + 2).unwrap_or(&[]);
            let three = bytes.get(i..i + 3).unwrap_or(&[]);
            i += if three == b"<=>" || three == b"->>" {
                3
            } else if matches!(two, b"<<" | b">>" | b"<=" | b">=" | b"<>" | b"!=" | b":=" | b"||" | b"&&" | b"->") {
                2
            } else {
                // One char, whole UTF-8 sequence if it is not ASCII.
                source[i..].chars().next().map_or(1, char::len_utf8)
            };
            kind = Kind::Operator;
        }
        emit(Token { kind, start, end: i });
    }
}

/// Whether the byte before `i` ends a name: `t.5` is not a number, `a:b` not a placeholder.
fn prev_is_name(bytes: &[u8], i: usize) -> bool {
    i > 0 && (is_ident_part(bytes[i - 1]) || bytes[i - 1] == b'`')
}

fn classify_word(source: &str, start: usize, end: usize) -> Kind {
    let word = &source[start..end];
    // A name followed by `(` is a call, whatever it is (COUNT, my_func, but not IN or VALUES).
    let next = source.as_bytes()[end..].iter().find(|b| !b.is_ascii_whitespace());
    let called = next == Some(&b'(');
    if words::is_type(word) {
        return Kind::Type;
    }
    if words::is_keyword(word) {
        if called && words::is_function(word) && !words::is_clause_keyword(word) {
            return Kind::Function;
        }
        return Kind::Keyword;
    }
    if called {
        return Kind::Function;
    }
    Kind::Ident
}

pub fn tokens(source: &str) -> Vec<Token> {
    let mut out = Vec::with_capacity(source.len() / 4);
    scan(source, |t| out.push(t));
    out
}

/// The tokens without spaces and comments.
pub fn significant(source: &str) -> Vec<Token> {
    let mut out = Vec::with_capacity(source.len() / 6);
    scan(source, |t| {
        if !t.is_trivia() {
            out.push(t)
        }
    });
    out
}

/// A name as written, without its backticks: `` `a``b` `` → ``a`b``.
pub fn unquote(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() >= 2 && text.starts_with('`') && text.ends_with('`') {
        let inner = &text[1..text.len() - 1];
        if inner.contains("``") {
            return inner.replace("``", "`").into();
        }
        return inner.into();
    }
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<(Kind, &str)> {
        significant(s).into_iter().map(|t| (t.kind, t.text(s))).collect()
    }

    #[test]
    fn basic_select() {
        let k = kinds("SELECT `id`, name, COUNT(*) FROM t WHERE x = 'it''s' -- c\n AND y >= 1.5e3");
        assert_eq!(k[0], (Kind::Keyword, "SELECT"));
        assert_eq!(k[1], (Kind::QuotedIdent, "`id`"));
        assert_eq!(k[3], (Kind::Ident, "name"));
        assert_eq!(k[5], (Kind::Function, "COUNT"));
        assert!(k.contains(&(Kind::String, "'it''s'")));
        assert!(k.contains(&(Kind::Number, "1.5e3")));
        assert!(k.contains(&(Kind::Operator, ">=")));
    }

    #[test]
    fn comments_and_escapes() {
        let s = "/* a ; b */ SELECT 'a\\'b;' # end\n;";
        let k = kinds(s);
        assert_eq!(k[0], (Kind::Keyword, "SELECT"));
        assert_eq!(k[1], (Kind::String, "'a\\'b;'"));
        assert_eq!(k[2], (Kind::Punct, ";"));
        // `--` must be followed by a space to start a comment.
        assert_eq!(kinds("1--2").len(), 4);
    }

    #[test]
    fn unclosed_runs_to_end() {
        let s = "SELECT 'abc";
        assert_eq!(kinds(s)[1], (Kind::String, "'abc"));
        let s = "SELECT /* abc";
        assert_eq!(kinds(s).len(), 1);
    }

    #[test]
    fn qualified_and_types() {
        let k = kinds("CREATE TABLE db.t (id INT UNSIGNED, d DATETIME(3), v VARCHAR(10))");
        assert!(k.contains(&(Kind::Type, "INT")));
        assert!(k.contains(&(Kind::Type, "DATETIME")));
        assert!(k.contains(&(Kind::Ident, "db")));
        assert!(k.contains(&(Kind::Punct, ".")));
        let k = kinds("SELECT t.5x, @a, @@sql_mode, x'ff', 0x1F, ?");
        assert!(k.contains(&(Kind::Variable, "@@sql_mode")));
        assert!(k.contains(&(Kind::String, "x'ff'")));
        assert!(k.contains(&(Kind::Number, "0x1F")));
        assert!(k.contains(&(Kind::Placeholder, "?")));
    }

    #[test]
    fn utf8_safe() {
        let s = "SELECT 'été', nom_é FROM café ≤ 3";
        let toks = tokens(s);
        let total: usize = toks.iter().map(|t| t.end - t.start).sum();
        assert_eq!(total, s.len());
        assert!(kinds(s).contains(&(Kind::Ident, "café")));
    }

    #[test]
    fn unquote_backticks() {
        assert_eq!(unquote("`a``b`"), "a`b");
        assert_eq!(unquote("name"), "name");
    }
}
