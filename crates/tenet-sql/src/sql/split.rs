//! Statement boundaries, as the `mariadb` client finds them: the delimiter outside strings,
//! names and comments, and `DELIMITER xx` lines that change it. The scanner keeps its state
//! between calls, so a file of any size is split as it is read; the editor runs the same
//! scanner over its whole text.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Normal,
    /// Inside a quoted run: the quote byte.
    Quoted(u8),
    /// After a backslash in a string.
    Escaped(u8),
    LineComment,
    BlockComment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A statement without its delimiter, trimmed. Ranges are into the buffer given.
    Statement(Range<usize>),
    /// A `DELIMITER` line: the new delimiter, already in effect.
    Delimiter(String),
}

#[derive(Clone, Debug)]
pub struct Scanner {
    delimiter: Vec<u8>,
    state: State,
    /// Next byte to read.
    pos: usize,
    /// Where the current statement began.
    start: usize,
    /// Whether the statement holds anything but spaces and plain comments (a `/*! … */`
    /// comment counts: the server runs it).
    content: bool,
    /// The editor's way: an empty line also ends a statement (with the `;` delimiter only).
    blank_lines: bool,
    dialect: Dialect,
    /// SQLite: where the statement is in `CREATE [TEMP] TRIGGER … BEGIN … END`.
    trigger: Trigger,
    /// SQLite: the word being read (upper case, at most 16 bytes; longer ones are not keywords).
    word: Vec<u8>,
    word_long: bool,
}

/// Whose rules: MySQL/MariaDB (`\` escapes, `#` comments, `DELIMITER` lines, `/*! */`) or
/// SQLite (no escapes, `[names]`, `--` without a space, `;` inside a trigger's body).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dialect {
    #[default]
    Mysql,
    Sqlite,
}

/// The tokens of a statement as `sqlite3_complete` sees them: in a trigger, a `;` ends the
/// statement only right after `; END` (so `CASE … END;` inside the body does not).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Trigger {
    /// No word read yet.
    #[default]
    Start,
    /// After CREATE (and TEMP/TEMPORARY).
    Create,
    /// Inside a CREATE TRIGGER: whether the last token was `;`, and whether it was `; END`.
    Body { semi: bool, end: bool },
    /// Any other statement.
    Other,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

fn is_space(b: u8) -> bool {
    b.is_ascii_whitespace()
}

impl Scanner {
    pub fn new() -> Self {
        Self { delimiter: b";".to_vec(), state: State::Normal, pos: 0, start: 0, content: false, blank_lines: false, dialect: Dialect::Mysql, trigger: Trigger::Start, word: Vec::new(), word_long: false }
    }

    /// For SQLite files and scripts.
    pub fn sqlite() -> Self {
        Self { dialect: Dialect::Sqlite, ..Self::new() }
    }

    /// For SQLite text typed in the editor (empty lines end a statement, not in a trigger).
    pub fn sqlite_editor() -> Self {
        Self { dialect: Dialect::Sqlite, ..Self::for_editor() }
    }

    pub fn with_dialect(self, dialect: Dialect) -> Self {
        Self { dialect, ..self }
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// SQLite: the end of a word, or any other token (None), as `sqlite3_complete` reads them.
    fn token(&mut self, word: Option<&[u8]>) {
        let is = |w: &[u8]| word == Some(w);
        self.trigger = match self.trigger {
            Trigger::Start if is(b"CREATE") => Trigger::Create,
            Trigger::Start => Trigger::Other,
            Trigger::Create if is(b"TEMP") || is(b"TEMPORARY") => Trigger::Create,
            Trigger::Create if is(b"TRIGGER") => Trigger::Body { semi: false, end: false },
            Trigger::Create => Trigger::Other,
            Trigger::Body { semi, .. } => Trigger::Body { semi: false, end: semi && is(b"END") },
            Trigger::Other => Trigger::Other,
        };
    }

    /// SQLite: the word being read ends before byte `b` (or the statement ends).
    fn end_word(&mut self) {
        if self.word.is_empty() && !self.word_long {
            return;
        }
        let w = std::mem::take(&mut self.word);
        if self.word_long {
            self.word_long = false;
            self.token(None);
        } else {
            self.token(Some(&w));
        }
        self.word = w;
        self.word.clear();
    }

    fn end_statement(&mut self) {
        self.trigger = Trigger::Start;
        self.word.clear();
        self.word_long = false;
    }

    /// SQLite, at a `;`: inside a trigger's body it does not end the statement.
    fn semicolon_inside(&mut self) -> bool {
        match self.trigger {
            Trigger::Body { end: true, .. } => false,
            Trigger::Body { .. } => {
                self.trigger = Trigger::Body { semi: true, end: false };
                true
            }
            _ => false,
        }
    }

    /// For text typed in the editor: statements also end at an empty line, as in DataGrip.
    pub fn for_editor() -> Self {
        Self { blank_lines: true, ..Self::new() }
    }

    pub fn delimiter(&self) -> &[u8] {
        &self.delimiter
    }

    /// The bytes before `consumed()` are no longer needed: the caller may drop them and call
    /// `shift` with how many it dropped.
    pub fn consumed(&self) -> usize {
        self.start
    }

    pub fn shift(&mut self, dropped: usize) {
        self.pos -= dropped;
        self.start -= dropped;
    }

    /// The next event in `buf`, or None when more bytes are needed (or, at `eof`, when the
    /// text is done).
    pub fn next(&mut self, buf: &[u8], eof: bool) -> Option<Event> {
        let n = buf.len();
        while self.pos < n {
            let i = self.pos;
            let b = buf[i];
            match self.state {
                State::Quoted(q) => {
                    // Fast path: jump to the next byte that matters.
                    let rest = &buf[i..];
                    let sqlite = self.dialect == Dialect::Sqlite;
                    let close = if q == b'[' { b']' } else { q };
                    let stop = rest.iter().position(|&c| c == close || (c == b'\\' && q != b'`' && !sqlite));
                    match stop {
                        None => self.pos = n,
                        Some(k) => {
                            let at = i + k;
                            if q == b'[' {
                                // `[name]`: no doubling, no escape.
                                self.state = State::Normal;
                                self.pos = at + 1;
                            } else if buf[at] == b'\\' {
                                self.state = State::Escaped(q);
                                self.pos = at + 1;
                            } else if at + 1 >= n && !eof {
                                // A doubled quote may follow: wait for it.
                                self.pos = at;
                                return None;
                            } else if buf.get(at + 1) == Some(&q) {
                                self.pos = at + 2;
                            } else {
                                self.state = State::Normal;
                                self.pos = at + 1;
                            }
                        }
                    }
                }
                State::Escaped(q) => {
                    self.state = State::Quoted(q);
                    self.pos = i + 1;
                }
                State::LineComment => match buf[i..].iter().position(|&c| c == b'\n') {
                    None => self.pos = n,
                    Some(k) => {
                        self.state = State::Normal;
                        self.pos = i + k + 1;
                    }
                },
                State::BlockComment => match buf[i..].windows(2).position(|w| w == b"*/") {
                    None => {
                        // Keep the last byte: it may be the `*` of `*/`.
                        self.pos = n.saturating_sub(1).max(i);
                        if eof {
                            self.pos = n;
                        } else {
                            return None;
                        }
                    }
                    Some(k) => {
                        self.state = State::Normal;
                        self.pos = i + k + 2;
                    }
                },
                State::Normal => {
                    // Needs up to max(3, delimiter) bytes of look-ahead.
                    let need = self.delimiter.len().max(3);
                    if !eof && n - i < need {
                        return None;
                    }
                    let sqlite = self.dialect == Dialect::Sqlite;
                    if sqlite {
                        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80 {
                            if self.word.len() < 16 {
                                self.word.push(b.to_ascii_uppercase());
                            } else {
                                self.word_long = true;
                            }
                            self.content = true;
                            self.pos = i + 1;
                            continue;
                        }
                        self.end_word();
                    }
                    if !sqlite && !self.content && !is_space(b) && b != b'#' && !(b == b'-' && buf[i..].starts_with(b"--")) && !(b == b'/' && buf[i..].starts_with(b"/*")) {
                        // A DELIMITER line can only open a statement.
                        if b == b'D' || b == b'd' {
                            match self.delimiter_line(buf, i, eof) {
                                Some(Ok((line_end, new))) => {
                                    self.delimiter = new.as_bytes().to_vec();
                                    self.pos = line_end;
                                    self.start = line_end;
                                    return Some(Event::Delimiter(new));
                                }
                                Some(Err(())) => return None,
                                None => {}
                            }
                        }
                    }
                    if buf[i..].starts_with(&self.delimiter) {
                        if sqlite && self.semicolon_inside() {
                            self.pos = i + self.delimiter.len();
                            continue;
                        }
                        self.end_statement();
                        let end = i;
                        self.pos = i + self.delimiter.len();
                        let start = std::mem::replace(&mut self.start, self.pos);
                        let had = std::mem::replace(&mut self.content, false);
                        if had {
                            return Some(Event::Statement(trim(buf, start..end)));
                        }
                        continue;
                    }
                    // An empty line (only spaces before this newline) ends the statement.
                    if b == b'\n' && self.blank_lines && self.content && self.delimiter == b";" && !matches!(self.trigger, Trigger::Body { .. }) {
                        let line_start = buf[..i].iter().rposition(|&c| c == b'\n').map_or(0, |k| k + 1);
                        if line_start > self.start && buf[line_start..i].iter().all(|&c| c == b' ' || c == b'\t' || c == b'\r') {
                            self.end_statement();
                            let start = std::mem::replace(&mut self.start, i + 1);
                            self.content = false;
                            self.pos = i + 1;
                            return Some(Event::Statement(trim(buf, start..line_start)));
                        }
                    }
                    match b {
                        b'\'' | b'"' | b'`' => {
                            self.state = State::Quoted(b);
                            self.content = true;
                            if sqlite {
                                self.token(None);
                            }
                        }
                        b'[' if sqlite => {
                            self.state = State::Quoted(b);
                            self.content = true;
                            self.token(None);
                        }
                        b'#' if !sqlite => self.state = State::LineComment,
                        b'-' if buf[i..].starts_with(b"--") && (sqlite || buf.get(i + 2).is_none_or(|c| is_space(*c))) => self.state = State::LineComment,
                        b'/' if buf.get(i + 1) == Some(&b'*') => {
                            if !sqlite && (buf.get(i + 2) == Some(&b'!') || buf.get(i + 2) == Some(&b'M') && buf.get(i + 3) == Some(&b'!')) {
                                // Executable comment: part of the statement, scanned as code.
                                self.content = true;
                                self.pos = i + 3;
                                continue;
                            }
                            self.state = State::BlockComment;
                            self.pos = i + 2;
                            continue;
                        }
                        c if is_space(c) => {}
                        _ => {
                            self.content = true;
                            if sqlite {
                                self.token(None);
                            }
                        }
                    }
                    self.pos = i + 1;
                }
            }
        }
        if eof {
            self.end_statement();
            if self.content {
                let start = std::mem::replace(&mut self.start, n);
                self.content = false;
                return Some(Event::Statement(trim(buf, start..n)));
            }
            self.start = n;
        }
        None
    }

    /// At `i`, a `DELIMITER x` line? Some(Ok((end of line, x))), Some(Err) if the line is not
    /// complete yet, None if it is not one.
    fn delimiter_line(&self, buf: &[u8], i: usize, eof: bool) -> Option<Result<(usize, String), ()>> {
        const WORD: &[u8] = b"DELIMITER";
        let rest = &buf[i..];
        if rest.len() < WORD.len() + 1 {
            return if eof { None } else { Some(Err(())) };
        }
        if !rest[..WORD.len()].eq_ignore_ascii_case(WORD) || !matches!(rest[WORD.len()], b' ' | b'\t') {
            return None;
        }
        let line_end = match rest.iter().position(|&c| c == b'\n') {
            Some(k) => i + k + 1,
            None if eof => buf.len(),
            None => return Some(Err(())),
        };
        let arg = String::from_utf8_lossy(&buf[i + WORD.len()..line_end]).trim().to_string();
        let arg = arg.split_whitespace().next().unwrap_or("").to_string();
        if arg.is_empty() {
            return None;
        }
        Some(Ok((line_end, arg)))
    }
}

fn trim(buf: &[u8], r: Range<usize>) -> Range<usize> {
    let mut s = r.start;
    let mut e = r.end;
    while s < e && is_space(buf[s]) {
        s += 1;
    }
    while e > s && is_space(buf[e - 1]) {
        e -= 1;
    }
    s..e
}

/// Every statement of a whole text, ended by the delimiter only (files, scripts).
pub fn statements(text: &str) -> Vec<Range<usize>> {
    collect(text, Scanner::new())
}

/// Every statement of the editor's text: ended by the delimiter or by an empty line.
pub fn editor_statements(text: &str) -> Vec<Range<usize>> {
    collect(text, Scanner::for_editor())
}

/// Every statement of a SQLite text, ended by `;` only (a trigger's body kept whole).
pub fn sqlite_statements(text: &str) -> Vec<Range<usize>> {
    collect(text, Scanner::sqlite())
}

/// Every statement of the editor's text, for a SQLite connection.
pub fn sqlite_editor_statements(text: &str) -> Vec<Range<usize>> {
    collect(text, Scanner::sqlite_editor())
}

/// `statement_at` for a SQLite connection.
pub fn sqlite_statement_at(text: &str, cursor: usize) -> Option<Range<usize>> {
    statement_in(&sqlite_editor_statements(text), text, cursor)
}

fn collect(text: &str, mut scanner: Scanner) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    while let Some(event) = scanner.next(text.as_bytes(), true) {
        if let Event::Statement(r) = event {
            out.push(r);
        }
    }
    out
}

/// The statement the cursor is in or right after (`SELECT 1;|` runs `SELECT 1`). Between two
/// statements, on a blank line, the next one if the cursor is just before it, else none.
pub fn statement_at(text: &str, cursor: usize) -> Option<Range<usize>> {
    statement_in(&editor_statements(text), text, cursor)
}

/// `statement_at` among statements already found.
pub fn statement_in(all: &[Range<usize>], text: &str, cursor: usize) -> Option<Range<usize>> {
    // Inside, or touching the end (delimiter included up to the end of the line).
    let line_end = |r: &Range<usize>| text[r.end..].find('\n').map_or(text.len(), |k| r.end + k);
    all.iter()
        .find(|r| r.start <= cursor && cursor <= line_end(r))
        .or_else(|| {
            // On an empty line right before a statement: none; the one that starts on this line.
            let line_start = text[..cursor].rfind('\n').map_or(0, |k| k + 1);
            all.iter().find(|r| r.start >= line_start && r.start >= cursor && !text[cursor..r.start].contains('\n') && text[cursor..r.start].trim().is_empty())
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Vec<&str> {
        statements(s).into_iter().map(|r| &s[r]).collect()
    }

    #[test]
    fn splits_outside_quotes_and_comments() {
        let s = "SELECT 'a;b', `c;d`; -- x; y\nSELECT \"e\\\";\" /* ; */ ; ;  \n";
        assert_eq!(texts(s), vec!["SELECT 'a;b', `c;d`", "-- x; y\nSELECT \"e\\\";\" /* ; */"]);
    }

    #[test]
    fn delimiter_lines() {
        let s = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\nDELIMITER ;\nSELECT 2;";
        assert_eq!(texts(s), vec!["CREATE PROCEDURE p() BEGIN SELECT 1; END", "SELECT 2"]);
    }

    #[test]
    fn executable_comments_are_statements() {
        let s = "/*!40101 SET NAMES utf8mb4 */;\n/* plain */;\nSELECT 1";
        assert_eq!(texts(s), vec!["/*!40101 SET NAMES utf8mb4 */", "SELECT 1"]);
    }

    #[test]
    fn streaming_matches_whole() {
        let s = "INSERT INTO t VALUES ('it''s;', 'a\\\\'), (2,'/*');\nDELIMITER //\nSELECT 1; SELECT 2//\ndelimiter ;\n# c\nSELECT 'x' -- ;\n;SELECT 3";
        let whole = texts(s);
        for chunk in 1..12 {
            let mut buf: Vec<u8> = Vec::new();
            let mut sc = Scanner::new();
            let mut got = Vec::new();
            let bytes = s.as_bytes();
            let mut fed = 0;
            loop {
                let eof = fed >= bytes.len();
                match sc.next(&buf, eof) {
                    Some(Event::Statement(r)) => got.push(String::from_utf8(buf[r].to_vec()).unwrap()),
                    Some(Event::Delimiter(_)) => {}
                    None if eof => break,
                    None => {
                        let drop = sc.consumed();
                        buf.drain(..drop);
                        sc.shift(drop);
                        let next = (fed + chunk).min(bytes.len());
                        buf.extend_from_slice(&bytes[fed..next]);
                        fed = next;
                    }
                }
            }
            assert_eq!(got, whole, "chunk {chunk}");
        }
    }

    #[test]
    fn empty_line_ends_a_statement_in_the_editor() {
        let s = "SELECT 1\nFROM t\n\nSELECT 2\n  \nSELECT 3; SELECT 4";
        let got: Vec<&str> = editor_statements(s).into_iter().map(|r| &s[r]).collect();
        assert_eq!(got, ["SELECT 1\nFROM t", "SELECT 2", "SELECT 3", "SELECT 4"]);
        // Not inside a string or a comment, not for files, not with another delimiter.
        let s = "SELECT 'a\n\nb'\n/* x\n\ny */ FROM t";
        assert_eq!(editor_statements(s).len(), 1);
        assert_eq!(statements("SELECT 1\n\nFROM t").len(), 1);
        let s = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN\n\nSELECT 1;\nEND$$\nDELIMITER ;\n";
        assert_eq!(editor_statements(s).len(), 1);
        // After a line comment.
        let s = "SELECT 1 -- c\n\nSELECT 2";
        assert_eq!(editor_statements(s).len(), 2);
        // Leading empty lines do not make empty statements.
        let s = "\n\n\nSELECT 1\n\n\n";
        assert_eq!(editor_statements(s).len(), 1);
    }

    #[test]
    fn statement_under_cursor() {
        let s = "SELECT 1;\n\nSELECT 2\nFROM t;\nSELECT 3";
        assert_eq!(&s[statement_at(s, 3).unwrap()], "SELECT 1");
        assert_eq!(&s[statement_at(s, 9).unwrap()], "SELECT 1");
        assert_eq!(&s[statement_at(s, 15).unwrap()], "SELECT 2\nFROM t");
        assert_eq!(&s[statement_at(s, s.len()).unwrap()], "SELECT 3");
        assert_eq!(statement_at(s, 10), None);
    }

    fn sqlite_texts(s: &str) -> Vec<&str> {
        sqlite_statements(s).into_iter().map(|r| &s[r]).collect()
    }

    #[test]
    fn sqlite_trigger_body_is_one_statement() {
        let trig = "CREATE TEMP TRIGGER IF NOT EXISTS t_ai AFTER INSERT ON t\nBEGIN\n  UPDATE u SET n = CASE WHEN new.a > 0 THEN 1 ELSE 0 END;\n  INSERT INTO log VALUES ('end;', [x;y]);\nEND";
        let s = format!("CREATE TABLE t(a);\n{trig};\nSELECT 1;");
        assert_eq!(sqlite_texts(&s), vec!["CREATE TABLE t(a)", trig, "SELECT 1"]);
        // In the editor, an empty line inside the body does not end it.
        let e = "CREATE TRIGGER x BEFORE DELETE ON t BEGIN\n\nSELECT 1;\n\nEND;\n\nSELECT 2";
        let got: Vec<&str> = sqlite_editor_statements(e).into_iter().map(|r| &e[r]).collect();
        assert_eq!(got, ["CREATE TRIGGER x BEFORE DELETE ON t BEGIN\n\nSELECT 1;\n\nEND", "SELECT 2"]);
        // `end` as a column name after a `;`? Only inside a body; elsewhere `;` always ends.
        assert_eq!(sqlite_texts("SELECT 1 AS \"end\"; SELECT 2"), vec!["SELECT 1 AS \"end\"", "SELECT 2"]);
        // MySQL is unchanged: the body is cut at its `;` without DELIMITER.
        assert_eq!(statements("CREATE TRIGGER x BEFORE DELETE ON t FOR EACH ROW BEGIN SET @a=1; END;").len(), 2);
    }

    #[test]
    fn sqlite_quotes_and_comments() {
        // No backslash escape, `[names]`, `--` without a space, no `#` comment, no `/*!`.
        let s = "SELECT 'a\\'; SELECT [b;c]; SELECT 1--x;\nSELECT 2 # 3; /*! hidden */;";
        assert_eq!(sqlite_texts(s), vec!["SELECT 'a\\'", "SELECT [b;c]", "SELECT 1--x;\nSELECT 2 # 3"]);
        // DELIMITER is just a word.
        assert_eq!(sqlite_texts("DELIMITER $$\nSELECT 1;").len(), 1);
    }

    #[test]
    fn sqlite_streaming_matches_whole() {
        let s = "CREATE TRIGGER tr AFTER UPDATE ON t BEGIN UPDATE t SET b = CASE x WHEN 1 THEN 'a''b;' END; DELETE FROM u; END;\n-- c;\nSELECT [x]]; SELECT 'q';";
        let whole = sqlite_texts(s);
        assert_eq!(whole.len(), 3);
        for chunk in 1..12 {
            let mut buf: Vec<u8> = Vec::new();
            let mut sc = Scanner::sqlite();
            let mut got = Vec::new();
            let bytes = s.as_bytes();
            let mut fed = 0;
            loop {
                let eof = fed >= bytes.len();
                match sc.next(&buf, eof) {
                    Some(Event::Statement(r)) => got.push(String::from_utf8(buf[r].to_vec()).unwrap()),
                    Some(Event::Delimiter(_)) => {}
                    None if eof => break,
                    None => {
                        let drop = sc.consumed();
                        buf.drain(..drop);
                        sc.shift(drop);
                        let next = (fed + chunk).min(bytes.len());
                        buf.extend_from_slice(&bytes[fed..next]);
                        fed = next;
                    }
                }
            }
            assert_eq!(got, whole, "chunk {chunk}");
        }
    }
}
