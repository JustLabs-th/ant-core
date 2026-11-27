//! `docx_edit`: create a Word document or change one.
//!
//! An existing document is edited at the XML level: text is replaced run by
//! run (the formatting of the first run of a match is kept), new blocks go in
//! where asked, and everything else in the file (styles, headers, pictures,
//! comments, tracked changes) is written back as it was.

use std::ops::Range;

use async_trait::async_trait;
use quick_xml::Reader;
use quick_xml::events::Event;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::ooxml::{Package, xml_escape, xml_unsafe};
use super::{Tool, ToolContext, parse_input, path_op, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const MAX_OPS: usize = 200;
const MAX_BLOCKS: usize = 5_000;
const MAX_TEXT_CHARS: usize = 1_000_000;
const MAX_TABLE_COLS: usize = 63;

const DOC_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
const STYLES_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml";
const NUMBERING_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml";
const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the .docx file (created if missing).
    path: String,
    operations: Vec<Op>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Op {
    /// append | insert | replace_text | delete
    op: OpKind,
    /// append/insert: what to add.
    #[serde(default)]
    blocks: Option<Vec<Block>>,
    /// insert/delete: text found in exactly one paragraph.
    #[serde(default)]
    anchor: Option<String>,
    /// insert: after (default) or before the anchor paragraph.
    #[serde(default)]
    position: Option<Position>,
    /// replace_text: exact text; may span formatting changes.
    #[serde(default)]
    find: Option<String>,
    /// replace_text: the new text, may be empty.
    #[serde(default)]
    replace: Option<String>,
    /// replace_text: every occurrence (otherwise it must occur once).
    #[serde(default)]
    all: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum OpKind {
    Append,
    Insert,
    ReplaceText,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Position {
    After,
    Before,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Block {
    /// heading | paragraph | list | table | page_break
    #[serde(rename = "type")]
    kind: BlockKind,
    /// Heading/paragraph text; a newline is a line break.
    #[serde(default)]
    text: Option<String>,
    /// Paragraph pieces with their own bold/italic, instead of text.
    #[serde(default)]
    runs: Option<Vec<Run>>,
    /// Heading level 1-6.
    #[serde(default)]
    level: Option<u8>,
    /// left | center | right | justify
    #[serde(default)]
    align: Option<Align>,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    items: Option<Vec<String>>,
    /// List is numbered.
    #[serde(default)]
    ordered: Option<bool>,
    #[serde(default)]
    rows: Option<Vec<Vec<String>>>,
    /// Table: the first row is a bold header.
    #[serde(default)]
    header: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum BlockKind {
    Heading,
    Paragraph,
    List,
    Table,
    PageBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Align {
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Run {
    text: String,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DocxEdit;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidInput { tool: "docx_edit", message: message.into() }
}

fn damaged(e: impl std::fmt::Display) -> String {
    format!("the document XML is damaged: {e}")
}

fn is(local: &[u8], name: &str) -> bool {
    local == name.as_bytes()
}

// ---- styles and numbering ----

/// (style id, lower-cased style name) of every style in `styles.xml`.
fn style_names(xml: &str) -> Result<Vec<(String, String)>, String> {
    let mut r = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    loop {
        match r.read_event().map_err(damaged)? {
            Event::Eof => break,
            Event::Start(e) if is(e.local_name().as_ref(), "style") => {
                current = e.attributes().flatten().find(|a| a.key.local_name().as_ref() == b"styleId").and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()));
            }
            Event::Start(e) | Event::Empty(e) if is(e.local_name().as_ref(), "name") => {
                if let (Some(id), Some(v)) = (current.as_ref(), e.attributes().flatten().find(|a| a.key.local_name().as_ref() == b"val")) {
                    out.push((id.clone(), v.unescape_value().map(|v| v.to_lowercase()).unwrap_or_default()));
                }
            }
            Event::End(e) if is(e.local_name().as_ref(), "style") => current = None,
            _ => {}
        }
    }
    Ok(out)
}

fn new_styles_xml() -> String {
    format!(
        "{HEAD}<w:styles xmlns:w=\"{W_NS}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Calibri\" w:cs=\"Cordia New\"/><w:sz w:val=\"22\"/><w:szCs w:val=\"22\"/></w:rPr></w:rPrDefault>\
         <w:pPrDefault><w:pPr><w:spacing w:after=\"160\" w:line=\"259\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults>\
         <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style></w:styles>"
    )
}

/// The id of the paragraph style for a heading of `level`, adding the style to the document if it has none.
fn heading_style(pkg: &mut Package, level: u8) -> Result<String, String> {
    let mut xml = pkg.get_str("word/styles.xml").unwrap_or_else(new_styles_xml);
    let styles = style_names(&xml)?;
    let wanted = format!("heading {level}");
    if let Some((id, _)) = styles.iter().find(|(_, n)| *n == wanted) {
        return Ok(id.clone());
    }
    let mut id = format!("Heading{level}");
    if styles.iter().any(|(i, _)| *i == id) {
        id = format!("AntHeading{level}");
    }
    let size = match level {
        1 => 32,
        2 => 26,
        3 => 24,
        _ => 22,
    };
    let based = if styles.iter().any(|(i, _)| i == "Normal") { "<w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/>" } else { "" };
    let style = format!(
        "<w:style w:type=\"paragraph\" w:styleId=\"{id}\"><w:name w:val=\"heading {level}\"/>{based}<w:uiPriority w:val=\"9\"/><w:qFormat/>\
         <w:pPr><w:keepNext/><w:spacing w:before=\"240\" w:after=\"80\"/><w:outlineLvl w:val=\"{}\"/></w:pPr><w:rPr><w:b/><w:bCs/><w:sz w:val=\"{size}\"/><w:szCs w:val=\"{size}\"/></w:rPr></w:style>",
        level - 1
    );
    let at = xml.rfind("</w:styles>").ok_or("the document's styles part has no end")?;
    xml.insert_str(at, &style);
    pkg.set("word/styles.xml", xml.into_bytes());
    ensure_relationship(pkg, "styles", "styles.xml", STYLES_TYPE, "/word/styles.xml")?;
    Ok(id)
}

/// Makes sure the document part points at `target` (a part under `word/`) and the package declares its type.
fn ensure_relationship(pkg: &mut Package, kind: &str, target: &str, content_type: &str, part_name: &str) -> Result<(), String> {
    let rels_name = "word/_rels/document.xml.rels";
    let mut rels = pkg.get_str(rels_name).unwrap_or_else(|| {
        format!("{HEAD}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"></Relationships>")
    });
    if !rels.contains(&format!("Target=\"{target}\"")) {
        let id = (1..).map(|n| format!("rId{n}")).find(|id| !rels.contains(&format!("Id=\"{id}\""))).unwrap_or_default();
        let at = rels.rfind("</Relationships>").ok_or("the document relationships part has no end")?;
        rels.insert_str(at, &format!("<Relationship Id=\"{id}\" Type=\"{REL_NS}/{kind}\" Target=\"{target}\"/>"));
        pkg.set(rels_name, rels.into_bytes());
    }
    let mut ct = pkg.get_str("[Content_Types].xml").ok_or("the file has no [Content_Types].xml")?;
    if !ct.contains(&format!("PartName=\"{part_name}\"")) {
        let at = ct.rfind("</Types>").ok_or("[Content_Types].xml has no end")?;
        ct.insert_str(at, &format!("<Override PartName=\"{part_name}\" ContentType=\"{content_type}\"/>"));
        pkg.set("[Content_Types].xml", ct.into_bytes());
    }
    Ok(())
}

/// The numbering definitions lists use, and the `w:num` entries still to be written.
struct Numbering {
    bullet: u32,
    decimal: u32,
    next_num: u32,
    nums: String,
}

fn max_attr(xml: &str, prefix: &str) -> u32 {
    let mut max = 0;
    let mut rest = xml;
    while let Some(i) = rest.find(prefix) {
        rest = &rest[i + prefix.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        max = max.max(digits.parse().unwrap_or(0));
    }
    max
}

fn level_xml(format: &str, text: &str) -> String {
    format!(
        "<w:lvl w:ilvl=\"0\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{format}\"/><w:lvlText w:val=\"{text}\"/><w:lvlJc w:val=\"left\"/>\
         <w:pPr><w:ind w:left=\"720\" w:hanging=\"360\"/></w:pPr></w:lvl>"
    )
}

fn ensure_numbering(pkg: &mut Package) -> Result<Numbering, String> {
    let mut xml = pkg.get_str("word/numbering.xml").unwrap_or_else(|| format!("{HEAD}<w:numbering xmlns:w=\"{W_NS}\"></w:numbering>"));
    let abstract_max = if xml.contains("<w:abstractNum ") { max_attr(&xml, "w:abstractNumId=\"") + 1 } else { 0 };
    let (bullet, decimal) = (abstract_max, abstract_max + 1);
    let defs = format!(
        "<w:abstractNum w:abstractNumId=\"{bullet}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>{}</w:abstractNum>\
         <w:abstractNum w:abstractNumId=\"{decimal}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>{}</w:abstractNum>",
        level_xml("bullet", "\u{2022}"),
        level_xml("decimal", "%1.")
    );
    // Abstract definitions come before the numbered instances in the schema's order.
    let at = xml.find("<w:num ").or_else(|| xml.find("<w:numIdMacAtCleanup")).or_else(|| xml.rfind("</w:numbering>")).ok_or("the numbering part has no end")?;
    xml.insert_str(at, &defs);
    let next_num = max_attr(&xml, "<w:num w:numId=\"") + 1;
    pkg.set("word/numbering.xml", xml.into_bytes());
    ensure_relationship(pkg, "numbering", "numbering.xml", NUMBERING_TYPE, "/word/numbering.xml")?;
    Ok(Numbering { bullet, decimal, next_num, nums: String::new() })
}

/// Writes the `w:num` entries the lists of this call use.
fn finish_numbering(pkg: &mut Package, n: &Numbering) -> Result<(), String> {
    if n.nums.is_empty() {
        return Ok(());
    }
    let mut xml = pkg.get_str("word/numbering.xml").ok_or("the numbering part is missing")?;
    let at = xml.find("<w:numIdMacAtCleanup").or_else(|| xml.rfind("</w:numbering>")).ok_or("the numbering part has no end")?;
    xml.insert_str(at, &n.nums);
    pkg.set("word/numbering.xml", xml.into_bytes());
    Ok(())
}

// ---- building blocks ----

fn check_text(s: &str) -> Result<(), String> {
    if let Some(c) = xml_unsafe(s) {
        return Err(format!("text contains the control character U+{:04X}, which a document can't hold", c as u32));
    }
    Ok(())
}

fn runs_xml(text: &str, bold: bool, italic: bool) -> String {
    let mut props = String::new();
    if bold {
        props.push_str("<w:b/><w:bCs/>");
    }
    if italic {
        props.push_str("<w:i/><w:iCs/>");
    }
    let rpr = if props.is_empty() { String::new() } else { format!("<w:rPr>{props}</w:rPr>") };
    let mut out = String::new();
    for (li, line) in text.replace('\r', "").split('\n').enumerate() {
        if li > 0 {
            out.push_str(&format!("<w:r>{rpr}<w:br/></w:r>"));
        }
        for (ti, part) in line.split('\t').enumerate() {
            if ti > 0 {
                out.push_str(&format!("<w:r>{rpr}<w:tab/></w:r>"));
            }
            if !part.is_empty() {
                out.push_str(&format!("<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>", xml_escape(part)));
            }
        }
    }
    out
}

fn paragraph_xml(ppr: &str, runs: &str) -> String {
    if ppr.is_empty() { format!("<w:p>{runs}</w:p>") } else { format!("<w:p><w:pPr>{ppr}</w:pPr>{runs}</w:p>") }
}

fn align_xml(a: Option<Align>) -> &'static str {
    match a {
        Some(Align::Center) => "<w:jc w:val=\"center\"/>",
        Some(Align::Right) => "<w:jc w:val=\"right\"/>",
        Some(Align::Justify) => "<w:jc w:val=\"both\"/>",
        _ => "",
    }
}

fn table_xml(rows: &[Vec<String>], header: bool) -> Result<String, String> {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows.is_empty() || cols == 0 {
        return Err("a table needs at least one row with one cell".to_owned());
    }
    if cols > MAX_TABLE_COLS {
        return Err(format!("a table can have at most {MAX_TABLE_COLS} columns"));
    }
    let width = 9000 / cols;
    let border = |side: &str| format!("<w:{side} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"auto\"/>");
    let mut out = format!(
        "<w:tbl><w:tblPr><w:tblW w:w=\"5000\" w:type=\"pct\"/><w:tblBorders>{}{}{}{}{}{}</w:tblBorders><w:tblLayout w:type=\"autofit\"/></w:tblPr><w:tblGrid>{}</w:tblGrid>",
        border("top"),
        border("left"),
        border("bottom"),
        border("right"),
        border("insideH"),
        border("insideV"),
        format!("<w:gridCol w:w=\"{width}\"/>").repeat(cols)
    );
    for (ri, row) in rows.iter().enumerate() {
        let head = header && ri == 0;
        out.push_str(if head { "<w:tr><w:trPr><w:tblHeader/></w:trPr>" } else { "<w:tr>" });
        for ci in 0..cols {
            let text = row.get(ci).map(String::as_str).unwrap_or("");
            check_text(text)?;
            out.push_str(&format!("<w:tc><w:tcPr><w:tcW w:w=\"{width}\" w:type=\"dxa\"/></w:tcPr>{}</w:tc>", paragraph_xml("", &runs_xml(text, head, false))));
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl>");
    Ok(out)
}

#[derive(Default)]
struct Builder {
    numbering: Option<Numbering>,
    blocks: usize,
}

impl Builder {
    fn render(&mut self, pkg: &mut Package, blocks: &[Block]) -> Result<String, String> {
        let mut out = String::new();
        for (i, b) in blocks.iter().enumerate() {
            let at = |m: String| format!("block {}: {m}", i + 1);
            self.blocks += 1;
            if self.blocks > MAX_BLOCKS {
                return Err(at(format!("more than {MAX_BLOCKS} blocks in one call")));
            }
            let (bold, italic) = (b.bold.unwrap_or(false), b.italic.unwrap_or(false));
            let text_of = |b: &Block| -> Result<String, String> {
                match (&b.text, &b.runs) {
                    (Some(_), Some(_)) => Err("give `text` or `runs`, not both".to_owned()),
                    (Some(t), None) => {
                        check_text(t)?;
                        Ok(runs_xml(t, bold, italic))
                    }
                    (None, Some(runs)) => {
                        let mut s = String::new();
                        for r in runs {
                            check_text(&r.text)?;
                            s.push_str(&runs_xml(&r.text, bold || r.bold.unwrap_or(false), italic || r.italic.unwrap_or(false)));
                        }
                        Ok(s)
                    }
                    (None, None) => Err("it needs `text` (or `runs`)".to_owned()),
                }
            };
            match b.kind {
                BlockKind::Heading => {
                    let level = b.level.unwrap_or(1);
                    if !(1..=6).contains(&level) {
                        return Err(at("`level` is 1 to 6".to_owned()));
                    }
                    let id = heading_style(pkg, level).map_err(at)?;
                    let ppr = format!("<w:pStyle w:val=\"{}\"/>{}", xml_escape(&id), align_xml(b.align));
                    out.push_str(&paragraph_xml(&ppr, &text_of(b).map_err(at)?));
                }
                BlockKind::Paragraph => out.push_str(&paragraph_xml(align_xml(b.align), &text_of(b).map_err(at)?)),
                BlockKind::List => {
                    let items = b.items.as_ref().filter(|i| !i.is_empty()).ok_or_else(|| at("a list needs `items`".to_owned()))?;
                    if self.numbering.is_none() {
                        self.numbering = Some(ensure_numbering(pkg).map_err(at)?);
                    }
                    let Some(n) = self.numbering.as_mut() else { continue };
                    let ordered = b.ordered.unwrap_or(false);
                    let num_id = n.next_num;
                    n.next_num += 1;
                    let abs = if ordered { n.decimal } else { n.bullet };
                    n.nums.push_str(&format!(
                        "<w:num w:numId=\"{num_id}\"><w:abstractNumId w:val=\"{abs}\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"1\"/></w:lvlOverride></w:num>"
                    ));
                    for item in items {
                        check_text(item).map_err(at)?;
                        let ppr = format!("<w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"{num_id}\"/></w:numPr><w:spacing w:after=\"60\"/>");
                        out.push_str(&paragraph_xml(&ppr, &runs_xml(item, bold, italic)));
                    }
                }
                BlockKind::Table => {
                    let rows = b.rows.as_ref().ok_or_else(|| at("a table needs `rows`".to_owned()))?;
                    out.push_str(&table_xml(rows, b.header.unwrap_or(false)).map_err(at)?);
                    // A table is never the last thing in a cell or the body, and this keeps the next block off its edge.
                    out.push_str("<w:p/>");
                }
                BlockKind::PageBreak => out.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>"),
            }
        }
        Ok(out)
    }
}

// ---- finding text in the document ----

/// A paragraph of the body that is not inside another paragraph (a text box, say).
#[derive(Debug, Clone)]
struct Para {
    range: Range<usize>,
    in_table: bool,
}

fn paragraphs(xml: &str) -> Result<Vec<Para>, String> {
    let mut r = Reader::from_str(xml);
    let mut out = Vec::new();
    let (mut depth, mut cells) = (0usize, 0usize);
    let mut start = 0usize;
    let mut in_table = false;
    loop {
        let before = r.buffer_position() as usize;
        match r.read_event().map_err(damaged)? {
            Event::Eof => break,
            Event::Start(e) => match e.local_name().as_ref() {
                b"tc" => cells += 1,
                b"p" => {
                    if depth == 0 {
                        start = before;
                        in_table = cells > 0;
                    }
                    depth += 1;
                }
                _ => {}
            },
            Event::Empty(e) if depth == 0 && is(e.local_name().as_ref(), "p") => {
                out.push(Para { range: before..r.buffer_position() as usize, in_table: cells > 0 });
            }
            Event::End(e) => match e.local_name().as_ref() {
                b"tc" => cells = cells.saturating_sub(1),
                b"p" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        out.push(Para { range: start..r.buffer_position() as usize, in_table });
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(out)
}

/// What a paragraph is made of, for matching text across its runs.
#[derive(Debug)]
enum Piece {
    Text { tag: Range<usize>, content: Range<usize>, text: String },
    /// A tab, a line break, a field, a picture: part of the paragraph's text that is not text of a run.
    Mark(char),
}

fn pieces(p: &str) -> Result<Vec<Piece>, String> {
    let mut r = Reader::from_str(p);
    let mut out = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut depth = 0usize;
    let mut open_t: Option<(Range<usize>, usize)> = None;
    // Children of a run that are not text and not worth a mark.
    let quiet = |n: &[u8]| matches!(n, b"rPr" | b"t" | b"delText" | b"lastRenderedPageBreak" | b"proofErr");
    loop {
        let before = r.buffer_position() as usize;
        match r.read_event().map_err(damaged)? {
            Event::Eof => break,
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_vec();
                if name == b"p" {
                    depth += 1;
                } else if depth == 1 && name == b"t" && stack.last().is_some_and(|p| p == b"r") {
                    let end = r.buffer_position() as usize;
                    open_t = Some((before..end, end));
                } else if depth == 1 && stack.last().is_some_and(|p| p == b"r") && !quiet(&name) {
                    out.push(Piece::Mark(if name == b"br" || name == b"cr" { '\n' } else { '\u{fffc}' }));
                }
                stack.push(name);
            }
            Event::Empty(e) => {
                let name = e.local_name().as_ref().to_vec();
                if depth == 1 && stack.last().is_some_and(|p| p == b"r") && !quiet(&name) {
                    out.push(Piece::Mark(match name.as_slice() {
                        b"tab" => '\t',
                        b"br" | b"cr" => '\n',
                        _ => '\u{fffc}',
                    }));
                }
            }
            Event::End(e) => {
                let name = e.local_name().as_ref().to_vec();
                stack.pop();
                if name == b"p" {
                    depth = depth.saturating_sub(1);
                } else if depth == 1 && name == b"t" {
                    if let Some((tag, cs)) = open_t.take() {
                        let raw = &p[cs..before];
                        let text = quick_xml::escape::unescape(raw).map_err(damaged)?.into_owned();
                        out.push(Piece::Text { tag, content: cs..before, text });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn plain_text(pieces: &[Piece]) -> String {
    pieces
        .iter()
        .map(|p| match p {
            Piece::Text { text, .. } => text.clone(),
            Piece::Mark(c) => c.to_string(),
        })
        .collect()
}

/// The characters of a paragraph and the text piece each one belongs to (none for a mark).
fn chars_of(pieces: &[Piece]) -> (Vec<char>, Vec<Option<usize>>) {
    let (mut chars, mut owner) = (Vec::new(), Vec::new());
    for (i, p) in pieces.iter().enumerate() {
        match p {
            Piece::Text { text, .. } => {
                for c in text.chars() {
                    chars.push(c);
                    owner.push(Some(i));
                }
            }
            Piece::Mark(c) => {
                chars.push(*c);
                owner.push(None);
            }
        }
    }
    (chars, owner)
}

/// Start indexes of the non-overlapping occurrences of `needle` in `hay`.
fn find_all(hay: &[char], needle: &[char]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while !needle.is_empty() && i + needle.len() <= hay.len() {
        if hay[i..i + needle.len()] == *needle {
            out.push(i);
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Occurrences in a paragraph that can be replaced, and those that can't (they cross a tab, a line break, a field or a picture).
fn count_matches(p: &str, find: &[char]) -> Result<(usize, usize), String> {
    let pieces = pieces(p)?;
    let (chars, owner) = chars_of(&pieces);
    let (mut ok, mut skipped) = (0, 0);
    for s in find_all(&chars, find) {
        if owner[s..s + find.len()].iter().any(Option::is_none) {
            skipped += 1;
        } else {
            ok += 1;
        }
    }
    Ok((ok, skipped))
}

/// The paragraph with `find` replaced. The replacement takes the formatting of the run where the match starts.
fn replace_in_paragraph(p: &str, find: &[char], replace: &str) -> Result<String, String> {
    let pieces = pieces(p)?;
    let (chars, owner) = chars_of(&pieces);
    let mut new_text: Vec<Option<String>> = pieces.iter().map(|_| None).collect();
    let mut keep = vec![true; chars.len()];
    // Where each replaced occurrence starts.
    let mut starts: Vec<usize> = Vec::new();
    for s in find_all(&chars, find) {
        let range = s..s + find.len();
        if owner[range.clone()].iter().any(Option::is_none) {
            continue;
        }
        for k in range {
            keep[k] = false;
        }
        starts.push(s);
    }
    if starts.is_empty() {
        return Ok(p.to_owned());
    }
    for (i, c) in chars.iter().enumerate() {
        let Some(pi) = owner[i] else { continue };
        let slot = new_text[pi].get_or_insert_with(String::new);
        if starts.contains(&i) {
            slot.push_str(replace);
        }
        if keep[i] {
            slot.push(*c);
        }
    }
    let mut out = p.to_owned();
    for (i, piece) in pieces.iter().enumerate().rev() {
        let (Piece::Text { tag, content, text }, Some(new)) = (piece, new_text[i].as_ref()) else { continue };
        if new == text {
            continue;
        }
        out.replace_range(content.clone(), &xml_escape(new));
        if !out[tag.clone()].contains("xml:space") {
            out.insert_str(tag.start + "<w:t".len(), " xml:space=\"preserve\"");
        }
    }
    Ok(out)
}

/// Where new content at the end of the body goes: before the body's own section properties, which come last.
fn body_insert_point(doc: &str) -> Result<usize, String> {
    let end = doc.rfind("</w:body>").ok_or("the document has no body")?;
    let tail = &doc[..end];
    if let Some(at) = rfind_tag(tail, "w:sectPr") {
        let tag_end = tail[at..].find('>').map(|j| at + j);
        let closes_at = match tag_end {
            Some(j) if tail[..j].ends_with('/') => Some(j + 1),
            Some(_) => tail[at..].find("</w:sectPr>").map(|j| at + j + "</w:sectPr>".len()),
            None => None,
        };
        // Section properties inside a paragraph are not the body's: those are followed by more content.
        if closes_at.is_some_and(|c| tail[c..].trim().is_empty()) {
            return Ok(at);
        }
    }
    Ok(end)
}

/// The last `<name ...>` or `<name/>` start in `s`, not a longer name that begins with it.
fn rfind_tag(s: &str, name: &str) -> Option<usize> {
    let open = format!("<{name}");
    let mut end = s.len();
    while let Some(i) = s[..end].rfind(&open) {
        match s[i + open.len()..].chars().next() {
            Some('>' | ' ' | '/' | '\n' | '\r' | '\t') => return Some(i),
            _ => end = i,
        }
    }
    None
}

// ---- the package ----

fn new_package() -> Package {
    let part = |name: &str, body: String| (name.to_owned(), format!("{HEAD}{body}").into_bytes());
    Package::new(vec![
        part(
            "[Content_Types].xml",
            format!(
                "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                 <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                 <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                 <Override PartName=\"/word/document.xml\" ContentType=\"{DOC_TYPE}\"/>\
                 <Override PartName=\"/word/styles.xml\" ContentType=\"{STYLES_TYPE}\"/></Types>"
            ),
        ),
        part(
            "_rels/.rels",
            format!("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL_NS}/officeDocument\" Target=\"word/document.xml\"/></Relationships>"),
        ),
        part(
            "word/document.xml",
            format!(
                "<w:document xmlns:w=\"{W_NS}\" xmlns:r=\"{REL_NS}\"><w:body><w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
                 <w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"708\" w:footer=\"708\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>"
            ),
        ),
        part(
            "word/_rels/document.xml.rels",
            format!("<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"{REL_NS}/styles\" Target=\"styles.xml\"/></Relationships>"),
        ),
        ("word/styles.xml".to_owned(), new_styles_xml().into_bytes()),
    ])
}

#[derive(Debug, Default)]
struct Summary {
    blocks: usize,
    replaced: usize,
    skipped: usize,
    deleted: usize,
}

fn text_arg<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str, String> {
    v.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| format!("{what} is required and can't be empty"))
}

/// The one paragraph that contains `anchor`.
fn find_anchor(doc: &str, anchor: &str) -> Result<Para, String> {
    let mut hits = Vec::new();
    for p in paragraphs(doc)? {
        if plain_text(&pieces(&doc[p.range.clone()])?).contains(anchor) {
            hits.push(p);
        }
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(format!("no paragraph contains `{}`; text split by a tab, a line break or a field can't be used as an anchor", super::truncate_chars(anchor, 60))),
        n => Err(format!("{n} paragraphs contain `{}`; use a longer anchor that appears once", super::truncate_chars(anchor, 60))),
    }
}

fn apply(pkg: &mut Package, ops: &[Op]) -> Result<Summary, String> {
    let mut doc = pkg.get_str("word/document.xml").ok_or("it has no word/document.xml, so it is not a Word document")?;
    if !doc.contains("<w:document") || !doc.contains("<w:body") {
        return Err("the document uses XML names this tool does not edit".to_owned());
    }
    let mut b = Builder::default();
    let mut sum = Summary::default();
    for (i, op) in ops.iter().enumerate() {
        let at = |m: String| format!("operation {}: {m}", i + 1);
        match op.op {
            OpKind::Append | OpKind::Insert => {
                let blocks = op.blocks.as_ref().filter(|b| !b.is_empty()).ok_or_else(|| at("`blocks` is required and can't be empty".into()))?;
                let before = b.blocks;
                let xml = b.render(pkg, blocks).map_err(at)?;
                let point = if op.op == OpKind::Append {
                    body_insert_point(&doc).map_err(at)?
                } else {
                    let anchor = text_arg(&op.anchor, "`anchor`").map_err(at)?;
                    let p = find_anchor(&doc, anchor).map_err(at)?;
                    match op.position.unwrap_or(Position::After) {
                        Position::After => p.range.end,
                        Position::Before => p.range.start,
                    }
                };
                doc.insert_str(point, &xml);
                sum.blocks += b.blocks - before;
            }
            OpKind::ReplaceText => {
                let find = text_arg(&op.find, "`find`").map_err(at)?;
                let replace = op.replace.as_deref().ok_or_else(|| at("`replace` is required (use \"\" to delete the text)".into()))?;
                check_text(replace).map_err(at)?;
                if replace.contains(['\n', '\t', '\r']) {
                    return Err(at("`replace` can't contain a line break or tab; replace the text, then insert a paragraph".into()));
                }
                let needle: Vec<char> = find.chars().collect();
                let paras = paragraphs(&doc).map_err(at)?;
                let (mut ok, mut skipped) = (0, 0);
                let mut hits = Vec::new();
                for p in &paras {
                    let (o, s) = count_matches(&doc[p.range.clone()], &needle).map_err(at)?;
                    if o > 0 {
                        hits.push(p.clone());
                    }
                    ok += o;
                    skipped += s;
                }
                if ok == 0 {
                    let why = if skipped > 0 { format!(" ({skipped} occurrence(s) run across a tab, line break, field or picture and can't be replaced)") } else { String::new() };
                    return Err(at(format!("`{}` was not found{why}; the text must match exactly, including case", super::truncate_chars(find, 60))));
                }
                if ok > 1 && !op.all.unwrap_or(false) {
                    return Err(at(format!("`{}` occurs {ok} times; set `all` to replace every one, or use a longer text that occurs once", super::truncate_chars(find, 60))));
                }
                for p in hits.iter().rev() {
                    let new = replace_in_paragraph(&doc[p.range.clone()], &needle, replace).map_err(at)?;
                    doc.replace_range(p.range.clone(), &new);
                }
                sum.replaced += ok;
                sum.skipped += skipped;
            }
            OpKind::Delete => {
                let anchor = text_arg(&op.anchor, "`anchor`").map_err(at)?;
                let p = find_anchor(&doc, anchor).map_err(at)?;
                if p.in_table {
                    return Err(at("that paragraph is inside a table; replace its text instead".into()));
                }
                if doc[p.range.clone()].contains("<w:sectPr") {
                    return Err(at("that paragraph carries a section break, so it is not deleted".into()));
                }
                doc.replace_range(p.range, "");
                sum.deleted += 1;
            }
        }
        if doc.len() > MAX_TEXT_CHARS * 8 {
            return Err(at("the document has become too large".into()));
        }
    }
    pkg.set("word/document.xml", doc.into_bytes());
    if let Some(n) = &b.numbering {
        finish_numbering(pkg, n)?;
    }
    Ok(sum)
}

fn run(path: &std::path::Path, ops: &[Op]) -> Result<String, String> {
    let existed = path.exists();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (mut pkg, created) = if existed {
        (Package::read(path)?, false)
    } else if ext == "docx" {
        (new_package(), true)
    } else {
        return Err("a new document must be a .docx file".to_owned());
    };
    let sum = apply(&mut pkg, ops)?;
    pkg.write(path)?;

    let mut parts = Vec::new();
    if sum.blocks > 0 {
        parts.push(format!("{} block(s) added", sum.blocks));
    }
    if sum.replaced > 0 {
        parts.push(format!("{} replacement(s)", sum.replaced));
    }
    if sum.deleted > 0 {
        parts.push(format!("{} paragraph(s) deleted", sum.deleted));
    }
    let mut out = format!("{} `{}`: {}.", if created { "Created" } else { "Updated" }, path.display(), parts.join(", "));
    if sum.skipped > 0 {
        out.push_str(&format!(" {} occurrence(s) run across a tab, line break, field or picture and were left as they are.", sum.skipped));
    }
    Ok(out)
}

#[async_trait]
impl Tool for DocxEdit {
    fn name(&self) -> &'static str {
        "docx_edit"
    }

    fn description(&self) -> &'static str {
        "Create or edit a Word .docx: append or insert blocks (heading, paragraph, list, table,          page_break), replace_text (exact match, works across formatting changes), delete a paragraph.          Everything else in the file is kept. Read the file first. Only the body is searched, not          headers, footers or footnotes."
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
        if !matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("docx" | "docm")) {
            return Err(invalid(format!("`{}` is not a .docx file; other document formats can't be edited", path.display())));
        }
        if input.operations.is_empty() || input.operations.len() > MAX_OPS {
            return Err(invalid(format!("`operations` must have 1 to {MAX_OPS} entries")));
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

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// A document whose body is `body`, with the parts of a minimal Word file and anything in `extra`.
    fn doc_with(body: &str, extra: &[(&str, &str)]) -> Package {
        let mut pkg = new_package();
        pkg.set(
            "word/document.xml",
            format!("{HEAD}<w:document xmlns:w=\"{W_NS}\"><w:body>{body}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/></w:sectPr></w:body></w:document>").into_bytes(),
        );
        for (name, data) in extra {
            pkg.set(name, data.as_bytes().to_vec());
        }
        pkg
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
        DocxEdit.call(v, &ToolContext::new(dir)).await
    }

    fn shown(path: &std::path::Path) -> String {
        super::super::office::to_text(path, super::super::office::Kind::Word).unwrap()
    }

    #[test]
    fn replaces_text_that_spans_runs_and_keeps_the_first_formatting() {
        let p = "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello wor</w:t></w:r><w:r><w:t>ld &amp; more</w:t></w:r><w:r><w:t xml:space=\"preserve\"> end</w:t></w:r></w:p>";
        let out = replace_in_paragraph(p, &chars("world & more"), "there <b>").unwrap();
        assert_eq!(
            out,
            "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">Hello there &lt;b&gt;</w:t></w:r><w:r><w:t xml:space=\"preserve\"></w:t></w:r><w:r><w:t xml:space=\"preserve\"> end</w:t></w:r></w:p>"
        );
        // Several occurrences, one of them split between runs.
        let p = "<w:p><w:r><w:t>ab a</w:t></w:r><w:r><w:t>b ab</w:t></w:r></w:p>";
        let out = replace_in_paragraph(p, &chars("ab"), "X").unwrap();
        assert_eq!(plain_text(&pieces(&out).unwrap()), "X X X");
        assert_eq!(count_matches(p, &chars("ab")).unwrap(), (3, 0));
    }

    #[test]
    fn a_match_across_a_tab_or_a_field_is_left_alone() {
        let p = "<w:p><w:r><w:t>a</w:t><w:tab/><w:t>b</w:t></w:r><w:r><w:t>c</w:t><w:fldChar w:fldCharType=\"begin\"/><w:t>d</w:t></w:r></w:p>";
        assert_eq!(count_matches(p, &chars("a\tb")).unwrap(), (0, 1));
        // Text on either side of a field is not one run of text: "cd" is not there.
        assert_eq!(count_matches(p, &chars("cd")).unwrap(), (0, 0));
        assert_eq!(count_matches(p, &chars("c\u{fffc}d")).unwrap(), (0, 1));
        assert_eq!(replace_in_paragraph(p, &chars("a\tb"), "X").unwrap(), p);
        // A tab stop in the paragraph properties is not a tab in the text.
        let p = "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\" w:pos=\"720\"/></w:tabs></w:pPr><w:r><w:t>ab</w:t></w:r></w:p>";
        assert_eq!(plain_text(&pieces(p).unwrap()), "ab");
    }

    #[test]
    fn text_inside_a_nested_paragraph_is_not_part_of_the_outer_one() {
        let doc = "<w:body><w:p><w:r><w:t>outer</w:t><w:pict><w:txbxContent><w:p><w:r><w:t>inner</w:t></w:r></w:p></w:txbxContent></w:pict></w:r></w:p></w:body>";
        let paras = paragraphs(doc).unwrap();
        assert_eq!(paras.len(), 1);
        assert_eq!(plain_text(&pieces(&doc[paras[0].range.clone()]).unwrap()), "outer\u{fffc}");
    }

    #[test]
    fn the_end_of_the_body_is_before_its_own_section_properties() {
        let doc = "<w:body><w:p><w:pPr><w:sectPr><w:pgSz/></w:sectPr></w:pPr></w:p><w:p/><w:sectPr><w:pgSz/></w:sectPr></w:body>";
        let at = body_insert_point(doc).unwrap();
        assert!(doc[at..].starts_with("<w:sectPr><w:pgSz/></w:sectPr></w:body>"));
        // No section properties of its own: the end of the body.
        let doc = "<w:body><w:p><w:pPr><w:sectPr/></w:pPr></w:p></w:body>";
        assert_eq!(body_insert_point(doc).unwrap(), doc.find("</w:body>").unwrap());
        // A longer name that begins the same way is not it.
        assert_eq!(rfind_tag("<w:sectPrChange/><w:sectPr/>", "w:sectPr"), Some("<w:sectPrChange/>".len()));
        assert_eq!(rfind_tag("<w:sectPrChange/>", "w:sectPr"), None);
    }

    #[tokio::test]
    async fn creates_a_document_with_every_kind_of_block() {
        let dir = tempfile::tempdir().unwrap();
        let out = call(
            dir.path(),
            json!({"path": "r.docx", "operations": [{"op": "append", "blocks": [
                {"type": "heading", "level": 1, "text": "Quarterly report"},
                {"type": "paragraph", "text": "Intro line one.\nLine two."},
                {"type": "paragraph", "runs": [{"text": "Note: ", "bold": true}, {"text": "see "}, {"text": "below", "italic": true}], "align": "justify"},
                {"type": "heading", "level": 2, "text": "ภาษาไทย & <symbols>"},
                {"type": "list", "items": ["alpha", "beta"]},
                {"type": "list", "items": ["one", "two", "three"], "ordered": true},
                {"type": "table", "rows": [["Name", "Qty"], ["Pen", "3"], ["Ink"]], "header": true},
                {"type": "page_break"},
                {"type": "paragraph", "text": "Last", "align": "center"}
            ]}]}),
        )
        .await
        .unwrap();
        assert!(out.starts_with("Created") && out.contains("9 block(s)"), "{out}");

        let path = dir.path().join("r.docx");
        let text = shown(&path);
        for want in ["Quarterly report", "Intro line one.", "Note: ", "ภาษาไทย & <symbols>", "alpha", "beta", "three", "| Name | Qty |", "| Pen | 3 |", "Last"] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        let pkg = Package::read(&path).unwrap();
        well_formed(&pkg);
        let doc = pkg.get_str("word/document.xml").unwrap();
        assert!(doc.contains("<w:pStyle w:val=\"Heading1\"/>") && doc.contains("<w:pStyle w:val=\"Heading2\"/>"));
        assert!(doc.find("Quarterly").unwrap() < doc.find("<w:sectPr>").unwrap(), "content goes before the section properties");
        assert!(pkg.get_str("word/styles.xml").unwrap().contains("w:styleId=\"Heading2\""));
        let numbering = pkg.get_str("word/numbering.xml").unwrap();
        assert_eq!(numbering.matches("<w:abstractNum ").count(), 2);
        assert!(numbering.find("</w:abstractNum><w:num ").is_some(), "abstract definitions come first");
        assert_eq!(numbering.matches("<w:num ").count(), 2, "one numbering instance per list");
        assert!(pkg.get_str("word/_rels/document.xml.rels").unwrap().contains("numbering.xml"));
        assert!(pkg.get_str("[Content_Types].xml").unwrap().contains("/word/numbering.xml"));
        assert!(!dir.path().join(".r.docx.ant-tmp").exists());
    }

    #[tokio::test]
    async fn adds_lists_to_a_document_that_already_has_numbering() {
        let dir = tempfile::tempdir().unwrap();
        let numbering = format!(
            "{HEAD}<w:numbering xmlns:w=\"{W_NS}\"><w:abstractNum w:abstractNumId=\"5\"><w:lvl w:ilvl=\"0\"/></w:abstractNum><w:num w:numId=\"7\"><w:abstractNumId w:val=\"5\"/></w:num><w:numIdMacAtCleanup w:val=\"7\"/></w:numbering>"
        );
        let pkg = doc_with("<w:p><w:r><w:t>existing</w:t></w:r></w:p>", &[("word/numbering.xml", &numbering)]);
        pkg.write(&dir.path().join("n.docx")).unwrap();
        call(dir.path(), json!({"path": "n.docx", "operations": [{"op": "append", "blocks": [{"type": "list", "items": ["x"]}]}]})).await.unwrap();
        let n = Package::read(&dir.path().join("n.docx")).unwrap().get_str("word/numbering.xml").unwrap();
        well_formed(&Package::read(&dir.path().join("n.docx")).unwrap());
        assert!(n.contains("w:abstractNumId=\"6\"") && n.contains("w:abstractNumId=\"7\""), "{n}");
        assert!(n.contains("<w:num w:numId=\"8\">"), "{n}");
        let (abs_end, first_num, nums_end, cleanup) = (n.rfind("</w:abstractNum>").unwrap(), n.find("<w:num ").unwrap(), n.rfind("</w:num>").unwrap(), n.find("<w:numIdMacAtCleanup").unwrap());
        assert!(abs_end < first_num && nums_end < cleanup, "schema order kept: {n}");
    }

    #[tokio::test]
    async fn uses_the_documents_own_heading_style() {
        let dir = tempfile::tempdir().unwrap();
        let styles = format!("{HEAD}<w:styles xmlns:w=\"{W_NS}\"><w:style w:type=\"paragraph\" w:styleId=\"1\"><w:name w:val=\"heading 1\"/></w:style><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style></w:styles>");
        doc_with("", &[("word/styles.xml", &styles)]).write(&dir.path().join("s.docx")).unwrap();
        call(dir.path(), json!({"path": "s.docx", "operations": [{"op": "append", "blocks": [{"type": "heading", "text": "T"}, {"type": "heading", "level": 3, "text": "U"}]}]})).await.unwrap();
        let pkg = Package::read(&dir.path().join("s.docx")).unwrap();
        let doc = pkg.get_str("word/document.xml").unwrap();
        assert!(doc.contains("<w:pStyle w:val=\"1\"/>") && doc.contains("<w:pStyle w:val=\"Heading3\"/>"), "{doc}");
        let styles = pkg.get_str("word/styles.xml").unwrap();
        assert_eq!(styles.matches("w:styleId=\"1\"").count(), 1, "the existing style was not added again");
    }

    #[tokio::test]
    async fn edits_an_existing_document_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let body = "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Dear Mr. Smi</w:t></w:r><w:r><w:t>th,</w:t></w:r></w:p>\
                    <w:p><w:r><w:t>Pay Mr. Smith and Mr. Smith Jr.</w:t></w:r></w:p>\
                    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell Smith</w:t></w:r></w:p></w:tc></w:tr></w:tbl>\
                    <w:p><w:r><w:t>Closing</w:t></w:r></w:p>";
        let mut pkg = doc_with(body, &[("word/media/logo.png", "PNG")]);
        pkg.set("word/header1.xml", b"<w:hdr>Smith</w:hdr>".to_vec());
        pkg.write(&dir.path().join("e.docx")).unwrap();
        let p = dir.path().join("e.docx");

        // Not unique without `all`; nothing changes.
        let e = call(dir.path(), json!({"path": "e.docx", "operations": [{"op": "replace_text", "find": "Smith", "replace": "Jones"}]})).await.unwrap_err().to_string();
        assert!(e.contains("occurs 4 times") && e.contains("`all`"), "{e}");
        let e = call(dir.path(), json!({"path": "e.docx", "operations": [{"op": "replace_text", "find": "smith", "replace": "x"}]})).await.unwrap_err().to_string();
        assert!(e.contains("was not found") && e.contains("case"), "{e}");

        let out = call(
            dir.path(),
            json!({"path": "e.docx", "operations": [
                {"op": "replace_text", "find": "Mr. Smith", "replace": "Ms. Jones", "all": true},
                {"op": "replace_text", "find": "Closing", "replace": "Regards"},
                {"op": "insert", "anchor": "Closing".replace("Closing", "Regards"), "position": "before", "blocks": [{"type": "paragraph", "text": "Before closing"}]},
                {"op": "insert", "anchor": "Pay Ms.", "blocks": [{"type": "table", "rows": [["a", "b"]]}]},
                {"op": "delete", "anchor": "Before closing"}
            ]}),
        )
        .await
        .unwrap();
        // Three "Mr. Smith" (one split between runs) and "Closing"; a paragraph and a table added; one paragraph removed.
        assert!(out.contains("4 replacement(s)") && out.contains("1 paragraph(s) deleted") && out.contains("2 block(s) added"), "{out}");

        let pkg = Package::read(&p).unwrap();
        well_formed(&pkg);
        assert_eq!(pkg.get("word/media/logo.png").unwrap(), b"PNG");
        assert_eq!(pkg.get_str("word/header1.xml").unwrap(), "<w:hdr>Smith</w:hdr>");
        let doc = pkg.get_str("word/document.xml").unwrap();
        // The match started in the bold run, so the new text is bold; the comma stays in its own run.
        assert!(doc.contains("<w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">Dear Ms. Jones</w:t></w:r><w:r><w:t xml:space=\"preserve\">,</w:t>"), "{doc}");
        assert!(doc.contains("Pay Ms. Jones and Ms. Jones Jr.") && doc.contains("Cell Smith"));
        let pay = doc.find("Pay Ms.").unwrap();
        let table = doc.find("<w:tbl><w:tblPr>").unwrap();
        let closing = doc.find("Regards").unwrap();
        assert!(pay < table && table < doc.find("Cell Smith").unwrap() && doc.find("Cell Smith").unwrap() < closing, "{doc}");
        assert!(!doc.contains("Before closing"));
    }

    #[tokio::test]
    async fn anchors_must_name_one_paragraph_and_tables_are_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let body = "<w:p><w:r><w:t>same</w:t></w:r></w:p><w:p><w:r><w:t>same again</w:t></w:r></w:p>\
                    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>in a cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>";
        doc_with(body, &[]).write(&dir.path().join("a.docx")).unwrap();
        let before = std::fs::read(dir.path().join("a.docx")).unwrap();
        let fail = |ops: Value| {
            let dir = dir.path().to_owned();
            async move { call(&dir, json!({"path": "a.docx", "operations": ops})).await.unwrap_err().to_string() }
        };
        let e = fail(json!([{"op": "insert", "anchor": "same", "blocks": [{"type": "paragraph", "text": "x"}]}])).await;
        assert!(e.contains("2 paragraphs contain"), "{e}");
        let e = fail(json!([{"op": "insert", "anchor": "nothing here", "blocks": [{"type": "paragraph", "text": "x"}]}])).await;
        assert!(e.contains("no paragraph contains"), "{e}");
        let e = fail(json!([{"op": "delete", "anchor": "in a cell"}])).await;
        assert!(e.contains("inside a table"), "{e}");
        let e = fail(json!([{"op": "append", "blocks": [{"type": "paragraph", "text": "ok"}]}, {"op": "replace_text", "find": "zzz", "replace": "y"}])).await;
        assert!(e.contains("operation 2"), "{e}");
        let e = fail(json!([{"op": "replace_text", "find": "same again", "replace": "a\nb"}])).await;
        assert!(e.contains("line break"), "{e}");
        let e = fail(json!([{"op": "append", "blocks": [{"type": "heading", "level": 9, "text": "x"}]}])).await;
        assert!(e.contains("1 to 6"), "{e}");
        let e = fail(json!([{"op": "append", "blocks": [{"type": "paragraph"}]}])).await;
        assert!(e.contains("needs `text`"), "{e}");
        let e = fail(json!([{"op": "append", "blocks": [{"type": "paragraph", "text": "a\u{1}"}]}])).await;
        assert!(e.contains("control character"), "{e}");
        let e = fail(json!([{"op": "append", "blocks": [{"type": "table", "rows": []}]}])).await;
        assert!(e.contains("at least one row"), "{e}");
        let e = fail(json!([{"op": "append"}])).await;
        assert!(e.contains("`blocks` is required"), "{e}");
        assert_eq!(std::fs::read(dir.path().join("a.docx")).unwrap(), before, "a failed call left the file as it was");

        let e = call(dir.path(), json!({"path": "a.txt", "operations": [{"op": "append", "blocks": []}]})).await.unwrap_err().to_string();
        assert!(e.contains("not a .docx file"), "{e}");
        let e = call(dir.path(), json!({"path": "a.docx", "operations": []})).await.unwrap_err().to_string();
        assert!(e.contains("1 to"), "{e}");
    }

    #[test]
    fn declares_the_write_so_the_policy_and_rewind_see_it() {
        let ctx = ToolContext::new("/work");
        let ops = DocxEdit.operations(&json!({"path": "out/r.docx", "operations": []}), &ctx);
        assert!(matches!(ops.as_slice(), [Operation::Write(p)] if p.ends_with("r.docx")), "{ops:?}");
        assert!(!DocxEdit.is_read_only());
    }
}
