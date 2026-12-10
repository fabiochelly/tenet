//! Exports of a result set: CSV, JSON, SQL INSERT, Markdown, TSV (clipboard) and XLSX.
//! Text formats write to any `io::Write` (or a String); XLSX goes to a file or a buffer.
//! A `View` picks the rows and columns to export (all by default), in the order given.

use std::io::{self, Write};
use std::path::Path;

use crate::db::{Cells, ColumnInfo};

/// What to export: columns and cells of a result, optionally a subset of rows and columns.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub columns: &'a [ColumnInfo],
    pub cells: &'a Cells,
    /// Rows to export, in this order; None = all.
    pub rows: Option<&'a [usize]>,
    /// Columns to export, in this order; None = all.
    pub cols: Option<&'a [usize]>,
}

impl<'a> View<'a> {
    pub fn new(columns: &'a [ColumnInfo], cells: &'a Cells) -> Self {
        Self { columns, cells, rows: None, cols: None }
    }

    pub fn with_rows(mut self, rows: &'a [usize]) -> Self {
        self.rows = Some(rows);
        self
    }

    pub fn with_cols(mut self, cols: &'a [usize]) -> Self {
        self.cols = Some(cols);
        self
    }

    fn col_indexes(&self) -> Vec<usize> {
        match self.cols {
            Some(c) => c.iter().copied().filter(|&i| i < self.columns.len()).collect(),
            None => (0..self.columns.len()).collect(),
        }
    }

    fn row_indexes(&self) -> Box<dyn Iterator<Item = usize> + 'a> {
        let n = self.cells.rows();
        match self.rows {
            Some(r) => Box::new(r.iter().copied().filter(move |&i| i < n)),
            None => Box::new(0..n),
        }
    }

    pub fn row_count(&self) -> usize {
        match self.rows {
            Some(r) => r.iter().filter(|&&i| i < self.cells.rows()).count(),
            None => self.cells.rows(),
        }
    }

    fn get(&self, row: usize, col: usize) -> Option<&'a str> {
        self.cells.get(row, col)
    }
}

/// The export formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    SqlInsert,
    Markdown,
    Tsv,
    Xlsx,
}

impl Format {
    pub const ALL: [Format; 6] = [Format::Csv, Format::Json, Format::SqlInsert, Format::Markdown, Format::Tsv, Format::Xlsx];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Json => "JSON",
            Format::SqlInsert => "SQL (INSERT)",
            Format::Markdown => "Markdown",
            Format::Tsv => "TSV (presse-papiers)",
            Format::Xlsx => "Excel (XLSX)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::SqlInsert => "sql",
            Format::Markdown => "md",
            Format::Tsv => "tsv",
            Format::Xlsx => "xlsx",
        }
    }

    pub fn is_binary(self) -> bool {
        self == Format::Xlsx
    }
}

/// Options of every format; each reads only the fields it needs.
#[derive(Clone, Debug)]
pub struct Options {
    /// CSV separator: `;`, `,` or `\t`.
    pub separator: char,
    /// Header row (CSV, TSV).
    pub header: bool,
    /// UTF-8 BOM first, for Excel (CSV).
    pub bom: bool,
    /// Text of a NULL in CSV and TSV (empty by default; an empty string is then written `""` in CSV).
    pub null_text: String,
    /// Table of the INSERTs; `schema.table` is quoted part by part.
    pub table: String,
    /// Rows per INSERT statement.
    pub batch: usize,
    /// Name of the XLSX sheet.
    pub sheet: String,
}

impl Default for Options {
    fn default() -> Self {
        Self { separator: ';', header: true, bom: false, null_text: String::new(), table: "export".into(), batch: 100, sheet: "Résultat".into() }
    }
}

/// Writes a text format to `w`. XLSX is refused here: see `save` or `xlsx_bytes`.
pub fn write(w: &mut dyn Write, view: &View, format: Format, opts: &Options) -> io::Result<()> {
    match format {
        Format::Csv => write_csv(w, view, opts),
        Format::Json => write_json(w, view),
        Format::SqlInsert => write_sql(w, view, &opts.table, opts.batch),
        Format::Markdown => write_markdown(w, view),
        Format::Tsv => write_tsv(w, view, opts.header, &opts.null_text),
        Format::Xlsx => Err(io::Error::other("le format XLSX ne s'écrit pas en texte")),
    }
}

/// A text format as a String (XLSX gives an error).
pub fn to_string(view: &View, format: Format, opts: &Options) -> io::Result<String> {
    let mut buf = Vec::new();
    write(&mut buf, view, format, opts)?;
    String::from_utf8(buf).map_err(io::Error::other)
}

/// Writes any format to a file.
pub fn save(path: &Path, view: &View, format: Format, opts: &Options) -> Result<(), String> {
    let fail = |e: &dyn std::fmt::Display| format!("{} : {e}", path.display());
    if format == Format::Xlsx {
        let bytes = xlsx_bytes(view, &opts.sheet)?;
        return std::fs::write(path, bytes).map_err(|e| fail(&e));
    }
    let file = std::fs::File::create(path).map_err(|e| fail(&e))?;
    let mut w = io::BufWriter::with_capacity(1 << 16, file);
    write(&mut w, view, format, opts).map_err(|e| fail(&e))?;
    w.flush().map_err(|e| fail(&e))
}

// ---------------------------------------------------------------- CSV / TSV

fn csv_field(w: &mut dyn Write, s: &str, sep: char, force_quote: bool) -> io::Result<()> {
    let needs = force_quote || s.contains(sep) || s.contains(['"', '\n', '\r']);
    if needs {
        w.write_all(b"\"")?;
        w.write_all(s.replace('"', "\"\"").as_bytes())?;
        w.write_all(b"\"")
    } else {
        w.write_all(s.as_bytes())
    }
}

/// CSV after RFC 4180: CRLF line ends, fields quoted when needed, `"` doubled.
/// A NULL is `null_text` unquoted; an empty string, when `null_text` is empty, is `""`.
pub fn write_csv(w: &mut dyn Write, view: &View, opts: &Options) -> io::Result<()> {
    let sep = opts.separator;
    let mut sep_buf = [0u8; 4];
    let sep_bytes = sep.encode_utf8(&mut sep_buf).as_bytes().to_vec();
    let cols = view.col_indexes();
    if opts.bom {
        w.write_all("\u{feff}".as_bytes())?;
    }
    if opts.header {
        for (k, &c) in cols.iter().enumerate() {
            if k > 0 {
                w.write_all(&sep_bytes)?;
            }
            csv_field(w, &view.columns[c].name, sep, false)?;
        }
        w.write_all(b"\r\n")?;
    }
    for r in view.row_indexes() {
        for (k, &c) in cols.iter().enumerate() {
            if k > 0 {
                w.write_all(&sep_bytes)?;
            }
            match view.get(r, c) {
                None => w.write_all(opts.null_text.as_bytes())?,
                Some(s) => csv_field(w, s, sep, s.is_empty() && opts.null_text.is_empty())?,
            }
        }
        w.write_all(b"\r\n")?;
    }
    Ok(())
}

/// Tab-separated text for the clipboard, as spreadsheets paste it: `\n` line ends, a cell with
/// a tab, a line break or a `"` quoted the CSV way.
pub fn write_tsv(w: &mut dyn Write, view: &View, header: bool, null_text: &str) -> io::Result<()> {
    let cols = view.col_indexes();
    let mut first_line = true;
    let mut line = |w: &mut dyn Write, cells: &mut dyn Iterator<Item = Option<&str>>| -> io::Result<()> {
        if !first_line {
            w.write_all(b"\n")?;
        }
        first_line = false;
        for (k, cell) in cells.enumerate() {
            if k > 0 {
                w.write_all(b"\t")?;
            }
            match cell {
                None => w.write_all(null_text.as_bytes())?,
                Some(s) => csv_field(w, s, '\t', false)?,
            }
        }
        Ok(())
    };
    if header {
        line(w, &mut cols.iter().map(|&c| Some(view.columns[c].name.as_str())))?;
    }
    for r in view.row_indexes() {
        line(w, &mut cols.iter().map(|&c| view.get(r, c)))?;
    }
    Ok(())
}

/// TSV of a view, for the clipboard (header included when asked, NULL as empty).
pub fn to_tsv(view: &View, header: bool) -> String {
    let mut buf = Vec::new();
    let _ = write_tsv(&mut buf, view, header, "");
    String::from_utf8(buf).unwrap_or_default()
}

// ---------------------------------------------------------------- JSON

/// A JSON number as the grammar has it (so "12.50" stays 12.50, "0x1F" or "NaN" do not pass).
pub(crate) fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// A number written as SQL and JSON accept it (no hex, no NaN).
pub fn is_number_literal(s: &str) -> bool {
    is_json_number(s)
}

fn json_string(w: &mut dyn Write, s: &str) -> io::Result<()> {
    serde_json::to_writer(&mut *w, s).map_err(io::Error::other)
}

/// Keys of the objects: duplicated column names get `_2`, `_3`…
fn unique_names(view: &View, cols: &[usize]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    cols.iter()
        .map(|&c| {
            let base = &view.columns[c].name;
            let mut name = base.clone();
            let mut n = 2;
            while !seen.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            name
        })
        .collect()
}

/// An array of objects, one per line. NULL is null; numeric columns give numbers, JSON columns
/// their value.
pub fn write_json(w: &mut dyn Write, view: &View) -> io::Result<()> {
    let cols = view.col_indexes();
    let names = unique_names(view, &cols);
    w.write_all(b"[")?;
    let mut first = true;
    for r in view.row_indexes() {
        w.write_all(if first { b"\n  {" } else { b",\n  {" })?;
        first = false;
        for (k, &c) in cols.iter().enumerate() {
            if k > 0 {
                w.write_all(b", ")?;
            }
            json_string(w, &names[k])?;
            w.write_all(b": ")?;
            let col = &view.columns[c];
            match view.get(r, c) {
                None => w.write_all(b"null")?,
                Some(s) if col.numeric && is_json_number(s) => w.write_all(s.as_bytes())?,
                Some(s) if col.type_name == "json" && serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok() => w.write_all(s.trim().as_bytes())?,
                Some(s) => json_string(w, s)?,
            }
        }
        w.write_all(b"}")?;
    }
    w.write_all(if first { b"]\n" } else { b"\n]\n" })
}

// ---------------------------------------------------------------- SQL

/// An identifier between backquotes, inner backquotes doubled.
pub fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// `schema.table` or `table`, each part quoted; a name already in backquotes is kept as given.
fn quote_table(table: &str) -> String {
    let t = table.trim();
    if t.starts_with('`') {
        return t.to_string();
    }
    match t.split_once('.') {
        Some((schema, name)) if !schema.is_empty() && !name.is_empty() => format!("{}.{}", quote_ident(schema), quote_ident(name)),
        _ => quote_ident(t),
    }
}

/// A string literal the way mysqldump writes it.
pub fn quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn sql_value(col: &ColumnInfo, cell: Option<&str>) -> String {
    match cell {
        None => "NULL".into(),
        Some(s) if col.numeric && is_json_number(s) => s.to_string(),
        // Binary cells come as 0x… hex; a cut one (…) is not a valid literal any more.
        Some(s) if col.binary && s.len() > 2 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit()) => s.to_string(),
        Some(s) => quote_string(s),
    }
}

/// INSERTs of `batch` rows each (at least 1), columns named.
pub fn write_sql(w: &mut dyn Write, view: &View, table: &str, batch: usize) -> io::Result<()> {
    let cols = view.col_indexes();
    let batch = batch.max(1);
    let head = format!(
        "INSERT INTO {} ({}) VALUES",
        quote_table(table),
        cols.iter().map(|&c| quote_ident(&view.columns[c].name)).collect::<Vec<_>>().join(", ")
    );
    let mut in_batch = 0usize;
    for r in view.row_indexes() {
        if in_batch == 0 {
            w.write_all(head.as_bytes())?;
            w.write_all(b"\n(")?;
        } else {
            w.write_all(b",\n(")?;
        }
        for (k, &c) in cols.iter().enumerate() {
            if k > 0 {
                w.write_all(b", ")?;
            }
            w.write_all(sql_value(&view.columns[c], view.get(r, c)).as_bytes())?;
        }
        w.write_all(b")")?;
        in_batch += 1;
        if in_batch == batch {
            w.write_all(b";\n")?;
            in_batch = 0;
        }
    }
    if in_batch > 0 {
        w.write_all(b";\n")?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Markdown

fn md_cell(s: &str) -> String {
    s.replace('\\', "\\\\").replace('|', "\\|").replace("\r\n", "<br>").replace(['\n', '\r'], "<br>")
}

/// A GitHub table: numeric columns right-aligned, `|` escaped, line breaks as `<br>`, NULL as `NULL`.
pub fn write_markdown(w: &mut dyn Write, view: &View) -> io::Result<()> {
    let cols = view.col_indexes();
    if cols.is_empty() {
        return Ok(());
    }
    let mut line = String::from("|");
    for &c in &cols {
        line.push(' ');
        line.push_str(&md_cell(&view.columns[c].name));
        line.push_str(" |");
    }
    line.push_str("\n|");
    for &c in &cols {
        line.push_str(if view.columns[c].numeric { " ---: |" } else { " --- |" });
    }
    line.push('\n');
    w.write_all(line.as_bytes())?;
    for r in view.row_indexes() {
        line.clear();
        line.push('|');
        for &c in &cols {
            line.push(' ');
            match view.get(r, c) {
                None => line.push_str("NULL"),
                Some(s) => line.push_str(&md_cell(s)),
            }
            line.push_str(" |");
        }
        line.push('\n');
        w.write_all(line.as_bytes())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- XLSX

/// Most rows of a sheet, header included.
pub const XLSX_MAX_ROWS: usize = 1_048_576;
const XLSX_MAX_TEXT: usize = 32_767;
const XLSX_MAX_WIDTH: f64 = 60.0;

/// A number Excel holds exactly: at most 15 significant digits.
fn xlsx_number(s: &str) -> Option<f64> {
    if !is_json_number(s) {
        return None;
    }
    let mantissa = s.split(['e', 'E']).next().unwrap_or(s);
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).skip_while(|&b| b == b'0').count();
    if digits > 15 {
        return None;
    }
    s.parse::<f64>().ok().filter(|f| f.is_finite())
}

fn cut_text(s: &str) -> &str {
    if s.chars().count() <= XLSX_MAX_TEXT {
        return s;
    }
    let end = s.char_indices().nth(XLSX_MAX_TEXT).map_or(s.len(), |(i, _)| i);
    &s[..end]
}

/// The workbook as bytes: header bold and frozen, numbers as numbers, widths fitted to the text.
pub fn xlsx_bytes(view: &View, sheet: &str) -> Result<Vec<u8>, String> {
    use rust_xlsxwriter::{Format as XFormat, Workbook};
    let cols = view.col_indexes();
    if view.row_count() + 1 > XLSX_MAX_ROWS {
        return Err(format!("trop de lignes pour Excel : {} (au plus {})", view.row_count(), XLSX_MAX_ROWS - 1));
    }
    if cols.len() > 16_384 {
        return Err("trop de colonnes pour Excel (au plus 16 384)".into());
    }
    let mut book = Workbook::new();
    let ws = book.add_worksheet();
    // Sheet names: 31 characters, none of []:*?/\ .
    let name: String = sheet.chars().filter(|c| !"[]:*?/\\".contains(*c)).take(31).collect();
    let name = if name.trim().is_empty() { "Résultat".to_string() } else { name };
    ws.set_name(&name).map_err(|e| e.to_string())?;
    let bold = XFormat::new().set_bold();
    let mut widths: Vec<usize> = Vec::with_capacity(cols.len());
    for (k, &c) in cols.iter().enumerate() {
        let n = &view.columns[c].name;
        ws.write_string_with_format(0, k as u16, n, &bold).map_err(|e| e.to_string())?;
        widths.push(n.chars().count() + 2);
    }
    for (i, r) in view.row_indexes().enumerate() {
        let row = (i + 1) as u32;
        for (k, &c) in cols.iter().enumerate() {
            let col = &view.columns[c];
            let Some(s) = view.get(r, c) else { continue };
            let res = match col.numeric.then(|| xlsx_number(s)).flatten() {
                Some(f) => ws.write_number(row, k as u16, f),
                None => ws.write_string(row, k as u16, cut_text(s)),
            };
            res.map_err(|e| e.to_string())?;
            // The longest line of the cell, sampled on the first rows for speed.
            if i < 2000 {
                let len = s.lines().map(|l| l.chars().count()).max().unwrap_or(0);
                widths[k] = widths[k].max(len);
            }
        }
    }
    for (k, w) in widths.iter().enumerate() {
        ws.set_column_width(k as u16, (*w as f64 * 1.1 + 1.0).min(XLSX_MAX_WIDTH)).map_err(|e| e.to_string())?;
    }
    ws.set_freeze_panes(1, 0).map_err(|e| e.to_string())?;
    book.save_to_buffer().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- Streaming

/// Writes a result that arrives in chunks (a query run again without LIMIT): the same output
/// as one `write` of all the rows. XLSX keeps the rows and writes at `finish`.
pub struct Stream {
    format: Format,
    opts: Options,
    columns: Vec<ColumnInfo>,
    cols: Option<Vec<usize>>,
    rows: u64,
    /// XLSX: every row, until `finish`.
    kept: Option<Cells>,
}

impl Stream {
    pub fn new(format: Format, opts: Options, columns: Vec<ColumnInfo>, cols: Option<Vec<usize>>) -> Self {
        let kept = (format == Format::Xlsx).then(|| Cells::new(columns.len()));
        Self { format, opts, columns, cols, rows: 0, kept }
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Writes the beginning (CSV header, `[`…): before the first chunk.
    pub fn begin(&mut self, w: &mut dyn Write) -> io::Result<()> {
        if self.format == Format::Json {
            w.write_all(b"[")?;
        }
        Ok(())
    }

    pub fn chunk(&mut self, w: &mut dyn Write, cells: Cells) -> io::Result<()> {
        if cells.rows() == 0 {
            return Ok(());
        }
        let first = self.rows == 0;
        self.rows += cells.rows() as u64;
        if let Some(kept) = &mut self.kept {
            if kept.rows() + cells.rows() + 1 > XLSX_MAX_ROWS {
                return Err(io::Error::other(format!("trop de lignes pour Excel (au plus {})", XLSX_MAX_ROWS - 1)));
            }
            kept.extend(cells);
            return Ok(());
        }
        let mut view = View::new(&self.columns, &cells);
        if let Some(c) = &self.cols {
            view = view.with_cols(c);
        }
        match self.format {
            Format::Csv => {
                let mut o = self.opts.clone();
                o.header &= first;
                o.bom &= first;
                write_csv(w, &view, &o)
            }
            Format::Tsv => {
                if !first {
                    w.write_all(b"\n")?;
                }
                write_tsv(w, &view, self.opts.header && first, &self.opts.null_text)
            }
            Format::Json => {
                let mut buf = Vec::new();
                write_json(&mut buf, &view)?;
                // "[\n  {…},\n  {…}\n]\n": the objects alone.
                let inner = &buf[1..buf.len() - 3];
                if !first {
                    w.write_all(b",")?;
                }
                w.write_all(inner)
            }
            Format::SqlInsert => write_sql(w, &view, &self.opts.table, self.opts.batch),
            Format::Markdown => {
                let mut buf = Vec::new();
                write_markdown(&mut buf, &view)?;
                let skip = if first { 0 } else { buf.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(1).map_or(buf.len(), |(i, _)| i + 1) };
                w.write_all(&buf[skip..])
            }
            Format::Xlsx => Ok(()),
        }
    }

    /// The end of the text (`]`), or the whole workbook for XLSX.
    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        match self.format {
            Format::Json => w.write_all(if self.rows == 0 { b"]\n" } else { b"\n]\n" }),
            Format::Csv if self.rows == 0 && self.opts.header => {
                let empty = Cells::new(self.columns.len());
                let mut view = View::new(&self.columns, &empty);
                if let Some(c) = &self.cols {
                    view = view.with_cols(c);
                }
                write_csv(w, &view, &self.opts)
            }
            Format::Markdown if self.rows == 0 => {
                let empty = Cells::new(self.columns.len());
                let mut view = View::new(&self.columns, &empty);
                if let Some(c) = &self.cols {
                    view = view.with_cols(c);
                }
                write_markdown(w, &view)
            }
            Format::Xlsx => {
                let cells = self.kept.take().unwrap_or_default();
                let mut view = View::new(&self.columns, &cells);
                if let Some(c) = &self.cols {
                    view = view.with_cols(c);
                }
                let bytes = xlsx_bytes(&view, &self.opts.sheet).map_err(io::Error::other)?;
                w.write_all(&bytes)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, type_name: &'static str, numeric: bool) -> ColumnInfo {
        ColumnInfo { name: name.into(), table: "t".into(), type_name, numeric, binary: type_name == "blob", primary: false, ..Default::default() }
    }

    /// id int, name varchar, price decimal, data blob; four tricky rows.
    fn sample() -> (Vec<ColumnInfo>, Cells) {
        let cols = vec![col("id", "int", true), col("name", "varchar", false), col("price", "decimal", true), col("data", "blob", false)];
        let mut c = Cells::new(4);
        for row in [
            [Some("1"), Some("O'Brien \"Bob\""), Some("12.50"), Some("0xFF00")],
            [Some("2"), None, None, None],
            [Some("3"), Some("ligne1\nligne2; a|b"), Some("-0.5"), Some("0xAB…")],
            [Some("4"), Some("été 日本 🎉"), Some("1e3"), Some("")],
        ] {
            for cell in row {
                match cell {
                    Some(s) => c.push_text(s),
                    None => c.push_null(),
                }
            }
        }
        (cols, c)
    }

    #[test]
    fn csv_rfc4180() {
        let (cols, cells) = sample();
        let v = View::new(&cols, &cells);
        let out = to_string(&v, Format::Csv, &Options::default()).unwrap();
        let expected = "id;name;price;data\r\n\
            1;\"O'Brien \"\"Bob\"\"\";12.50;0xFF00\r\n\
            2;;;\r\n\
            3;\"ligne1\nligne2; a|b\";-0.5;0xAB…\r\n\
            4;été 日本 🎉;1e3;\"\"\r\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn csv_options() {
        let (cols, cells) = sample();
        let v = View::new(&cols, &cells).with_rows(&[1, 0]).with_cols(&[1, 0]);
        let opts = Options { separator: ',', header: false, bom: true, null_text: "NULL".into(), ..Options::default() };
        let out = to_string(&v, Format::Csv, &opts).unwrap();
        assert_eq!(out, "\u{feff}NULL,2\r\n\"O'Brien \"\"Bob\"\"\",1\r\n");
        let tab = Options { separator: '\t', ..Options::default() };
        let out = to_string(&View::new(&cols, &cells).with_rows(&[2]), Format::Csv, &tab).unwrap();
        assert!(out.ends_with("3\t\"ligne1\nligne2; a|b\"\t-0.5\t0xAB…\r\n"), "{out}");
    }

    #[test]
    fn json_types() {
        let (cols, cells) = sample();
        let out = to_string(&View::new(&cols, &cells), Format::Json, &Options::default()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        let rows = parsed.as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["id"], serde_json::json!(1));
        assert_eq!(rows[0]["name"], "O'Brien \"Bob\"");
        assert!(out.contains("\"price\": 12.50"), "decimal kept as written: {out}");
        assert!(rows[1]["name"].is_null() && rows[1]["price"].is_null());
        assert_eq!(rows[2]["name"], "ligne1\nligne2; a|b");
        assert_eq!(rows[3]["name"], "été 日本 🎉");
        assert_eq!(rows[3]["price"], serde_json::json!(1000.0));
        assert_eq!(rows[0]["data"], "0xFF00");
        // Empty and duplicate names.
        let cols2 = vec![col("a", "int", true), col("a", "json", false), col("n", "int", true)];
        let mut c2 = Cells::new(3);
        c2.push_text("x");
        c2.push_text("{\"k\": [1, 2]}");
        c2.push_text("NaN");
        let out = to_string(&View::new(&cols2, &c2), Format::Json, &Options::default()).unwrap();
        let p: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(p[0]["a"], "x");
        assert_eq!(p[0]["a_2"]["k"][1], 2);
        assert_eq!(p[0]["n"], "NaN");
        let empty = Cells::new(3);
        assert_eq!(to_string(&View::new(&cols2, &empty), Format::Json, &Options::default()).unwrap(), "[]\n");
    }

    #[test]
    fn json_numbers() {
        for ok in ["0", "-1", "12.50", "1e3", "1E-7", "184467440737095516150"] {
            assert!(is_json_number(ok), "{ok}");
        }
        for bad in ["", "-", "01", "1.", ".5", "0x1F", "NaN", "1e", "+1", " 1"] {
            assert!(!is_json_number(bad), "{bad}");
        }
    }

    #[test]
    fn sql_inserts() {
        let (cols, cells) = sample();
        let opts = Options { table: "shop.my`tbl".into(), batch: 3, ..Options::default() };
        let out = to_string(&View::new(&cols, &cells), Format::SqlInsert, &opts).unwrap();
        let expected = "INSERT INTO `shop`.`my``tbl` (`id`, `name`, `price`, `data`) VALUES\n\
            (1, 'O\\'Brien \"Bob\"', 12.50, 0xFF00),\n\
            (2, NULL, NULL, NULL),\n\
            (3, 'ligne1\\nligne2; a|b', -0.5, '0xAB…');\n\
            INSERT INTO `shop`.`my``tbl` (`id`, `name`, `price`, `data`) VALUES\n\
            (4, 'été 日本 🎉', 1e3, '');\n";
        assert_eq!(out, expected);
        assert_eq!(quote_string("a\\b\0\r\u{1a}"), "'a\\\\b\\0\\r\\Z'");
        let none = Cells::new(4);
        assert_eq!(to_string(&View::new(&cols, &none), Format::SqlInsert, &opts).unwrap(), "");
    }

    #[test]
    fn markdown_table() {
        let (cols, cells) = sample();
        let out = to_string(&View::new(&cols, &cells).with_cols(&[0, 1]), Format::Markdown, &Options::default()).unwrap();
        let expected = "| id | name |\n\
            | ---: | --- |\n\
            | 1 | O'Brien \"Bob\" |\n\
            | 2 | NULL |\n\
            | 3 | ligne1<br>ligne2; a\\|b |\n\
            | 4 | été 日本 🎉 |\n";
        assert_eq!(out, expected);
    }

    #[test]
    fn tsv_clipboard() {
        let (cols, cells) = sample();
        let v = View::new(&cols, &cells).with_cols(&[0, 1, 2]);
        let out = to_tsv(&v, true);
        let expected = "id\tname\tprice\n\
            1\t\"O'Brien \"\"Bob\"\"\"\t12.50\n\
            2\t\t\n\
            3\t\"ligne1\nligne2; a|b\"\t-0.5\n\
            4\tété 日本 🎉\t1e3";
        assert_eq!(out, expected);
        assert_eq!(to_tsv(&View::new(&cols, &cells).with_rows(&[1]).with_cols(&[0]), false), "2");
    }

    #[test]
    fn xlsx_workbook() {
        let (cols, cells) = sample();
        let bytes = xlsx_bytes(&View::new(&cols, &cells), "Ventes: 2026/12").unwrap();
        assert_eq!(&bytes[..2], b"PK");
        let dir = std::env::temp_dir().join(format!("tenet-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.xlsx");
        save(&path, &View::new(&cols, &cells), Format::Xlsx, &Options::default()).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 1000);
        let path = dir.join("r.csv");
        save(&path, &View::new(&cols, &cells), Format::Csv, &Options::default()).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("id;name"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(to_string(&View::new(&cols, &cells), Format::Xlsx, &Options::default()).is_err());
    }

    #[test]
    fn xlsx_numbers() {
        assert_eq!(xlsx_number("12.50"), Some(12.5));
        assert_eq!(xlsx_number("-0.001"), Some(-0.001));
        assert_eq!(xlsx_number("18446744073709551615"), None, "too many digits: kept as text");
        assert_eq!(xlsx_number("abc"), None);
        assert_eq!(cut_text(&"é".repeat(40_000)).chars().count(), XLSX_MAX_TEXT);
    }

    /// The same text whether written at once or in chunks.
    #[test]
    fn stream_matches_whole() {
        let (cols, cells) = sample();
        for format in [Format::Csv, Format::Json, Format::SqlInsert, Format::Markdown, Format::Tsv] {
            let opts = Options { batch: 1, ..Options::default() };
            let whole = to_string(&View::new(&cols, &cells), format, &opts).unwrap();
            let mut out = Vec::new();
            let mut st = Stream::new(format, opts.clone(), cols.clone(), None);
            st.begin(&mut out).unwrap();
            for r in 0..cells.rows() {
                let mut one = Cells::new(cells.width);
                for c in 0..cells.width {
                    match cells.get(r, c) {
                        Some(s) => one.push_text(s),
                        None => one.push_null(),
                    }
                }
                st.chunk(&mut out, one).unwrap();
            }
            st.finish(&mut out).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), whole, "{format:?}");
        }
    }
}
