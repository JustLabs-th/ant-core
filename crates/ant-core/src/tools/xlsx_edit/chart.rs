//! `add_chart`: a native Excel chart (column, bar, line or pie) drawn from a
//! range of cells. The chart is written as new parts (chart, drawing and
//! their relationships); a sheet that already has a drawing gets the chart
//! added to it, so charts and pictures that are there stay as they were.

use quick_xml::Reader;
use quick_xml::events::Event;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{attr, col_name, is, parse_ref};
use crate::tools::ooxml::{Package, xml_escape};

const CHART_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawingml.chart+xml";
const DRAWING_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawing+xml";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const EMPTY_RELS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"></Relationships>";

/// How wide and tall a new chart is, in cells.
const CHART_COLS: u32 = 8;
const CHART_ROWS: u32 = 15;
/// More series than this is a table, not a chart.
pub(super) const MAX_SERIES: u32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Column,
    Bar,
    Line,
    Pie,
}

#[derive(Debug, Clone)]
pub(super) struct Chart {
    /// The sheet that holds the data and the chart.
    pub sheet: String,
    /// The part of that sheet.
    pub part: String,
    pub kind: Kind,
    pub title: Option<String>,
    pub stacked: bool,
    /// Top-left and bottom-right cell of the data, as (column, row).
    pub first: (u32, u32),
    pub last: (u32, u32),
    /// Top-left cell of the chart.
    pub anchor: (u32, u32),
}

/// "A1:C5" as its two corners, top-left first.
pub(super) fn parse_range(s: &str) -> Option<((u32, u32), (u32, u32))> {
    let (a, b) = s.split_once(':')?;
    let (a, b) = (parse_ref(a)?, parse_ref(b)?);
    Some(((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1))))
}

fn quoted(sheet: &str) -> String {
    format!("'{}'", sheet.replace('\'', "''"))
}

fn chart_xml(c: &Chart) -> String {
    let sheet = quoted(&c.sheet);
    let abs = |col: u32, row: u32| format!("${}${row}", col_name(col));
    let range = |c1: u32, r1: u32, c2: u32, r2: u32| xml_escape(&format!("{sheet}!{}:{}", abs(c1, r1), abs(c2, r2)));
    let (c1, r1) = c.first;
    let (c2, r2) = c.last;
    let pie = c.kind == Kind::Pie;
    let cats = range(c1, r1 + 1, c1, r2);
    let last_series = if pie { c1 + 1 } else { c2 };

    let mut sers = String::new();
    for (i, col) in (c1 + 1..=last_series).enumerate() {
        let name = xml_escape(&format!("{sheet}!{}", abs(col, r1)));
        let vals = range(col, r1 + 1, col, r2);
        let smooth = if c.kind == Kind::Line { "<c:smooth val=\"0\"/>" } else { "" };
        sers.push_str(&format!(
            "<c:ser><c:idx val=\"{i}\"/><c:order val=\"{i}\"/><c:tx><c:strRef><c:f>{name}</c:f></c:strRef></c:tx>\
             <c:cat><c:strRef><c:f>{cats}</c:f></c:strRef></c:cat><c:val><c:numRef><c:f>{vals}</c:f></c:numRef></c:val>{smooth}</c:ser>"
        ));
    }
    let many = last_series > c1 + 1;
    let grouping = if c.stacked { "stacked" } else { "clustered" };
    let axes = "<c:axId val=\"500000001\"/><c:axId val=\"500000002\"/>";
    let horizontal = c.kind == Kind::Bar;
    let plot = match c.kind {
        Kind::Column | Kind::Bar => format!(
            "<c:barChart><c:barDir val=\"{}\"/><c:grouping val=\"{grouping}\"/><c:varyColors val=\"0\"/>{sers}<c:gapWidth val=\"150\"/>{}{axes}</c:barChart>",
            if horizontal { "bar" } else { "col" },
            if c.stacked { "<c:overlap val=\"100\"/>" } else { "" }
        ),
        Kind::Line => format!(
            "<c:lineChart><c:grouping val=\"{}\"/><c:varyColors val=\"0\"/>{sers}<c:marker val=\"1\"/>{axes}</c:lineChart>",
            if c.stacked { "stacked" } else { "standard" }
        ),
        Kind::Pie => format!("<c:pieChart><c:varyColors val=\"1\"/>{sers}<c:firstSliceAng val=\"0\"/></c:pieChart>"),
    };
    let axis_xml = if pie {
        String::new()
    } else {
        let (cat_pos, val_pos) = if horizontal { ("l", "b") } else { ("b", "l") };
        format!(
            "<c:catAx><c:axId val=\"500000001\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling><c:delete val=\"0\"/><c:axPos val=\"{cat_pos}\"/>\
             <c:numFmt formatCode=\"General\" sourceLinked=\"1\"/><c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>\
             <c:crossAx val=\"500000002\"/><c:crosses val=\"autoZero\"/><c:auto val=\"1\"/><c:lblAlgn val=\"ctr\"/><c:lblOffset val=\"100\"/><c:noMultiLvlLbl val=\"0\"/></c:catAx>\
             <c:valAx><c:axId val=\"500000002\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling><c:delete val=\"0\"/><c:axPos val=\"{val_pos}\"/><c:majorGridlines/>\
             <c:numFmt formatCode=\"General\" sourceLinked=\"1\"/><c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>\
             <c:crossAx val=\"500000001\"/><c:crosses val=\"autoZero\"/><c:crossBetween val=\"between\"/></c:valAx>"
        )
    };
    let title = match &c.title {
        Some(t) => format!(
            "<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></c:rich></c:tx><c:overlay val=\"0\"/></c:title>",
            xml_escape(t)
        ),
        None => String::new(),
    };
    let legend = if many || pie { "<c:legend><c:legendPos val=\"r\"/><c:overlay val=\"0\"/></c:legend>" } else { "" };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <c:chartSpace xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"{REL_NS}\">\
         <c:roundedCorners val=\"0\"/><c:chart>{title}<c:autoTitleDeleted val=\"{}\"/><c:plotArea><c:layout/>{plot}{axis_xml}</c:plotArea>{legend}\
         <c:plotVisOnly val=\"1\"/><c:dispBlanksAs val=\"gap\"/></c:chart></c:chartSpace>",
        u8::from(c.title.is_none())
    )
}

/// A relationship target as a part name, from the folder of the part that holds it.
fn join(dir: &str, target: &str) -> String {
    let joined = match target.strip_prefix('/') {
        Some(t) => t.to_owned(),
        None => format!("{dir}/{target}"),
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

fn dir_of(part: &str) -> &str {
    part.rsplit_once('/').map_or("", |(d, _)| d)
}

fn rels_of(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((d, f)) => format!("{d}/_rels/{f}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// How to point at `part` from a part in `from_dir`.
fn target_to(from_dir: &str, part: &str) -> String {
    match (from_dir.strip_prefix("xl/"), part.strip_prefix("xl/")) {
        (Some(d), Some(p)) if !d.contains('/') => format!("../{p}"),
        _ => format!("/{part}"),
    }
}

fn next_rid(rels: &str) -> String {
    (1..).map(|n| format!("rId{n}")).find(|id| !rels.contains(&format!("Id=\"{id}\""))).unwrap_or_default()
}

fn rel_target(rels: &str, id: &str) -> Option<String> {
    let mut r = Reader::from_str(rels);
    loop {
        match r.read_event().ok()? {
            Event::Eof => return None,
            Event::Start(e) | Event::Empty(e) if is(&e, "Relationship") && attr(&e, "Id").as_deref() == Some(id) => {
                return attr(&e, "Target");
            }
            _ => {}
        }
    }
}

fn add_rel(rels: &mut String, id: &str, kind: &str, target: &str) -> Result<(), String> {
    let at = rels.rfind("</Relationships>").ok_or("a relationships part is damaged")?;
    rels.insert_str(at, &format!("<Relationship Id=\"{id}\" Type=\"{REL_NS}/{kind}\" Target=\"{target}\"/>"));
    Ok(())
}

/// The relationship id of the sheet's `<drawing>` element, if it has one.
fn drawing_rid(sheet: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = sheet[from..].find("<drawing") {
        let at = from + i;
        let rest = &sheet[at + "<drawing".len()..];
        if rest.starts_with([' ', '/', '>']) {
            let tag = &rest[..rest.find('>')?];
            let v = tag.find("id=\"")? + 4;
            return tag[v..].find('"').map(|q| tag[v..v + q].to_owned());
        }
        from = at + 1;
    }
    None
}

/// Puts `<drawing r:id=.../>` where the schema wants it in a worksheet.
fn add_drawing_element(sheet: &mut String, rid: &str) -> Result<(), String> {
    let later = ["<legacyDrawing", "<legacyDrawingHF", "<drawingHF", "<picture", "<oleObjects", "<controls", "<webPublishItems", "<tableParts", "<extLst", "</worksheet>"];
    let at = later.iter().filter_map(|t| sheet.find(t)).min().ok_or("the worksheet XML has no end")?;
    sheet.insert_str(at, &format!("<drawing xmlns:r=\"{REL_NS}\" r:id=\"{rid}\"/>"));
    Ok(())
}

fn anchor_xml(p: &str, c: &Chart, shape_id: usize, name: &str, rid: &str) -> String {
    let (col, row) = (c.anchor.0 - 1, c.anchor.1 - 1);
    let end = |v: u32, by: u32| v + by;
    format!(
        "<{p}twoCellAnchor><{p}from><{p}col>{col}</{p}col><{p}colOff>0</{p}colOff><{p}row>{row}</{p}row><{p}rowOff>0</{p}rowOff></{p}from>\
         <{p}to><{p}col>{}</{p}col><{p}colOff>0</{p}colOff><{p}row>{}</{p}row><{p}rowOff>0</{p}rowOff></{p}to>\
         <{p}graphicFrame macro=\"\"><{p}nvGraphicFramePr><{p}cNvPr id=\"{shape_id}\" name=\"{}\"/><{p}cNvGraphicFramePr/></{p}nvGraphicFramePr>\
         <{p}xfrm><a:off xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" x=\"0\" y=\"0\"/><a:ext xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" cx=\"0\" cy=\"0\"/></{p}xfrm>\
         <a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/chart\">\
         <c:chart xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\" xmlns:r=\"{REL_NS}\" r:id=\"{rid}\"/></a:graphicData></a:graphic>\
         </{p}graphicFrame><{p}clientData/></{p}twoCellAnchor>",
        end(col, CHART_COLS),
        end(row, CHART_ROWS),
        xml_escape(name)
    )
}

/// Adds the chart to the package: its part, a place for it in the sheet's
/// drawing (made if the sheet has none) and the relationships between them.
pub(super) fn add(pkg: &mut Package, c: &Chart) -> Result<(), String> {
    let missing = |what: &str| format!("the file has no {what}, so a chart can't be added to it");
    let mut ct = pkg.get_str("[Content_Types].xml").ok_or_else(|| missing("[Content_Types].xml"))?;
    let ct_end = ct.rfind("</Types>").ok_or_else(|| missing("[Content_Types].xml"))?;
    let free = |dir: &str, stem: &str| (1..).find(|n| !pkg.contains(&format!("{dir}/{stem}{n}.xml"))).unwrap_or(1);

    let n = free("xl/charts", "chart");
    let chart_part = format!("xl/charts/chart{n}.xml");
    let mut sheet = pkg.get_str(&c.part).ok_or_else(|| format!("the sheet part `{}` is missing from the file", c.part))?;
    let sheet_rels_part = rels_of(&c.part);
    let mut sheet_rels = pkg.get_str(&sheet_rels_part).unwrap_or_else(|| EMPTY_RELS.to_owned());

    let (drawing_part, mut drawing) = match drawing_rid(&sheet) {
        Some(rid) => {
            let target = rel_target(&sheet_rels, &rid).ok_or_else(|| format!("the sheet's drawing `{rid}` has no relationship"))?;
            let part = join(dir_of(&c.part), &target);
            let xml = pkg.get_str(&part).ok_or_else(|| format!("the sheet's drawing part `{part}` is missing from the file"))?;
            (part, xml)
        }
        None => {
            let part = format!("xl/drawings/drawing{}.xml", free("xl/drawings", "drawing"));
            let rid = next_rid(&sheet_rels);
            add_rel(&mut sheet_rels, &rid, "drawing", &target_to(dir_of(&c.part), &part))?;
            add_drawing_element(&mut sheet, &rid)?;
            ct.insert_str(ct_end, &format!("<Override PartName=\"/{part}\" ContentType=\"{DRAWING_TYPE}\"/>"));
            let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\"></xdr:wsDr>".to_owned();
            (part, xml)
        }
    };

    // The drawing's own prefix for the spreadsheet-drawing namespace (often `xdr:`).
    let root = drawing.find("wsDr").ok_or("the drawing part has no wsDr element")?;
    let open = drawing[..root].rfind('<').ok_or("the drawing part is damaged")?;
    let prefix = drawing[open + 1..root].to_owned();
    let close = format!("</{prefix}wsDr>");
    // One more than the highest shape id in the drawing.
    let shape_id = drawing
        .match_indices("cNvPr")
        .filter_map(|(i, _)| {
            let tag = &drawing[i..i + drawing[i..].find('>')?];
            let v = tag.find(" id=\"")? + 5;
            tag[v..].split('"').next()?.parse::<usize>().ok()
        })
        .max()
        .unwrap_or(0)
        + 1;
    let drawing_rels_part = rels_of(&drawing_part);
    let mut drawing_rels = pkg.get_str(&drawing_rels_part).unwrap_or_else(|| EMPTY_RELS.to_owned());
    let rid = next_rid(&drawing_rels);
    add_rel(&mut drawing_rels, &rid, "chart", &target_to(dir_of(&drawing_part), &chart_part))?;

    let anchor = anchor_xml(&prefix, c, shape_id, &format!("Chart {n}"), &rid);
    match drawing.rfind(&close) {
        Some(at) => drawing.insert_str(at, &anchor),
        None => {
            // A root written as <xdr:wsDr .../>.
            let end = drawing.rfind("/>").ok_or("the drawing part is damaged")?;
            drawing.replace_range(end.., &format!(">{anchor}{close}"));
        }
    }

    let at = ct.rfind("</Types>").unwrap_or(ct_end);
    ct.insert_str(at, &format!("<Override PartName=\"/{chart_part}\" ContentType=\"{CHART_TYPE}\"/>"));
    pkg.set("[Content_Types].xml", ct.into_bytes());
    pkg.set(&c.part, sheet.into_bytes());
    pkg.set(&sheet_rels_part, sheet_rels.into_bytes());
    pkg.set(&drawing_part, drawing.into_bytes());
    pkg.set(&drawing_rels_part, drawing_rels.into_bytes());
    pkg.set(&chart_part, chart_xml(c).into_bytes());
    Ok(())
}
