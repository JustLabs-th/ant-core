//! Office documents as text, so `read_file` can show them to the model:
//! Word (`.docx`) as Markdown paragraphs, headings, lists and tables;
//! PowerPoint (`.pptx`) slide by slide with speaker notes; spreadsheets
//! (`.xlsx`, `.xlsm`, `.xls`, `.ods`) sheet by sheet as tables of the
//! computed values. Read-only. Pictures are not shown.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;

use calamine::{Data, Reader};
use quick_xml::events::{BytesStart, Event};

/// Rows shown per sheet before the rest is left out.
const MAX_SHEET_ROWS: usize = 2000;
const MAX_CELL_CHARS: usize = 200;

/// The kind of document, from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Word,
    Slides,
    Sheet,
    /// `.doc` / `.ppt`: the old binary formats, not supported.
    Legacy,
}

pub(crate) fn kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "docx" | "docm" => Kind::Word,
        "pptx" | "pptm" => Kind::Slides,
        "xlsx" | "xlsm" | "xls" | "xlsb" | "ods" => Kind::Sheet,
        "doc" | "ppt" => Kind::Legacy,
        _ => return None,
    })
}

/// The document as text, or why it can't be read.
pub(crate) fn to_text(path: &Path, kind: Kind) -> Result<String, String> {
    match kind {
        Kind::Word => word(path),
        Kind::Slides => slides(path),
        Kind::Sheet => sheets(path),
        Kind::Legacy => Err(
            "this is an old binary Office file (.doc / .ppt), which can't be read here; \
                             save it as .docx / .pptx first, or ask the user to"
                .into(),
        ),
    }
}

fn open_zip(path: &Path) -> Result<zip::ZipArchive<std::fs::File>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("could not open it: {e}"))?;
    zip::ZipArchive::new(file).map_err(|_| {
        "it is not a readable Office file: it may be password-protected, damaged, or an old binary format".to_owned()
    })
}

fn entry(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = zip.by_name(name).ok()?;
    let mut s = String::new();
    f.read_to_string(&mut s).ok()?;
    Some(s)
}

fn attr(e: &BytesStart<'_>, local: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == local)
        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
}

/// `&amp;`, `&#233;` and the like, which the reader hands over on their own.
fn entity(r: &quick_xml::events::BytesRef<'_>) -> String {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return c.to_string();
    }
    match r.decode().as_deref() {
        Ok("amp") => "&",
        Ok("lt") => "<",
        Ok("gt") => ">",
        Ok("quot") => "\"",
        Ok("apos") => "'",
        _ => "",
    }
    .to_owned()
}

fn cell_text(s: &str) -> String {
    let flat = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|");
    if flat.chars().count() > MAX_CELL_CHARS {
        format!("{}…", flat.chars().take(MAX_CELL_CHARS).collect::<String>())
    } else {
        flat
    }
}

fn markdown_table(rows: &[Vec<String>]) -> String {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let cells: Vec<String> = (0..width)
            .map(|c| row.get(c).map(|s| cell_text(s)).unwrap_or_default())
            .collect();
        let _ = writeln!(out, "| {} |", cells.join(" | "));
        if i == 0 {
            let _ = writeln!(out, "|{}|", vec![" --- "; width].join("|"));
        }
    }
    out
}

// ---- Word ----

/// Walks `word/document.xml`: paragraphs (with heading / list marks), tables
/// as Markdown, deleted tracked text left out, pictures noted.
fn word(path: &Path) -> Result<String, String> {
    let mut zip = open_zip(path)?;
    let xml = entry(&mut zip, "word/document.xml")
        .ok_or("it has no word/document.xml, so it is not a Word document")?;
    let mut out = render_word(&xml)?;
    if let Some(notes) = entry(&mut zip, "word/footnotes.xml") {
        let text = render_word(&notes)?;
        let text = text.trim();
        if !text.is_empty() {
            let _ = write!(out, "\n\n---\nFootnotes:\n{text}\n");
        }
    }
    if let Some(comments) = entry(&mut zip, "word/comments.xml") {
        let text = render_word(&comments)?;
        let text = text.trim();
        if !text.is_empty() {
            let _ = write!(out, "\n\n---\nComments:\n{text}\n");
        }
    }
    Ok(out.trim().to_owned())
}

fn render_word(xml: &str) -> Result<String, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let mut para = String::new();
    let mut prefix = String::new();
    let mut in_text = false;
    let mut deleted = 0usize;
    // Tables nest; each level holds its rows, the current row and cell.
    let mut tables: Vec<(Vec<Vec<String>>, Vec<String>, String)> = Vec::new();
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("its document XML is damaged: {e}"))?;
        match event {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"p" => {
                    para.clear();
                    prefix.clear();
                }
                b"pStyle" => {
                    let style = attr(&e, b"val").unwrap_or_default().to_ascii_lowercase();
                    if let Some(n) = style
                        .strip_prefix("heading")
                        .and_then(|n| n.trim().parse::<usize>().ok())
                    {
                        prefix = format!("{} ", "#".repeat(n.clamp(1, 6)));
                    } else if style == "title" {
                        prefix = "# ".into();
                    } else if style == "subtitle" {
                        prefix = "## ".into();
                    }
                }
                b"numPr" if prefix.is_empty() => prefix = "- ".into(),
                b"t" => in_text = true,
                b"delText" | b"del" => deleted += 1,
                b"tab" => para.push('\t'),
                b"br" | b"cr" => para.push('\n'),
                b"drawing" | b"pict" => para.push_str("[picture]"),
                b"tbl" => tables.push((Vec::new(), Vec::new(), String::new())),
                _ => {}
            },
            Event::Text(t) if in_text && deleted == 0 => {
                para.push_str(
                    &t.decode()
                        .map_err(|e| format!("its document XML is damaged: {e}"))?,
                );
            }
            Event::GeneralRef(r) if in_text && deleted == 0 => para.push_str(&entity(&r)),
            Event::End(e) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"delText" | b"del" => deleted = deleted.saturating_sub(1),
                b"p" => {
                    let text = para.trim_end();
                    if let Some((_, _, cell)) = tables.last_mut() {
                        if !text.is_empty() {
                            if !cell.is_empty() {
                                cell.push(' ');
                            }
                            cell.push_str(text);
                        }
                    } else if !text.trim().is_empty() {
                        let _ = writeln!(out, "{prefix}{text}\n");
                    }
                    para.clear();
                }
                b"tc" => {
                    if let Some((_, row, cell)) = tables.last_mut() {
                        row.push(std::mem::take(cell));
                    }
                }
                b"tr" => {
                    if let Some((rows, row, _)) = tables.last_mut() {
                        rows.push(std::mem::take(row));
                    }
                }
                b"tbl" => {
                    if let Some((rows, _, _)) = tables.pop() {
                        let table = markdown_table(&rows);
                        match tables.last_mut() {
                            // A table inside a cell: flattened into that cell.
                            Some((_, _, cell)) => cell.push_str(
                                &rows
                                    .iter()
                                    .map(|r| r.join(" / "))
                                    .collect::<Vec<_>>()
                                    .join("; "),
                            ),
                            None => {
                                let _ = writeln!(out, "{table}");
                            }
                        }
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

// ---- PowerPoint ----

fn slide_number(name: &str, dir: &str) -> Option<u32> {
    name.strip_prefix(dir)?.strip_suffix(".xml")?.parse().ok()
}

/// Text of the `a:p` paragraphs in a slide or notes XML.
fn drawing_text(xml: &str) -> Result<Vec<String>, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut paras = Vec::new();
    let mut para = String::new();
    let mut in_text = false;
    loop {
        match reader
            .read_event()
            .map_err(|e| format!("its slide XML is damaged: {e}"))?
        {
            Event::Start(e) if e.local_name().as_ref() == b"t" => in_text = true,
            Event::Empty(e) if e.local_name().as_ref() == b"br" => para.push('\n'),
            Event::Text(t) if in_text => para.push_str(
                &t.decode()
                    .map_err(|e| format!("its slide XML is damaged: {e}"))?,
            ),
            Event::GeneralRef(r) if in_text => para.push_str(&entity(&r)),
            Event::End(e) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => {
                    if !para.trim().is_empty() {
                        paras.push(para.trim().to_owned());
                    }
                    para.clear();
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(paras)
}

fn slides(path: &Path) -> Result<String, String> {
    let mut zip = open_zip(path)?;
    let names: Vec<String> = zip.file_names().map(str::to_owned).collect();
    let mut slides: BTreeMap<u32, String> = names
        .iter()
        .filter_map(|n| slide_number(n, "ppt/slides/slide").map(|i| (i, n.clone())))
        .collect();
    if slides.is_empty() {
        return Err("it has no slides, so it is not a PowerPoint presentation".into());
    }
    let mut out = String::new();
    for (n, name) in std::mem::take(&mut slides) {
        let xml = entry(&mut zip, &name).unwrap_or_default();
        let _ = writeln!(out, "## Slide {n}");
        let paras = drawing_text(&xml)?;
        if paras.is_empty() {
            let _ = writeln!(out, "(no text)");
        }
        for p in paras {
            let _ = writeln!(out, "{p}");
        }
        // Speaker notes: the slide's relationships name its notes page.
        let rels =
            entry(&mut zip, &format!("ppt/slides/_rels/slide{n}.xml.rels")).unwrap_or_default();
        if let Some(target) = rels
            .split("Target=\"")
            .skip(1)
            .filter_map(|s| s.split('"').next())
            .find(|t| t.contains("notesSlide"))
        {
            let file = format!(
                "ppt/notesSlides/{}",
                target.rsplit('/').next().unwrap_or(target)
            );
            if let Some(xml) = entry(&mut zip, &file) {
                // The notes page repeats the slide number; drop lone numbers.
                let notes: Vec<String> = drawing_text(&xml)?
                    .into_iter()
                    .filter(|p| p.parse::<u32>().is_err())
                    .collect();
                if !notes.is_empty() {
                    let _ = writeln!(out, "Notes: {}", notes.join("\n"));
                }
            }
        }
        out.push('\n');
    }
    Ok(out.trim().to_owned())
}

// ---- spreadsheets ----

fn show(d: &Data) -> String {
    match d {
        Data::Empty => String::new(),
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", *f as i64),
        other => other.to_string(),
    }
}

fn sheets(path: &Path) -> Result<String, String> {
    let mut wb = calamine::open_workbook_auto(path).map_err(|e| {
        format!(
            "it could not be read as a spreadsheet ({e}); it may be password-protected or damaged"
        )
    })?;
    let mut out = String::new();
    for name in wb.sheet_names() {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(e) => {
                let _ = writeln!(out, "## Sheet: {name}\n(could not read it: {e})\n");
                continue;
            }
        };
        let (h, w) = range.get_size();
        let start = range.start().map_or((0, 0), |(r, c)| (r + 1, c + 1));
        let _ = writeln!(
            out,
            "## Sheet: {name} ({h} rows × {w} columns, from row {} column {})",
            start.0, start.1
        );
        if h == 0 {
            let _ = writeln!(out, "(empty)\n");
            continue;
        }
        let rows: Vec<Vec<String>> = range
            .rows()
            .take(MAX_SHEET_ROWS)
            .map(|r| r.iter().map(show).collect())
            .collect();
        out.push_str(&markdown_table(&rows));
        if h > MAX_SHEET_ROWS {
            let _ = writeln!(
                out,
                "({} more rows not shown; use a script for the whole sheet)",
                h - MAX_SHEET_ROWS
            );
        }
        out.push('\n');
    }
    if out.is_empty() {
        return Err("it has no sheets".into());
    }
    Ok(out.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in files {
            z.start_file(*name, opts).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn word_headings_lists_tables_and_tracked_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        let doc = format!(
            r#"<w:document {W}><w:body>
            <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Plan &amp; scope</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:del><w:r><w:delText>old</w:delText></w:r></w:del><w:ins><w:r><w:t>world</w:t></w:r></w:ins></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>first item</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Name</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Qty</w:t></w:r></w:p></w:tc></w:tr>
                   <w:tr><w:tc><w:p><w:r><w:t>Ant</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>3</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:r><w:t>ภาษาไทย</w:t></w:r></w:p>
            </w:body></w:document>"#
        );
        make_zip(&path, &[("word/document.xml", &doc)]);
        let t = to_text(&path, kind(&path).unwrap()).unwrap();
        assert!(t.contains("# Plan & scope"), "{t}");
        assert!(t.contains("Hello world") && !t.contains("old"), "{t}");
        assert!(t.contains("- first item"), "{t}");
        assert!(
            t.contains("| Name | Qty |") && t.contains("| Ant | 3 |"),
            "{t}"
        );
        assert!(t.contains("ภาษาไทย"), "{t}");
    }

    #[test]
    fn slides_in_order_with_notes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deck.pptx");
        let slide = |text: &str| {
            format!(
                r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let (s1, s2, s10) = (slide("Intro"), slide("Second"), slide("Tenth"));
        let notes = r#"<p:notes xmlns:p="p" xmlns:a="a"><a:p><a:r><a:t>Say hi</a:t></a:r></a:p><a:p><a:r><a:t>1</a:t></a:r></a:p></p:notes>"#;
        let rels = r#"<Relationships><Relationship Id="r1" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#;
        make_zip(
            &path,
            &[
                ("ppt/slides/slide10.xml", &s10),
                ("ppt/slides/slide1.xml", &s1),
                ("ppt/slides/slide2.xml", &s2),
                ("ppt/slides/_rels/slide1.xml.rels", rels),
                ("ppt/notesSlides/notesSlide1.xml", notes),
            ],
        );
        let t = to_text(&path, Kind::Slides).unwrap();
        let (a, b, c) = (
            t.find("Slide 1\n").unwrap(),
            t.find("Slide 2\n").unwrap(),
            t.find("Slide 10\n").unwrap(),
        );
        assert!(a < b && b < c, "{t}");
        assert!(t.contains("Intro\nNotes: Say hi"), "{t}");
    }

    #[test]
    fn spreadsheet_values_as_a_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        make_zip(
            &path,
            &[
                (
                    "[Content_Types].xml",
                    r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sales" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
                <row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Total</t></is></c></row>
                <row r="2"><c r="A2" t="inlineStr"><is><t>Ant</t></is></c><c r="B2"><f>1+2</f><v>3</v></c></row>
                </sheetData></worksheet>"#,
                ),
            ],
        );
        let t = to_text(&path, kind(&path).unwrap()).unwrap();
        assert!(t.contains("## Sheet: Sales (2 rows × 2 columns"), "{t}");
        assert!(
            t.contains("| Item | Total |") && t.contains("| Ant | 3 |"),
            "{t}"
        );
    }

    #[test]
    fn unreadable_files_say_why() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("locked.docx");
        std::fs::write(&fake, b"\xD0\xCF\x11\xE0 not a zip").unwrap();
        assert!(
            to_text(&fake, Kind::Word)
                .unwrap_err()
                .contains("password-protected")
        );
        assert!(
            to_text(Path::new("old.doc"), Kind::Legacy)
                .unwrap_err()
                .contains(".docx")
        );
    }
}
