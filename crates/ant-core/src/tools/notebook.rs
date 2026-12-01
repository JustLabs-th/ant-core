//! Jupyter notebooks: `read_file` shows `.ipynb` files cell by cell, and
//! `notebook_edit` changes one cell while keeping the rest of the JSON
//! (metadata, ids, other outputs, key order) as it was.

use std::fmt::Write as _;
use std::path::Path;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Tool, ToolContext, parse_input, path_op, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const MAX_OUTPUT_CHARS: usize = 2_000;

pub(crate) fn is_notebook(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ipynb"))
}

fn source_text(cell: &Value) -> String {
    match cell.get("source") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// Jupyter stores source as a list of lines, each ending in `\n` but the last.
fn source_lines(text: &str) -> Value {
    let mut lines: Vec<Value> = text.split_inclusive('\n').map(|l| Value::String(l.to_owned())).collect();
    if lines.is_empty() {
        lines.push(Value::String(String::new()));
    }
    Value::Array(lines)
}

fn cells(nb: &Value) -> Result<&Vec<Value>, String> {
    nb.get("cells").and_then(Value::as_array).ok_or_else(|| "it has no `cells` list".to_owned())
}

/// Text view of a notebook for the model.
pub(crate) fn render(text: &str, path: &Path) -> Result<String, ToolError> {
    let nb: Value = serde_json::from_str(text)
        .map_err(|e| ToolError::Failed(format!("`{}` is not a valid notebook: {e}", path.display())))?;
    let cells = cells(&nb).map_err(|m| ToolError::Failed(format!("`{}`: {m}", path.display())))?;
    let mut out = format!("Notebook with {} cells (indexes start at 0):\n", cells.len());
    for (i, cell) in cells.iter().enumerate() {
        let kind = cell.get("cell_type").and_then(Value::as_str).unwrap_or("?");
        let id = cell.get("id").and_then(Value::as_str).map(|id| format!(" id={id}")).unwrap_or_default();
        let _ = writeln!(out, "\n--- cell {i} [{kind}]{id} ---");
        out.push_str(source_text(cell).trim_end());
        out.push('\n');
        let outputs = cell.get("outputs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        for o in outputs {
            let text = output_text(o);
            if !text.trim().is_empty() {
                let _ = writeln!(out, "[output]\n{}", truncate_chars(text.trim_end(), MAX_OUTPUT_CHARS));
            }
        }
    }
    Ok(out)
}

fn output_text(o: &Value) -> String {
    let join = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    };
    match o.get("output_type").and_then(Value::as_str) {
        Some("stream") => join(o.get("text")),
        Some("execute_result" | "display_data") => {
            let data = o.get("data");
            let text = join(data.and_then(|d| d.get("text/plain")));
            if text.is_empty() && data.is_some_and(|d| d.get("image/png").is_some()) {
                "(image)".to_owned()
            } else {
                text
            }
        }
        Some("error") => format!(
            "{}: {}",
            o.get("ename").and_then(Value::as_str).unwrap_or("Error"),
            o.get("evalue").and_then(Value::as_str).unwrap_or("")
        ),
        _ => String::new(),
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Replace,
    Insert,
    Delete,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum CellType {
    Code,
    Markdown,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the .ipynb file.
    path: String,
    /// 0-based index of the cell (as read_file shows it). For insert, the
    /// new cell goes at this index; use the cell count to append.
    cell_index: usize,
    /// replace (default), insert or delete.
    #[serde(default)]
    mode: Mode,
    /// New cell source. Required for replace and insert.
    #[serde(default)]
    source: Option<String>,
    /// Cell type for insert (default code), or to change it on replace.
    #[serde(default)]
    cell_type: Option<CellType>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NotebookEdit;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidInput { tool: "notebook_edit", message: message.into() }
}

fn unique_cell_id(cells: &[Value]) -> String {
    let used: std::collections::HashSet<_> = cells.iter()
        .filter_map(|cell| cell.get("id").and_then(Value::as_str))
        .collect();
    let mut n = cells.len();
    loop {
        let id = format!("ant-{n}");
        if !used.contains(id.as_str()) {
            return id;
        }
        n += 1;
    }
}

fn new_cell(kind: CellType, source: &str, id: Option<String>) -> Value {
    let mut cell = Map::new();
    cell.insert("cell_type".into(), json!(if kind == CellType::Code { "code" } else { "markdown" }));
    if let Some(id) = id {
        cell.insert("id".into(), Value::String(id));
    }
    cell.insert("metadata".into(), json!({}));
    if kind == CellType::Code {
        cell.insert("execution_count".into(), Value::Null);
        cell.insert("outputs".into(), json!([]));
    }
    cell.insert("source".into(), source_lines(source));
    Value::Object(cell)
}

#[async_trait]
impl Tool for NotebookEdit {
    fn name(&self) -> &'static str {
        "notebook_edit"
    }

    fn description(&self) -> &'static str {
        "Edit one cell of a Jupyter notebook (.ipynb): replace its source, insert a new cell, or \
         delete it. Read the notebook with read_file first to see cell indexes. Replacing a code \
         cell clears its outputs. Don't edit .ipynb JSON with write_file or edit_file."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Write)
    }

    fn summarize(&self, input: &Value) -> String {
        let mode = input.get("mode").and_then(Value::as_str).unwrap_or("replace");
        format!(
            "{} cell {} ({mode})",
            str_field(input, "path"),
            input.get("cell_index").and_then(Value::as_u64).unwrap_or(0)
        )
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let path = ctx.resolve(&input.path);
        if !is_notebook(&path) {
            return Err(invalid(format!("`{}` is not an .ipynb file", path.display())));
        }
        let text = tokio::fs::read_to_string(&path).await.map_err(|e| ToolError::io("read", &path, e))?;
        let mut nb: Value = serde_json::from_str(&text)
            .map_err(|e| ToolError::Failed(format!("`{}` is not a valid notebook: {e}", path.display())))?;
        // nbformat 4.5+ requires cell ids.
        let minor = nb.get("nbformat_minor").and_then(Value::as_u64).unwrap_or(0);
        let wants_ids = nb.get("nbformat").and_then(Value::as_u64) == Some(4) && minor >= 5;
        let cells = nb
            .get_mut("cells")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| ToolError::Failed(format!("`{}` has no `cells` list", path.display())))?;
        let count = cells.len();
        let i = input.cell_index;
        let need_source = || input.source.as_deref().ok_or_else(|| invalid("`source` is required for this mode"));

        let done = match input.mode {
            Mode::Replace | Mode::Delete if i >= count => {
                return Err(invalid(format!("cell_index {i} is out of range; the notebook has {count} cells (0..{})", count.saturating_sub(1))));
            }
            Mode::Insert if i > count => {
                return Err(invalid(format!("cell_index {i} is out of range for insert; use 0..={count}")));
            }
            Mode::Replace => {
                let source = need_source()?;
                let cell = cells[i].as_object_mut().ok_or_else(|| invalid(format!("cell {i} is not an object")))?;
                if let Some(kind) = input.cell_type {
                    let current = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
                    let wanted = if kind == CellType::Code { "code" } else { "markdown" };
                    if current != wanted {
                        cell.insert("cell_type".into(), json!(wanted));
                        if kind == CellType::Markdown {
                            cell.remove("outputs");
                            cell.remove("execution_count");
                        }
                    }
                }
                cell.insert("source".into(), source_lines(source));
                if cell.get("cell_type").and_then(Value::as_str) == Some("code") {
                    cell.insert("outputs".into(), json!([]));
                    cell.insert("execution_count".into(), Value::Null);
                }
                format!("replaced cell {i}")
            }
            Mode::Insert => {
                let source = need_source()?;
                let kind = input.cell_type.unwrap_or(CellType::Code);
                let id = wants_ids.then(|| unique_cell_id(cells));
                cells.insert(i, new_cell(kind, source, id));
                format!("inserted a {} cell at {i}", if kind == CellType::Code { "code" } else { "markdown" })
            }
            Mode::Delete => {
                cells.remove(i);
                format!("deleted cell {i}")
            }
        };
        let total = cells.len();

        // Jupyter writes 1-space indentation and a trailing newline.
        let mut buf = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
        let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
        serde::Serialize::serialize(&nb, &mut ser)
            .map_err(|e| ToolError::Failed(format!("could not write the notebook: {e}")))?;
        buf.push(b'\n');
        tokio::fs::write(&path, buf).await.map_err(|e| ToolError::io("write", &path, e))?;
        Ok(format!("{done} in {}; it now has {total} cells", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NB: &str = r##"{
 "cells": [
  {"cell_type": "markdown", "id": "a1", "metadata": {}, "source": ["# Title\n", "intro"]},
  {"cell_type": "code", "execution_count": 3, "id": "b2", "metadata": {"tags": ["x"]},
   "outputs": [{"output_type": "stream", "name": "stdout", "text": ["hello\n"]}],
   "source": ["print('hello')"]}
 ],
 "metadata": {"kernelspec": {"name": "python3"}},
 "nbformat": 4,
 "nbformat_minor": 5
}"##;

    #[test]
    fn renders_cells_and_outputs() {
        let t = render(NB, Path::new("n.ipynb")).unwrap();
        assert!(t.contains("--- cell 0 [markdown] id=a1 ---\n# Title\nintro"), "{t}");
        assert!(t.contains("--- cell 1 [code] id=b2 ---\nprint('hello')\n[output]\nhello"), "{t}");
    }

    #[tokio::test]
    async fn repeated_inserts_keep_existing_ids_and_assign_unique_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.ipynb");
        std::fs::write(&path, serde_json::to_vec(&json!({
            "nbformat": 4, "nbformat_minor": 5, "metadata": {},
            "cells": [{"id":"ant-1","cell_type":"markdown","metadata":{},"source":["existing"]}]
        })).unwrap()).unwrap();
        let ctx = ToolContext::new(dir.path());
        for source in ["abc", "def"] {
            NotebookEdit.call(json!({
                "path":"n.ipynb", "mode":"insert", "cell_index":0, "cell_type":"markdown", "source":source
            }), &ctx).await.unwrap();
        }
        let notebook: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let cells = notebook["cells"].as_array().unwrap();
        let ids: std::collections::HashSet<_> = cells.iter()
            .map(|cell| cell["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(cells[2]["id"], "ant-1");
        assert_eq!(cells[2]["source"], json!(["existing"]));
    }

    #[tokio::test]
    async fn replace_insert_delete_keep_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("n.ipynb");
        std::fs::write(&p, NB).unwrap();
        let ctx = ToolContext::new(dir.path());
        let run = |v: Value| NotebookEdit.call(v, &ctx);

        run(json!({"path": "n.ipynb", "cell_index": 1, "source": "print('bye')\nx = 1"})).await.unwrap();
        let nb: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let c = &nb["cells"][1];
        assert_eq!(c["source"], json!(["print('bye')\n", "x = 1"]));
        assert_eq!(c["outputs"], json!([]));
        assert_eq!(c["execution_count"], Value::Null);
        assert_eq!(c["metadata"]["tags"], json!(["x"]), "metadata kept");
        assert_eq!(nb["metadata"]["kernelspec"]["name"], "python3");

        run(json!({"path": "n.ipynb", "cell_index": 2, "mode": "insert", "source": "## End", "cell_type": "markdown"}))
            .await
            .unwrap();
        let nb: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(nb["cells"][2]["cell_type"], "markdown");
        assert!(nb["cells"][2]["id"].is_string(), "nbformat 4.5 cells need ids");

        let out = run(json!({"path": "n.ipynb", "cell_index": 0, "mode": "delete"})).await.unwrap();
        assert!(out.contains("now has 2 cells"), "{out}");
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.starts_with("{\n \"cells\""), "1-space indent and key order kept: {raw}");

        let err = run(json!({"path": "n.ipynb", "cell_index": 9})).await.unwrap_err();
        assert!(format!("{err:?}").contains("out of range"), "{err:?}");
    }
}
