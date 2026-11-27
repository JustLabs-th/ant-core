//! `xlsx_edit`: create an Excel workbook or change cells in one.
//!
//! An existing workbook is edited in place at the XML level: only the cells
//! named in the call change (their cell style is kept), and everything else
//! in the file (other cells, formatting, charts, pictures, macros) is written
//! back as it was. Formulas are stored without a result, so Excel calculates
//! them when the file is opened.

mod chart;
mod eval;

use std::collections::BTreeMap;

use async_trait::async_trait;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, Writer};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::ooxml::{Package, remove_tag_containing, xml_escape, xml_unsafe};
use super::{Tool, ToolContext, parse_input, path_op, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;

const MAX_COLS: u32 = 16_384;
const MAX_ROWS: u32 = 1_048_576;
/// Cells one call may write.
const MAX_CELLS: usize = 200_000;
const MAX_TEXT_CHARS: usize = 32_767;

const WORKSHEET_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
const WORKSHEET_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
const EMPTY_SHEET: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData/></worksheet>";

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the .xlsx file (created if missing).
    path: String,
    operations: Vec<Op>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Op {
    /// set_cells | set_rows | add_sheet | add_chart
    op: OpKind,
    /// Defaults to the first sheet.
    #[serde(default)]
    sheet: Option<String>,
    /// set_cells: {"A1": value}.
    #[serde(default)]
    cells: Option<BTreeMap<String, Value>>,
    /// set_rows: top-left cell, default A1.
    #[serde(default)]
    start: Option<String>,
    /// set_rows: a list of rows of values.
    #[serde(default)]
    rows: Option<Vec<Vec<Value>>>,
    /// add_sheet: the new sheet's name.
    #[serde(default)]
    name: Option<String>,
    /// add_chart: the cells to plot, like "A1:C5". The first row holds the series names and the
    /// first column the category labels; every other column is one series (a pie plots the first).
    #[serde(default)]
    data: Option<String>,
    /// add_chart: column (default) | bar | line | pie.
    #[serde(default)]
    chart_type: Option<chart::Kind>,
    /// add_chart: the title shown above the chart.
    #[serde(default)]
    title: Option<String>,
    /// add_chart: the chart's top-left cell; default two columns right of the data.
    #[serde(default)]
    anchor: Option<String>,
    /// add_chart: stack the series (column, bar, line).
    #[serde(default)]
    stacked: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum OpKind {
    SetCells,
    SetRows,
    AddSheet,
    AddChart,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct XlsxEdit;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidInput { tool: "xlsx_edit", message: message.into() }
}

// ---- values and addresses ----

#[derive(Debug, Clone, PartialEq)]
enum Cell {
    Clear,
    Text(String),
    Number(String),
    Bool(bool),
    /// The formula, and its calculated result when it could be calculated.
    Formula(String, Option<f64>),
}

/// Row number to column number to what goes there.
type Grid = BTreeMap<u32, BTreeMap<u32, Cell>>;

fn to_cell(v: &Value) -> Result<Cell, String> {
    let text = |s: &str| -> Result<String, String> {
        if let Some(c) = xml_unsafe(s) {
            return Err(format!("text contains the control character U+{:04X}, which a spreadsheet can't hold", c as u32));
        }
        if s.chars().count() > MAX_TEXT_CHARS {
            return Err(format!("text is longer than the {MAX_TEXT_CHARS} characters a cell can hold"));
        }
        Ok(s.to_owned())
    };
    match v {
        Value::Null => Ok(Cell::Clear),
        Value::Bool(b) => Ok(Cell::Bool(*b)),
        Value::Number(n) => Ok(Cell::Number(n.to_string())),
        Value::String(s) => match s.strip_prefix('=') {
            Some(f) if !f.trim().is_empty() => Ok(Cell::Formula(text(f)?, None)),
            _ => Ok(Cell::Text(text(s)?)),
        },
        // {"text": "=not a formula"} is text however it starts; {"formula": "SUM(A1:A3)"} is a formula.
        Value::Object(o) if o.len() == 1 => match (o.get("text"), o.get("formula")) {
            (Some(Value::String(s)), _) => Ok(Cell::Text(text(s)?)),
            (_, Some(Value::String(s))) => Ok(Cell::Formula(text(s.strip_prefix('=').unwrap_or(s))?, None)),
            _ => Err("an object value must be {\"text\": \"...\"} or {\"formula\": \"...\"}".to_owned()),
        },
        _ => Err("a value must be text, a number, true/false, null (to clear the cell), or {\"text\"|\"formula\": \"...\"}".to_owned()),
    }
}

fn col_number(letters: &str) -> Option<u32> {
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let mut n = 0u32;
    for c in letters.chars() {
        if !c.is_ascii_alphabetic() {
            return None;
        }
        n = n * 26 + (c.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
    }
    (1..=MAX_COLS).contains(&n).then_some(n)
}

fn col_name(mut n: u32) -> String {
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    s.reverse();
    String::from_utf8_lossy(&s).into_owned()
}

/// "B12" (or "$B$12") as (column, row).
fn parse_ref(s: &str) -> Option<(u32, u32)> {
    let s = s.trim().replace('$', "");
    let split = s.find(|c: char| c.is_ascii_digit())?;
    let col = col_number(&s[..split])?;
    let row: u32 = s[split..].parse().ok()?;
    ((1..=MAX_ROWS).contains(&row) && s[split..].bytes().all(|b| b.is_ascii_digit())).then_some((col, row))
}

fn cell_ref(col: u32, row: u32) -> String {
    format!("{}{row}", col_name(col))
}

// ---- the worksheet XML ----

/// A result as the number Excel stores.
fn number_text(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

fn cell_xml(col: u32, row: u32, style: Option<&str>, cell: &Cell) -> Option<String> {
    let r = cell_ref(col, row);
    let s = style.map(|s| format!(" s=\"{s}\"")).unwrap_or_default();
    Some(match cell {
        Cell::Clear => return style.map(|_| format!("<c r=\"{r}\"{s}/>")),
        Cell::Text(t) => format!("<c r=\"{r}\"{s} t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", xml_escape(t)),
        Cell::Number(n) => format!("<c r=\"{r}\"{s}><v>{n}</v></c>"),
        Cell::Bool(b) => format!("<c r=\"{r}\"{s} t=\"b\"><v>{}</v></c>", u8::from(*b)),
        Cell::Formula(f, None) => format!("<c r=\"{r}\"{s}><f>{}</f></c>", xml_escape(f)),
        Cell::Formula(f, Some(v)) => format!("<c r=\"{r}\"{s}><f>{}</f><v>{}</v></c>", xml_escape(f), number_text(*v)),
    })
}

fn row_xml(row: u32, cells: &BTreeMap<u32, Cell>) -> Option<String> {
    let inner: String = cells.iter().filter_map(|(c, v)| cell_xml(*c, row, None, v)).collect();
    (!inner.is_empty()).then(|| format!("<row r=\"{row}\">{inner}</row>"))
}

fn is(e: &BytesStart<'_>, name: &str) -> bool {
    e.local_name().as_ref() == name.as_bytes()
}

fn raw_attr(e: &BytesStart<'_>, key: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == key.as_bytes())
        .map(|a| String::from_utf8_lossy(a.value.as_ref()).into_owned())
}

/// The row start tag, without `spans` (it describes the cells the row held).
fn row_tag(e: &BytesStart<'_>, empty: bool) -> String {
    let mut out = String::from("<row");
    for a in e.attributes().flatten() {
        if a.key.as_ref() != b"spans" {
            out.push_str(&format!(" {}=\"{}\"", String::from_utf8_lossy(a.key.as_ref()), String::from_utf8_lossy(a.value.as_ref())));
        }
    }
    out.push_str(if empty { "/>" } else { ">" });
    out
}

/// A formula other cells depend on can't be replaced without breaking them.
fn guard_formula(e: &BytesStart<'_>) -> Result<(), String> {
    if is(e, "f") {
        let kind = raw_attr(e, "t");
        let shared_anchor = kind.as_deref() == Some("shared") && raw_attr(e, "ref").is_some();
        if shared_anchor || kind.as_deref() == Some("array") {
            return Err("a cell holds a shared or array formula that other cells depend on, so it is not changed; write the cells of that range one by one, or ask the user to edit it in Excel".to_owned());
        }
    }
    Ok(())
}

fn damaged(e: impl std::fmt::Display) -> String {
    format!("the worksheet XML is damaged: {e}")
}


/// Emits the cells of `cells` that lie left of `col` and returns the edit for `col`, if any.
fn take_for(w: &mut Writer<Vec<u8>>, row: u32, cells: &mut BTreeMap<u32, Cell>, col: u32) -> Option<Cell> {
    let later = cells.split_off(&col);
    for (c, v) in std::mem::replace(cells, later) {
        if let Some(x) = cell_xml(c, row, None, &v) {
            w.get_mut().extend_from_slice(x.as_bytes());
        }
    }
    cells.remove(&col)
}

fn row_number(e: &BytesStart<'_>, last: u32) -> u32 {
    raw_attr(e, "r").and_then(|r| r.parse().ok()).unwrap_or(last + 1)
}

fn cell_column(e: &BytesStart<'_>) -> Result<u32, String> {
    raw_attr(e, "r")
        .and_then(|r| parse_ref(&r))
        .map(|(c, _)| c)
        .ok_or_else(|| "a cell in the worksheet has no address, which this tool does not edit".to_owned())
}

/// Writes `edits` into one worksheet part and returns the new XML. Cells and
/// rows not in `edits` are copied as they are.
fn edit_sheet(xml: &str, edits: &Grid) -> Result<String, String> {
    let mut r = Reader::from_str(xml);
    let mut w = Writer::new(Vec::with_capacity(xml.len() + 4096));
    let put = |w: &mut Writer<Vec<u8>>, s: &str| w.get_mut().extend_from_slice(s.as_bytes());
    let mut pending = edits.clone();
    let (mut in_data, mut saw_data, mut saw_root) = (false, false, false);
    // The row being copied, with the edits not placed yet.
    let mut current: Option<(u32, BTreeMap<u32, Cell>)> = None;
    let mut last_row = 0u32;
    // Depth inside a cell that is being replaced.
    let mut skipping: Option<usize> = None;

    // Writes the edit rows numbered below `before` (all of them for None).
    let flush_rows = |w: &mut Writer<Vec<u8>>, pending: &mut Grid, before: Option<u32>| {
        let rest = before.map(|n| pending.split_off(&n)).unwrap_or_default();
        for (row, cells) in std::mem::replace(pending, rest) {
            if let Some(x) = row_xml(row, &cells) {
                put(w, &x);
            }
        }
    };

    loop {
        let ev = r.read_event().map_err(damaged)?;
        if let Some(depth) = skipping.as_mut() {
            match &ev {
                Event::Start(e) => {
                    guard_formula(e)?;
                    *depth += 1;
                }
                Event::Empty(e) => guard_formula(e)?,
                Event::End(_) => {
                    *depth -= 1;
                    if *depth == 0 {
                        skipping = None;
                    }
                }
                Event::Eof => return Err(damaged("a cell is not closed")),
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Eof => break,
            Event::Start(e) if !saw_root => {
                saw_root = true;
                if e.name().as_ref().contains(&b':') {
                    return Err("the worksheet uses prefixed XML names, which this tool does not edit".to_owned());
                }
                w.write_event(Event::Start(e)).map_err(damaged)?;
            }
            // The used range is recalculated by Excel when it is missing.
            Event::Empty(e) if !in_data && is(&e, "dimension") => {}
            Event::Empty(e) if is(&e, "sheetData") => {
                saw_data = true;
                put(&mut w, "<sheetData>");
                flush_rows(&mut w, &mut pending, None);
                put(&mut w, "</sheetData>");
            }
            Event::Start(e) if is(&e, "sheetData") => {
                saw_data = true;
                in_data = true;
                w.write_event(Event::Start(e)).map_err(damaged)?;
            }
            Event::End(e) if in_data && e.local_name().as_ref() == b"sheetData" => {
                flush_rows(&mut w, &mut pending, None);
                in_data = false;
                w.write_event(Event::End(e)).map_err(damaged)?;
            }
            Event::Start(e) if in_data && current.is_none() && is(&e, "row") => {
                let n = row_number(&e, last_row);
                last_row = n;
                flush_rows(&mut w, &mut pending, Some(n));
                match pending.remove(&n) {
                    Some(cells) => {
                        put(&mut w, &row_tag(&e, false));
                        current = Some((n, cells));
                    }
                    None => w.write_event(Event::Start(e)).map_err(damaged)?,
                }
            }
            Event::Empty(e) if in_data && current.is_none() && is(&e, "row") => {
                let n = row_number(&e, last_row);
                last_row = n;
                flush_rows(&mut w, &mut pending, Some(n));
                match pending.remove(&n) {
                    Some(cells) => {
                        put(&mut w, &row_tag(&e, false));
                        for (c, v) in &cells {
                            if let Some(x) = cell_xml(*c, n, None, v) {
                                put(&mut w, &x);
                            }
                        }
                        put(&mut w, "</row>");
                    }
                    None => w.write_event(Event::Empty(e)).map_err(damaged)?,
                }
            }
            Event::End(e) if current.is_some() && e.local_name().as_ref() == b"row" => {
                if let Some((n, cells)) = current.take() {
                    for (c, v) in &cells {
                        if let Some(x) = cell_xml(*c, n, None, v) {
                            put(&mut w, &x);
                        }
                    }
                }
                w.write_event(Event::End(e)).map_err(damaged)?;
            }
            Event::Start(e) if current.is_some() && is(&e, "c") => {
                let col = cell_column(&e)?;
                let Some((n, cells)) = current.as_mut() else { continue };
                match take_for(&mut w, *n, cells, col) {
                    Some(v) => {
                        if let Some(x) = cell_xml(col, *n, raw_attr(&e, "s").as_deref(), &v) {
                            put(&mut w, &x);
                        }
                        skipping = Some(1);
                    }
                    None => w.write_event(Event::Start(e)).map_err(damaged)?,
                }
            }
            Event::Empty(e) if current.is_some() && is(&e, "c") => {
                let col = cell_column(&e)?;
                let Some((n, cells)) = current.as_mut() else { continue };
                match take_for(&mut w, *n, cells, col) {
                    Some(v) => {
                        if let Some(x) = cell_xml(col, *n, raw_attr(&e, "s").as_deref(), &v) {
                            put(&mut w, &x);
                        }
                    }
                    None => w.write_event(Event::Empty(e)).map_err(damaged)?,
                }
            }
            other => w.write_event(other).map_err(damaged)?,
        }
    }
    if !saw_data {
        return Err("the worksheet has no sheetData".to_owned());
    }
    String::from_utf8(w.into_inner()).map_err(damaged)
}

// ---- the workbook ----

#[derive(Debug, Clone)]
struct SheetRef {
    name: String,
    /// The part holding the cells; none for a chart sheet and the like.
    part: Option<String>,
    id: u32,
}

#[derive(Debug)]
struct Book {
    sheets: Vec<SheetRef>,
    /// How the workbook spells its `r:id` attribute.
    rid_attr: String,
}

fn attr(e: &BytesStart<'_>, local: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == local.as_bytes())
        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
}

/// A relationship target as a part name: relative to `xl/`, or absolute.
fn resolve(target: &str) -> String {
    let joined = match target.strip_prefix('/') {
        Some(t) => t.to_owned(),
        None => format!("xl/{target}"),
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn check_sheet_name(name: &str) -> Result<(), String> {
    let n = name.chars().count();
    if n == 0 || n > 31 {
        return Err(format!("a sheet name has 1 to 31 characters, `{name}` has {n}"));
    }
    if let Some(c) = name.chars().find(|c| matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\') || c.is_control()) {
        return Err(format!("a sheet name can't contain `{c}`"));
    }
    if name.starts_with('\'') || name.ends_with('\'') {
        return Err("a sheet name can't start or end with an apostrophe".to_owned());
    }
    Ok(())
}

impl Book {
    fn load(pkg: &Package) -> Result<Self, String> {
        let wb = pkg
            .get_str("xl/workbook.xml")
            .ok_or("it has no xl/workbook.xml, so it is not a spreadsheet")?;
        let rels = pkg
            .get_str("xl/_rels/workbook.xml.rels")
            .ok_or("it has no xl/_rels/workbook.xml.rels, so it is not a spreadsheet")?;
        let bad = |e: quick_xml::Error| format!("the workbook XML is damaged: {e}");

        let mut targets: BTreeMap<String, String> = BTreeMap::new();
        let mut r = Reader::from_str(&rels);
        loop {
            match r.read_event().map_err(bad)? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) if is(&e, "Relationship") => {
                    let kind = attr(&e, "Type").unwrap_or_default();
                    if kind.ends_with("/worksheet") && attr(&e, "TargetMode").as_deref() != Some("External") {
                        if let (Some(id), Some(t)) = (attr(&e, "Id"), attr(&e, "Target")) {
                            targets.insert(id, resolve(&t));
                        }
                    }
                }
                _ => {}
            }
        }

        let mut sheets = Vec::new();
        let mut rid_attr = "r:id".to_owned();
        let mut r = Reader::from_str(&wb);
        loop {
            match r.read_event().map_err(bad)? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) if is(&e, "sheet") => {
                    for a in e.attributes().flatten() {
                        if a.key.local_name().as_ref() == b"id" {
                            rid_attr = String::from_utf8_lossy(a.key.as_ref()).into_owned();
                        }
                    }
                    let name = attr(&e, "name").ok_or("a sheet in the workbook has no name")?;
                    let part = attr(&e, "id").and_then(|id| targets.get(&id).cloned());
                    let id = attr(&e, "sheetId").and_then(|s| s.parse().ok()).unwrap_or(0);
                    sheets.push(SheetRef { name, part, id });
                }
                _ => {}
            }
        }
        if sheets.is_empty() {
            return Err("the workbook has no sheets".to_owned());
        }
        Ok(Self { sheets, rid_attr })
    }

    fn names(&self) -> String {
        self.sheets.iter().map(|s| format!("`{}`", s.name)).collect::<Vec<_>>().join(", ")
    }

    fn find(&self, name: Option<&str>) -> Result<&SheetRef, String> {
        match name {
            None => self.sheets.first().ok_or_else(|| "the workbook has no sheets".to_owned()),
            Some(n) => self.sheets.iter().find(|s| same_name(&s.name, n)).ok_or_else(|| {
                format!("there is no sheet named `{n}`; the sheets are {}. Use add_sheet to add one", self.names())
            }),
        }
    }

    fn add_sheet(&mut self, pkg: &mut Package, name: &str) -> Result<(), String> {
        check_sheet_name(name)?;
        if self.sheets.iter().any(|s| same_name(&s.name, name)) {
            return Err(format!("a sheet named `{name}` already exists"));
        }
        let mut k = 1;
        let part = loop {
            let p = format!("xl/worksheets/sheet{k}.xml");
            if !pkg.contains(&p) {
                break p;
            }
            k += 1;
        };
        let not_found = |what: &str| format!("the workbook has no {what}, so a sheet can't be added to it");

        let mut ct = pkg.get_str("[Content_Types].xml").ok_or_else(|| not_found("[Content_Types].xml"))?;
        let at = ct.rfind("</Types>").ok_or_else(|| not_found("[Content_Types].xml"))?;
        ct.insert_str(at, &format!("<Override PartName=\"/{part}\" ContentType=\"{WORKSHEET_TYPE}\"/>"));

        let mut rels = pkg.get_str("xl/_rels/workbook.xml.rels").ok_or_else(|| not_found("workbook relationships"))?;
        let rid = (1..).map(|n| format!("rId{n}")).find(|id| !rels.contains(&format!("Id=\"{id}\""))).unwrap_or_default();
        let at = rels.rfind("</Relationships>").ok_or_else(|| not_found("workbook relationships"))?;
        let target = part.trim_start_matches("xl/");
        rels.insert_str(at, &format!("<Relationship Id=\"{rid}\" Type=\"{WORKSHEET_REL}\" Target=\"{target}\"/>"));

        let mut wb = pkg.get_str("xl/workbook.xml").ok_or_else(|| not_found("xl/workbook.xml"))?;
        let at = wb.find("</sheets>").ok_or_else(|| not_found("plain <sheets> list"))?;
        let sheet_id = self.sheets.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        wb.insert_str(at, &format!("<sheet name=\"{}\" sheetId=\"{sheet_id}\" {}=\"{rid}\"/>", xml_escape(name), self.rid_attr));

        pkg.set(&part, EMPTY_SHEET.as_bytes().to_vec());
        pkg.set("[Content_Types].xml", ct.into_bytes());
        pkg.set("xl/_rels/workbook.xml.rels", rels.into_bytes());
        pkg.set("xl/workbook.xml", wb.into_bytes());
        self.sheets.push(SheetRef { name: name.to_owned(), part: Some(part), id: sheet_id });
        Ok(())
    }
}

/// Excel keeps a list of formula cells (calcChain) that must match the sheets;
/// it rebuilds it when it is missing, so drop it instead of keeping a stale one.
fn drop_calc_chain(pkg: &mut Package) {
    if !pkg.contains("xl/calcChain.xml") {
        return;
    }
    pkg.remove("xl/calcChain.xml");
    if let Some(ct) = pkg.get_str("[Content_Types].xml") {
        pkg.set("[Content_Types].xml", remove_tag_containing(&ct, "Override", "PartName=\"/xl/calcChain.xml\"").into_bytes());
    }
    if let Some(rels) = pkg.get_str("xl/_rels/workbook.xml.rels") {
        pkg.set("xl/_rels/workbook.xml.rels", remove_tag_containing(&rels, "Relationship", "calcChain.xml").into_bytes());
    }
}

/// Asks Excel to calculate every formula when it opens the file, since the
/// formulas written here have no stored result.
fn calculate_on_open(pkg: &mut Package) -> Result<(), String> {
    let mut wb = pkg.get_str("xl/workbook.xml").ok_or("the workbook has no xl/workbook.xml")?;
    if let Some(at) = wb.find("<calcPr") {
        let end = wb[at..].find('>').map_or(wb.len(), |i| at + i);
        let tag = &wb[at..end];
        if let Some(a) = tag.find("fullCalcOnLoad=\"") {
            let v = at + a + "fullCalcOnLoad=\"".len();
            if let Some(q) = wb[v..].find('"') {
                wb.replace_range(v..v + q, "1");
            }
        } else {
            wb.insert_str(at + "<calcPr".len(), " fullCalcOnLoad=\"1\"");
        }
    } else {
        // calcPr sits before these in the schema's order.
        let later = ["<oleSize", "<customWorkbookViews", "<pivotCaches", "<smartTagPr", "<smartTagTypes", "<webPublishing", "<fileRecoveryPr", "<webPublishObjects", "<extLst", "</workbook>"];
        let at = later.iter().filter_map(|t| wb.find(t)).min().ok_or("the workbook XML has no end")?;
        wb.insert_str(at, "<calcPr fullCalcOnLoad=\"1\"/>");
    }
    pkg.set("xl/workbook.xml", wb.into_bytes());
    Ok(())
}

fn new_package(first_sheet: &str) -> Result<Package, String> {
    check_sheet_name(first_sheet)?;
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
    let part = |name: &str, body: String| (name.to_owned(), format!("{head}{body}").into_bytes());
    Ok(Package::new(vec![
        part(
            "[Content_Types].xml",
            format!(
                "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                 <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                 <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                 <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                 <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"{WORKSHEET_TYPE}\"/>\
                 <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
                 </Types>"
            ),
        ),
        part(
            "_rels/.rels",
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
             </Relationships>"
                .to_owned(),
        ),
        part(
            "xl/workbook.xml",
            format!(
                "<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
                 <sheets><sheet name=\"{}\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
                xml_escape(first_sheet)
            ),
        ),
        part(
            "xl/_rels/workbook.xml.rels",
            format!(
                "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                 <Relationship Id=\"rId1\" Type=\"{WORKSHEET_REL}\" Target=\"worksheets/sheet1.xml\"/>\
                 <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
                 </Relationships>"
            ),
        ),
        ("xl/worksheets/sheet1.xml".to_owned(), EMPTY_SHEET.as_bytes().to_vec()),
        part(
            "xl/styles.xml",
            "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
             <fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
             <fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
             <borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
             <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
             <cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs>\
             <cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>\
             </styleSheet>"
                .to_owned(),
        ),
    ]))
}

// ---- applying the operations ----

#[derive(Debug, Default)]
struct Summary {
    cells: usize,
    formulas: usize,
    /// Formulas that got a calculated result.
    results: usize,
    cleared: usize,
    added: Vec<String>,
    touched: Vec<String>,
    charts: usize,
}

/// The sheet a new workbook starts with: the one the first operation uses.
fn first_sheet_name(ops: &[Op]) -> String {
    match ops.first() {
        Some(op) if op.op == OpKind::AddSheet => op.name.clone().unwrap_or_default(),
        Some(op) => op.sheet.clone().unwrap_or_else(|| "Sheet1".to_owned()),
        None => "Sheet1".to_owned(),
    }
}

fn apply(pkg: &mut Package, ops: &[Op], created: bool) -> Result<Summary, String> {
    let mut book = Book::load(pkg)?;
    let mut work: BTreeMap<String, Grid> = BTreeMap::new();
    let mut sum = Summary::default();
    let mut total = 0usize;
    let mut charts: Vec<chart::Chart> = Vec::new();

    for (i, op) in ops.iter().enumerate() {
        let at = |m: String| format!("operation {}: {m}", i + 1);
        match op.op {
            OpKind::AddSheet => {
                let name = op.name.as_deref().ok_or_else(|| at("add_sheet needs `name`".into()))?;
                // A new workbook already has the sheet its first operation named.
                if created && i == 0 {
                    continue;
                }
                book.add_sheet(pkg, name).map_err(at)?;
                sum.added.push(name.to_owned());
            }
            OpKind::AddChart => {
                let sheet = book.find(op.sheet.as_deref()).map_err(at)?.clone();
                let part = sheet.part.clone().ok_or_else(|| at(format!("`{}` is not a worksheet (a chart sheet, for example)", sheet.name)))?;
                let data = op.data.as_deref().ok_or_else(|| at("add_chart needs `data`, the cells to plot like \"A1:C5\"".into()))?;
                let (first, last) = chart::parse_range(data).ok_or_else(|| at(format!("`{data}` is not a range like A1:C5")))?;
                if last.0 == first.0 || last.1 == first.1 {
                    return Err(at(format!("`{data}` needs at least two columns and two rows: the series names in the first row, the labels in the first column")));
                }
                if last.0 - first.0 > chart::MAX_SERIES {
                    return Err(at(format!("`{data}` has more than {} series", chart::MAX_SERIES)));
                }
                let title = match op.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    Some(t) => {
                        if let Some(c) = xml_unsafe(t) {
                            return Err(at(format!("the title contains the control character U+{:04X}", c as u32)));
                        }
                        if t.chars().count() > 255 {
                            return Err(at("the title is longer than 255 characters".into()));
                        }
                        Some(t.to_owned())
                    }
                    None => None,
                };
                let anchor = match op.anchor.as_deref() {
                    Some(a) => parse_ref(a).ok_or_else(|| at(format!("`{a}` is not a cell address like F2")))?,
                    None => (last.0 + 2, first.1),
                };
                if anchor.0 + 8 > MAX_COLS || anchor.1 + 15 > MAX_ROWS {
                    return Err(at("the chart would run past the last column or row of a sheet".into()));
                }
                charts.push(chart::Chart {
                    sheet: sheet.name,
                    part,
                    kind: op.chart_type.unwrap_or(chart::Kind::Column),
                    title,
                    stacked: op.stacked.unwrap_or(false),
                    first,
                    last,
                    anchor,
                });
            }
            OpKind::SetCells | OpKind::SetRows => {
                let sheet = book.find(op.sheet.as_deref()).map_err(at)?.clone();
                let part = sheet.part.clone().ok_or_else(|| at(format!("`{}` is not a worksheet (a chart sheet, for example)", sheet.name)))?;
                let grid = work.entry(part).or_default();
                let mut put = |col: u32, row: u32, v: &Value, what: &str| -> Result<(), String> {
                    let cell = to_cell(v).map_err(|m| at(format!("{what}: {m}")))?;
                    total += 1;
                    if total > MAX_CELLS {
                        return Err(at(format!("more than {MAX_CELLS} cells in one call")));
                    }
                    match &cell {
                        Cell::Clear => sum.cleared += 1,
                        Cell::Formula(..) => {
                            sum.cells += 1;
                            sum.formulas += 1;
                        }
                        _ => sum.cells += 1,
                    }
                    grid.entry(row).or_default().insert(col, cell);
                    Ok(())
                };
                if op.op == OpKind::SetCells {
                    let cells = op.cells.as_ref().ok_or_else(|| at("set_cells needs `cells`".into()))?;
                    for (addr, v) in cells {
                        let (c, r) = parse_ref(addr).ok_or_else(|| at(format!("`{addr}` is not a cell address like B12")))?;
                        put(c, r, v, addr)?;
                    }
                } else {
                    let rows = op.rows.as_ref().ok_or_else(|| at("set_rows needs `rows`".into()))?;
                    let start = op.start.as_deref().unwrap_or("A1");
                    let (c0, r0) = parse_ref(start).ok_or_else(|| at(format!("`{start}` is not a cell address like B12")))?;
                    for (dr, row) in rows.iter().enumerate() {
                        for (dc, v) in row.iter().enumerate() {
                            let (c, r) = (c0 as usize + dc, r0 as usize + dr);
                            if c > MAX_COLS as usize || r > MAX_ROWS as usize {
                                return Err(at("the rows run past the last column or row of a sheet".into()));
                            }
                            put(c as u32, r as u32, v, &cell_ref(c as u32, r as u32))?;
                        }
                    }
                }
                if !sum.touched.contains(&sheet.name) {
                    sum.touched.push(sheet.name);
                }
            }
        }
    }

    for (part, grid) in &mut work {
        let xml = pkg.get_str(part).ok_or_else(|| format!("the sheet part `{part}` is missing from the file"))?;
        sum.results += eval::fill(grid, &eval::known_cells(&xml));
        let new = edit_sheet(&xml, grid).map_err(|m| format!("{part}: {m}"))?;
        pkg.set(part, new.into_bytes());
    }
    for c in &charts {
        chart::add(pkg, c).map_err(|m| format!("add_chart: {m}"))?;
        sum.charts += 1;
    }
    drop_calc_chain(pkg);
    if sum.formulas > 0 {
        calculate_on_open(pkg)?;
    }
    Ok(sum)
}

fn run(path: &std::path::Path, ops: &[Op]) -> Result<String, String> {
    let existed = path.exists();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (mut pkg, created) = if existed {
        (Package::read(path)?, false)
    } else if ext == "xlsx" {
        (new_package(&first_sheet_name(ops))?, true)
    } else {
        return Err("a new workbook must be an .xlsx file".to_owned());
    };
    let sum = apply(&mut pkg, ops, created)?;
    pkg.write(path)?;

    let list = |v: &[String]| v.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join(", ");
    let mut out = format!(
        "{} `{}`: {} cell(s) written",
        if created { "Created" } else { "Updated" },
        path.display(),
        sum.cells
    );
    if sum.formulas > 0 {
        out.push_str(&format!(" ({} formula(s))", sum.formulas));
    }
    if sum.cleared > 0 {
        out.push_str(&format!(", {} cleared", sum.cleared));
    }
    if !sum.touched.is_empty() {
        out.push_str(&format!(" in {}", list(&sum.touched)));
    }
    if !sum.added.is_empty() {
        out.push_str(&format!("; added sheet(s) {}", list(&sum.added)));
    }
    if sum.charts > 0 {
        out.push_str(&format!("; added {} chart(s)", sum.charts));
    }
    out.push('.');
    if sum.results == sum.formulas && sum.formulas > 0 {
        out.push_str(" The formula results are stored in the file, so read_file shows them; Excel recalculates them when it opens it.");
    } else if sum.formulas > 0 {
        out.push_str(&format!(
            " {} of {} formula(s) have their result stored; the others (other sheets, text, functions this tool does not calculate) are calculated by Excel when it opens the file, so read_file shows them empty until then.",
            sum.results, sum.formulas
        ));
    }
    Ok(out)
}

#[async_trait]
impl Tool for XlsxEdit {
    fn name(&self) -> &'static str {
        "xlsx_edit"
    }

    fn description(&self) -> &'static str {
        "Create or edit an Excel .xlsx: set_cells ({\"A1\": value}), set_rows (a grid from `start`), \
         add_sheet, add_chart. A value is text, a number, true/false, null (clears the cell) or \"=...\" for a \
         formula (its result is stored when this tool can calculate it; Excel calculates it on opening the file). add_chart draws a native column, bar, line or pie \
         chart from `data` (like \"A1:C5\": series names in the first row, labels in the first column, one \
         series per other column), with optional `title`, `chart_type`, `stacked` and `anchor` (the chart's \
         top-left cell); write the data first, in the same call or an earlier one. Only the named cells \
         change; formatting and everything else is kept. Read the file first to see its sheets."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Write)
    }

    fn summarize(&self, input: &Value) -> String {
        let n = input.get("operations").and_then(Value::as_array).map_or(0, Vec::len);
        format!("{} ({n} operation(s))", str_field(input, "path"))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let path = ctx.resolve(&input.path);
        if !matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("xlsx" | "xlsm")) {
            return Err(invalid(format!("`{}` is not an .xlsx file; other spreadsheet formats can't be edited", path.display())));
        }
        if input.operations.is_empty() {
            return Err(invalid("`operations` is empty"));
        }
        let ops = input.operations;
        let shown = path.clone();
        tokio::task::spawn_blocking(move || run(&path, &ops))
            .await
            .map_err(|e| ToolError::Failed(format!("the edit did not finish: {e}")))?
            .map_err(|m| ToolError::Failed(format!("`{}`: {m}", shown.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

    fn text(s: &str) -> Cell {
        Cell::Text(s.to_owned())
    }

    fn grid(cells: &[(u32, u32, Cell)]) -> Grid {
        let mut g = Grid::new();
        for (c, r, v) in cells {
            g.entry(*r).or_default().insert(*c, v.clone());
        }
        g
    }

    fn inline(r: &str, s: &str) -> String {
        format!("<c r=\"{r}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{s}</t></is></c>")
    }

    #[test]
    fn addresses_round_trip() {
        assert_eq!(parse_ref("A1"), Some((1, 1)));
        assert_eq!(parse_ref("$b$12"), Some((2, 12)));
        assert_eq!(parse_ref("XFD1048576"), Some((16_384, 1_048_576)));
        for bad in ["", "A", "1", "A0", "XFE1", "A1048577", "A1B", "AAAA1", "A-1"] {
            assert_eq!(parse_ref(bad), None, "{bad}");
        }
        for n in [1, 26, 27, 52, 702, 703, 16_384] {
            assert_eq!(col_number(&col_name(n)), Some(n));
        }
    }

    #[test]
    fn values_become_cells() {
        assert_eq!(to_cell(&json!("hi")).unwrap(), text("hi"));
        assert_eq!(to_cell(&json!("=SUM(A1:A2)")).unwrap(), Cell::Formula("SUM(A1:A2)".into(), None));
        assert_eq!(to_cell(&json!("=")).unwrap(), text("="));
        assert_eq!(to_cell(&json!({"text": "=literal"})).unwrap(), text("=literal"));
        assert_eq!(to_cell(&json!({"formula": "=A1"})).unwrap(), Cell::Formula("A1".into(), None));
        assert_eq!(to_cell(&json!(12.5)).unwrap(), Cell::Number("12.5".into()));
        assert_eq!(to_cell(&json!(true)).unwrap(), Cell::Bool(true));
        assert_eq!(to_cell(&json!(null)).unwrap(), Cell::Clear);
        assert!(to_cell(&json!([1])).is_err());
        assert!(to_cell(&json!({"x": 1})).is_err());
        assert!(to_cell(&json!("a\u{1}b")).unwrap_err().contains("control character"));
        assert!(to_cell(&json!("x".repeat(MAX_TEXT_CHARS + 1))).is_err());
    }

    #[test]
    fn edits_cells_in_place_in_order_and_keeps_styles() {
        let xml = format!(
            "<worksheet xmlns=\"{NS}\"><dimension ref=\"A1:C2\"/><sheetData>\
             <row r=\"2\" spans=\"1:3\"><c r=\"A2\" s=\"4\"><v>1</v></c><c r=\"C2\" t=\"s\"><v>0</v></c></row>\
             <row r=\"4\"><c r=\"A4\"/></row></sheetData></worksheet>"
        );
        let edits = grid(&[
            (1, 1, text("top")),
            (1, 2, text("x")),
            (2, 2, Cell::Number("5".into())),
            (3, 2, Cell::Clear),
            (1, 3, Cell::Bool(true)),
            (4, 4, Cell::Formula("SUM(A1:A3)".into(), None)),
        ]);
        let out = edit_sheet(&xml, &edits).unwrap();
        let want = format!(
            "<worksheet xmlns=\"{NS}\"><sheetData>\
             <row r=\"1\">{}</row>\
             <row r=\"2\"><c r=\"A2\" s=\"4\" t=\"inlineStr\"><is><t xml:space=\"preserve\">x</t></is></c><c r=\"B2\"><v>5</v></c></row>\
             <row r=\"3\"><c r=\"A3\" t=\"b\"><v>1</v></c></row>\
             <row r=\"4\"><c r=\"A4\"/><c r=\"D4\"><f>SUM(A1:A3)</f></c></row>\
             </sheetData></worksheet>",
            inline("A1", "top")
        );
        assert_eq!(out, want);
    }

    #[test]
    fn clearing_a_styled_cell_keeps_the_style() {
        let xml = format!("<worksheet xmlns=\"{NS}\"><sheetData><row r=\"1\"><c r=\"A1\" s=\"2\"><v>9</v></c></row></sheetData></worksheet>");
        let out = edit_sheet(&xml, &grid(&[(1, 1, Cell::Clear)])).unwrap();
        assert!(out.contains("<row r=\"1\"><c r=\"A1\" s=\"2\"/></row>"), "{out}");
    }

    #[test]
    fn fills_an_empty_sheet_and_an_empty_row() {
        let xml = format!("<worksheet xmlns=\"{NS}\"><sheetData/></worksheet>");
        let out = edit_sheet(&xml, &grid(&[(2, 3, Cell::Number("1".into())), (1, 1, text("a&b"))])).unwrap();
        assert!(out.contains(&format!("<sheetData><row r=\"1\">{}</row><row r=\"3\"><c r=\"B3\"><v>1</v></c></row></sheetData>", inline("A1", "a&amp;b"))), "{out}");
        let xml = format!("<worksheet xmlns=\"{NS}\"><sheetData><row r=\"2\" ht=\"20\"/></sheetData></worksheet>");
        let out = edit_sheet(&xml, &grid(&[(1, 2, Cell::Number("7".into()))])).unwrap();
        assert!(out.contains("<row r=\"2\" ht=\"20\"><c r=\"A2\"><v>7</v></c></row>"), "{out}");
    }

    #[test]
    fn refuses_to_replace_the_anchor_of_a_shared_formula() {
        let xml = format!("<worksheet xmlns=\"{NS}\"><sheetData><row r=\"1\"><c r=\"A1\"><f t=\"shared\" ref=\"A1:A3\" si=\"0\">B1</f><v>1</v></c><c r=\"A2\"><f t=\"shared\" si=\"0\"/><v>2</v></c></row></sheetData></worksheet>");
        let err = edit_sheet(&xml, &grid(&[(1, 1, text("x"))])).unwrap_err();
        assert!(err.contains("shared or array formula"), "{err}");
        // A cell that only follows the shared formula can be replaced.
        assert!(edit_sheet(&xml, &grid(&[(1, 2, text("x"))])).is_ok());
    }

    #[test]
    fn leaves_other_markup_alone() {
        let xml = format!(
            "<worksheet xmlns=\"{NS}\"><sheetPr/><cols><col min=\"1\" max=\"1\" width=\"20\"/></cols><sheetData>\
             <row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>a &lt; b</t></is></c></row></sheetData>\
             <mergeCells count=\"1\"><mergeCell ref=\"A1:B1\"/></mergeCells></worksheet>"
        );
        let out = edit_sheet(&xml, &grid(&[(2, 1, Cell::Number("1".into()))])).unwrap();
        assert_eq!(out, xml.replace("</c></row>", "</c><c r=\"B1\"><v>1</v></c></row>"));
    }

    fn well_formed(pkg: &Package) {
        for name in pkg.names().filter(|n| n.ends_with(".xml") || n.ends_with(".rels")) {
            let xml = pkg.get_str(name).unwrap();
            let mut r = Reader::from_str(&xml);
            loop {
                match r.read_event() {
                    Ok(Event::Eof) => break,
                    Ok(_) => {}
                    Err(e) => panic!("{name} is not well-formed: {e}"),
                }
            }
        }
    }

    async fn call(dir: &std::path::Path, v: Value) -> Result<String, ToolError> {
        XlsxEdit.call(v, &ToolContext::new(dir)).await
    }

    #[tokio::test]
    async fn adds_charts_that_point_at_the_data() {
        let dir = tempfile::tempdir().unwrap();
        let out = call(
            dir.path(),
            json!({"path": "c.xlsx", "operations": [
                {"op": "set_rows", "sheet": "Q's Sales", "rows": [["Month", "Jan", "Feb"], ["North", 3, 4], ["South", 5, 6]]},
                {"op": "add_chart", "sheet": "Q's Sales", "data": "A1:C3", "title": "Sales <2026>", "chart_type": "bar", "stacked": true},
                {"op": "add_chart", "sheet": "Q's Sales", "data": "A1:C3", "chart_type": "pie", "anchor": "A10"}
            ]}),
        )
        .await
        .unwrap();
        assert!(out.contains("added 2 chart(s)"), "{out}");

        let path = dir.path().join("c.xlsx");
        let pkg = Package::read(&path).unwrap();
        well_formed(&pkg);
        let one = pkg.get_str("xl/charts/chart1.xml").unwrap();
        assert!(one.contains("<c:barDir val=\"bar\"/>") && one.contains("<c:grouping val=\"stacked\"/>"), "{one}");
        // The sheet name is quoted for Excel (`'` doubled) and then escaped for XML.
        assert!(one.contains("<c:f>&apos;Q&apos;&apos;s Sales&apos;!$B$2:$B$3</c:f>") && one.contains("<c:f>&apos;Q&apos;&apos;s Sales&apos;!$C$1</c:f>"), "{one}");
        assert!(one.contains("<c:f>&apos;Q&apos;&apos;s Sales&apos;!$A$2:$A$3</c:f>") && one.contains("Sales &lt;2026&gt;"), "{one}");
        assert_eq!(one.matches("<c:ser>").count(), 2);
        let two = pkg.get_str("xl/charts/chart2.xml").unwrap();
        assert!(two.contains("<c:pieChart>") && two.matches("<c:ser>").count() == 1 && !two.contains("<c:catAx>"), "{two}");

        // Both charts share the sheet's one drawing.
        assert!(pkg.contains("xl/drawings/drawing1.xml") && !pkg.contains("xl/drawings/drawing2.xml"));
        let drawing = pkg.get_str("xl/drawings/drawing1.xml").unwrap();
        assert_eq!(drawing.matches("<xdr:twoCellAnchor>").count(), 2, "{drawing}");
        assert!(drawing.contains("<xdr:col>4</xdr:col>"), "default place: two columns right of the data: {drawing}");
        assert!(drawing.contains("r:id=\"rId1\"") && drawing.contains("r:id=\"rId2\""), "{drawing}");
        let drels = pkg.get_str("xl/drawings/_rels/drawing1.xml.rels").unwrap();
        assert!(drels.contains("Target=\"../charts/chart1.xml\"") && drels.contains("Target=\"../charts/chart2.xml\""), "{drels}");
        let srels = pkg.get_str("xl/worksheets/_rels/sheet1.xml.rels").unwrap();
        assert!(srels.contains("Target=\"../drawings/drawing1.xml\""), "{srels}");
        let sheet = pkg.get_str("xl/worksheets/sheet1.xml").unwrap();
        assert_eq!(sheet.matches("<drawing ").count(), 1, "{sheet}");
        assert!(sheet.find("</sheetData>").unwrap() < sheet.find("<drawing ").unwrap());
        let ct = pkg.get_str("[Content_Types].xml").unwrap();
        for part in ["/xl/charts/chart1.xml", "/xl/charts/chart2.xml", "/xl/drawings/drawing1.xml"] {
            assert!(ct.contains(&format!("PartName=\"{part}\"")), "{part} in {ct}");
        }
        // The cells are still readable.
        let shown = super::super::office::to_text(&path, super::super::office::Kind::Sheet).unwrap();
        assert!(shown.contains("North") && shown.contains("Feb"), "{shown}");
    }

    #[tokio::test]
    async fn a_chart_joins_the_drawing_a_sheet_already_has() {
        let dir = tempfile::tempdir().unwrap();
        call(dir.path(), json!({"path": "d.xlsx", "operations": [{"op": "set_rows", "rows": [["k", "v"], ["a", 1], ["b", 2]]}]})).await.unwrap();
        let path = dir.path().join("d.xlsx");
        let mut pkg = Package::read(&path).unwrap();
        // A workbook made elsewhere: a drawing with a picture, in a folder of its own.
        let sheet = pkg.get_str("xl/worksheets/sheet1.xml").unwrap().replace("</worksheet>", "<drawing xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" r:id=\"rId7\"/></worksheet>");
        pkg.set("xl/worksheets/sheet1.xml", sheet.into_bytes());
        pkg.set(
            "xl/worksheets/_rels/sheet1.xml.rels",
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId7\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing\" Target=\"../drawings/pics.xml\"/></Relationships>".to_vec(),
        );
        pkg.set(
            "xl/drawings/pics.xml",
            b"<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\"><xdr:twoCellAnchor><xdr:from/><xdr:to/><xdr:pic><xdr:nvPicPr><xdr:cNvPr id=\"2\" name=\"Logo\"/></xdr:nvPicPr></xdr:pic><xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>".to_vec(),
        );
        pkg.write(&path).unwrap();

        call(dir.path(), json!({"path": "d.xlsx", "operations": [{"op": "add_chart", "data": "A1:B3", "chart_type": "line"}]})).await.unwrap();
        let pkg = Package::read(&path).unwrap();
        well_formed(&pkg);
        let drawing = pkg.get_str("xl/drawings/pics.xml").unwrap();
        assert!(drawing.contains("name=\"Logo\"") && drawing.contains("<c:chart "), "{drawing}");
        assert!(drawing.contains("cNvPr id=\"3\" name=\"Chart 1\""), "a new shape id: {drawing}");
        assert!(!pkg.contains("xl/drawings/drawing1.xml"));
        assert!(pkg.get_str("xl/drawings/_rels/pics.xml.rels").unwrap().contains("Target=\"../charts/chart1.xml\""));
        assert!(pkg.get_str("xl/charts/chart1.xml").unwrap().contains("<c:lineChart>"));
        assert_eq!(pkg.get_str("xl/worksheets/sheet1.xml").unwrap().matches("<drawing ").count(), 1);
    }

    #[tokio::test]
    async fn refuses_a_chart_it_cannot_draw() {
        let dir = tempfile::tempdir().unwrap();
        call(dir.path(), json!({"path": "e.xlsx", "operations": [{"op": "set_cells", "cells": {"A1": 1}}]})).await.unwrap();
        let before = std::fs::read(dir.path().join("e.xlsx")).unwrap();
        let fail = |op: Value| {
            let dir = dir.path().to_owned();
            async move { call(&dir, json!({"path": "e.xlsx", "operations": [op]})).await.unwrap_err().to_string() }
        };
        assert!(fail(json!({"op": "add_chart"})).await.contains("needs `data`"));
        assert!(fail(json!({"op": "add_chart", "data": "A1"})).await.contains("not a range"));
        assert!(fail(json!({"op": "add_chart", "data": "A1:A5"})).await.contains("at least two columns"));
        assert!(fail(json!({"op": "add_chart", "data": "A1:B5", "anchor": "zz"})).await.contains("not a cell address"));
        assert!(fail(json!({"op": "add_chart", "data": "A1:B5", "chart_type": "radar"})).await.contains("radar"));
        assert!(fail(json!({"op": "add_chart", "data": "A1:B5", "sheet": "Nope"})).await.contains("no sheet named"));
        assert_eq!(std::fs::read(dir.path().join("e.xlsx")).unwrap(), before);
    }

    #[tokio::test]
    async fn stores_the_result_of_formulas_it_can_calculate() {
        let dir = tempfile::tempdir().unwrap();
        let out = call(
            dir.path(),
            json!({"path": "f.xlsx", "operations": [
                {"op": "set_rows", "rows": [["n", 4], ["m", 6], ["t", "text"]]},
                {"op": "set_cells", "cells": {
                    "D1": "=SUM(B1:B2)*2-1", "D2": "=D1/4+ROUND(2.345,2)", "D3": "=IF(B1>3,AVERAGE(B1:B2),0)",
                    "D4": "=-2^2+10%*B2", "D5": "=MAX(B1:B3)+MIN(B1,B2)+COUNT(A1:B3)", "D6": "=SQRT(B1)+ABS(-3)+INT(2.9)",
                    "E1": "=Other!A1", "E2": "=A1+1", "E3": "=E4", "E4": "=E3", "E5": "=B1/0", "E6": "=UPPER(A1)"
                }}
            ]}),
        )
        .await
        .unwrap();
        // E1 (other sheet), E2 (text), E3/E4 (circular), E5 (division by zero), E6 (function): left for Excel.
        assert!(out.contains("(12 formula(s))") && out.contains("6 of 12 formula(s) have their result stored"), "{out}");
        let pkg = Package::read(&dir.path().join("f.xlsx")).unwrap();
        well_formed(&pkg);
        let sheet = pkg.get_str("xl/worksheets/sheet1.xml").unwrap();
        for (cell, f, v) in [
            ("D1", "SUM(B1:B2)*2-1", "19"),
            ("D2", "D1/4+ROUND(2.345,2)", "7.1"),
            ("D3", "IF(B1&gt;3,AVERAGE(B1:B2),0)", "5"),
            ("D4", "-2^2+10%*B2", "4.6"),
            ("D5", "MAX(B1:B3)+MIN(B1,B2)+COUNT(A1:B3)", "12"),
            ("D6", "SQRT(B1)+ABS(-3)+INT(2.9)", "7"),
        ] {
            assert!(sheet.contains(&format!("<c r=\"{cell}\"><f>{f}</f><v>{v}</v></c>")), "{cell}: {sheet}");
        }
        for cell in ["E1", "E2", "E3", "E4", "E5", "E6"] {
            assert!(sheet.contains(&format!("<c r=\"{cell}\"><f>")) && !sheet.contains(&format!("<c r=\"{cell}\"><f>Other!A1</f><v>")), "{cell}");
        }
        assert!(!sheet.contains("<f>A1+1</f><v>") && !sheet.contains("<f>E4</f><v>") && !sheet.contains("<f>B1/0</f><v>"), "{sheet}");
        assert!(pkg.get_str("xl/workbook.xml").unwrap().contains("fullCalcOnLoad=\"1\""));
        let shown = super::super::office::to_text(&dir.path().join("f.xlsx"), super::super::office::Kind::Sheet).unwrap();
        assert!(shown.contains("19") && shown.contains("7.1"), "{shown}");
    }

    #[tokio::test]
    async fn formulas_use_what_the_sheet_already_holds() {
        let dir = tempfile::tempdir().unwrap();
        call(dir.path(), json!({"path": "g.xlsx", "operations": [{"op": "set_rows", "rows": [[10], [20]]}, {"op": "set_cells", "cells": {"A3": "=SUM(A1:A2)"}}]}))
            .await
            .unwrap();
        // The second call changes A1, reads the stored A3 and an old formula that has a result.
        let out = call(dir.path(), json!({"path": "g.xlsx", "operations": [{"op": "set_cells", "cells": {"A1": 1, "B1": "=A1+A2", "B2": "=A3*2"}}]}))
            .await
            .unwrap();
        assert!(out.contains("stored in the file"), "{out}");
        let sheet = Package::read(&dir.path().join("g.xlsx")).unwrap().get_str("xl/worksheets/sheet1.xml").unwrap();
        assert!(sheet.contains("<f>A1+A2</f><v>21</v>") && sheet.contains("<f>A3*2</f><v>60</v>"), "{sheet}");
    }

    #[tokio::test]
    async fn creates_a_workbook_that_read_file_shows() {
        let dir = tempfile::tempdir().unwrap();
        let out = call(
            dir.path(),
            json!({"path": "book.xlsx", "operations": [
                {"op": "set_rows", "sheet": "Sales", "rows": [["Item", "Qty"], ["Pen", 3], ["Ink", 2.5]]},
                {"op": "set_cells", "sheet": "Sales", "cells": {"B4": "=SUM(B2:B3)", "A4": "Total", "D1": true}},
                {"op": "add_sheet", "name": "Notes"},
                {"op": "set_cells", "sheet": "notes", "cells": {"A1": "Ünï — ภาษาไทย"}}
            ]}),
        )
        .await
        .unwrap();
        assert!(out.starts_with("Created"), "{out}");
        assert!(out.contains("(1 formula(s))") && out.contains("added sheet(s) `Notes`"), "{out}");

        let path = dir.path().join("book.xlsx");
        let shown = super::super::office::to_text(&path, super::super::office::Kind::Sheet).unwrap();
        for want in ["Sales", "Pen", "2.5", "5.5", "Total", "Notes", "Ünï — ภาษาไทย"] {
            assert!(shown.contains(want), "missing {want}: {shown}");
        }
        let pkg = Package::read(&path).unwrap();
        well_formed(&pkg);
        assert!(pkg.get_str("xl/worksheets/sheet1.xml").unwrap().contains("<c r=\"B4\"><f>SUM(B2:B3)</f><v>5.5</v></c>"));
        assert!(pkg.get_str("xl/workbook.xml").unwrap().contains("fullCalcOnLoad=\"1\""));
        assert!(!dir.path().join(".book.xlsx.ant-tmp").exists());
    }

    #[tokio::test]
    async fn changes_an_existing_workbook_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        call(dir.path(), json!({"path": "b.xlsx", "operations": [{"op": "set_cells", "cells": {"A1": "keep", "B1": 1, "A2": "old"}}]}))
            .await
            .unwrap();
        // Something the tool knows nothing about, plus a stale calculation chain.
        let path = dir.path().join("b.xlsx");
        let mut pkg = Package::read(&path).unwrap();
        pkg.set("xl/media/logo.png", vec![0x89, b'P', b'N', b'G', 1, 2, 3]);
        pkg.set("xl/calcChain.xml", b"<calcChain/>".to_vec());
        let ct = pkg.get_str("[Content_Types].xml").unwrap().replace(
            "</Types>",
            "<Override PartName=\"/xl/calcChain.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml\"/></Types>",
        );
        pkg.set("[Content_Types].xml", ct.into_bytes());
        let rels = pkg.get_str("xl/_rels/workbook.xml.rels").unwrap().replace(
            "</Relationships>",
            "<Relationship Id=\"rId9\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain\" Target=\"calcChain.xml\"/></Relationships>",
        );
        pkg.set("xl/_rels/workbook.xml.rels", rels.into_bytes());
        pkg.write(&path).unwrap();

        let out = call(dir.path(), json!({"path": "b.xlsx", "operations": [{"op": "set_cells", "cells": {"A2": "new", "C1": "=A1&B1", "B1": null}}]}))
            .await
            .unwrap();
        assert!(out.starts_with("Updated") && out.contains("1 cleared"), "{out}");

        let pkg = Package::read(&path).unwrap();
        well_formed(&pkg);
        assert_eq!(pkg.get("xl/media/logo.png").unwrap(), [0x89, b'P', b'N', b'G', 1, 2, 3]);
        assert!(!pkg.contains("xl/calcChain.xml"));
        assert!(!pkg.get_str("[Content_Types].xml").unwrap().contains("calcChain"));
        assert!(!pkg.get_str("xl/_rels/workbook.xml.rels").unwrap().contains("calcChain"));
        let shown = super::super::office::to_text(&path, super::super::office::Kind::Sheet).unwrap();
        assert!(shown.contains("keep") && shown.contains("new") && !shown.contains("old"), "{shown}");
    }

    #[tokio::test]
    async fn says_what_went_wrong_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        call(dir.path(), json!({"path": "b.xlsx", "operations": [{"op": "set_cells", "sheet": "Data", "cells": {"A1": 1}}]})).await.unwrap();
        let before = std::fs::read(dir.path().join("b.xlsx")).unwrap();

        let fail = |ops: Value| {
            let dir = dir.path().to_owned();
            async move { call(&dir, json!({"path": "b.xlsx", "operations": ops})).await.unwrap_err().to_string() }
        };
        let e = fail(json!([{"op": "set_cells", "cells": {"A1": 2}}, {"op": "set_cells", "sheet": "Nope", "cells": {"A1": 1}}])).await;
        assert!(e.contains("operation 2") && e.contains("no sheet named `Nope`") && e.contains("`Data`"), "{e}");
        let e = fail(json!([{"op": "set_cells", "cells": {"1A": 1}}])).await;
        assert!(e.contains("not a cell address"), "{e}");
        let e = fail(json!([{"op": "add_sheet", "name": "data"}])).await;
        assert!(e.contains("already exists"), "{e}");
        let e = fail(json!([{"op": "add_sheet", "name": "a/b"}])).await;
        assert!(e.contains("can't contain"), "{e}");
        let e = fail(json!([{"op": "set_rows", "start": "XFD1", "rows": [[1, 2]]}])).await;
        assert!(e.contains("past the last column"), "{e}");
        let e = fail(json!([{"op": "set_cells"}])).await;
        assert!(e.contains("needs `cells`"), "{e}");
        let e = fail(json!([])).await;
        assert!(e.contains("empty"), "{e}");
        assert_eq!(std::fs::read(dir.path().join("b.xlsx")).unwrap(), before, "a failed call left the file as it was");

        let e = call(dir.path(), json!({"path": "b.csv", "operations": [{"op": "add_sheet", "name": "x"}]})).await.unwrap_err().to_string();
        assert!(e.contains("not an .xlsx file"), "{e}");
        let e = call(dir.path(), json!({"path": "b.xlsx", "operations": [{"op": "set_cells", "cells": {"A1": 1}, "bogus": 1}]})).await.unwrap_err().to_string();
        assert!(e.contains("bogus"), "{e}");
        std::fs::write(dir.path().join("junk.xlsx"), b"not a zip").unwrap();
        let e = call(dir.path(), json!({"path": "junk.xlsx", "operations": [{"op": "set_cells", "cells": {"A1": 1}}]})).await.unwrap_err().to_string();
        assert!(e.contains("not a readable Office file"), "{e}");
    }

    #[test]
    fn declares_the_write_so_the_policy_and_rewind_see_it() {
        let ctx = ToolContext::new("/work");
        let ops = XlsxEdit.operations(&json!({"path": "out/b.xlsx", "operations": []}), &ctx);
        assert!(matches!(ops.as_slice(), [Operation::Write(p)] if p.ends_with("b.xlsx")), "{ops:?}");
        assert!(!XlsxEdit.is_read_only());
    }
}
