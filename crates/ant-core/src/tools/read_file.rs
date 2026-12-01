use std::fmt::Write as _;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{MAX_TOOL_OUTPUT_CHARS, Tool, ToolContext, ToolOutput, base64, path_op, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;
use crate::types::Attachment;

const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;

/// The media type for files the model can view, by extension.
fn media_type(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

const MAX_PAGE_LINES: usize = 2000;
// Leave room for the page footer and the next offset.
const PAGE_BODY_CHARS: usize = MAX_TOOL_OUTPUT_CHARS - 128;
const MAX_LINE_CHARS: usize = 2000;
/// Office files hold pictures, so they may be larger; only their text is read.
const MAX_OFFICE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Reads at most `max` bytes: `None` when there is more. A file's reported
/// size cannot be trusted. Files under `/proc` and `/sys` report 0 and still
/// produce data, and a device such as `/dev/zero` never ends, so reading "the
/// whole file" would fill the memory.
async fn read_to_end_capped<R: AsyncRead + Unpin>(reader: R, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.take(max.saturating_add(1)).read_to_end(&mut bytes).await?;
    Ok((u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= max).then_some(bytes))
}

async fn read_capped(path: &std::path::Path, max: u64) -> Result<Vec<u8>, ToolError> {
    let file = tokio::fs::File::open(path).await.map_err(|e| ToolError::io("read", path, e))?;
    read_to_end_capped(file, max)
        .await
        .map_err(|e| ToolError::io("read", path, e))?
        .ok_or_else(|| {
            ToolError::Failed(format!(
                "`{}` is over the {max} byte limit; use the shell tool to inspect parts of it",
                path.display()
            ))
        })
}

fn not_a_file(path: &std::path::Path) -> ToolError {
    ToolError::Failed(format!(
        "`{}` is not a regular file (a device, pipe or socket); read_file only reads files",
        path.display()
    ))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the file, absolute or relative to the working directory.
    path: String,
    /// 1-based line number to start reading from. Defaults to 1.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum number of lines to return, up to 2000. Long pages may end earlier.
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read a UTF-8 text file. Each output line is prefixed with its 1-based line number and a tab \
         (the prefix is not part of the file). Use offset and limit to page through large files. \
         Images (png, jpg, gif, webp) and PDFs are shown to you as they are, when the model \
         supports it. Word (.docx), PowerPoint (.pptx) and spreadsheets (.xlsx, .xls, .ods) are \
         returned as text: headings, lists and tables; slides with their notes; sheets as tables."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Read)
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        str_field(input, "path").to_owned()
    }

    async fn call_rich(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let path = ctx.resolve(str_field(&input, "path"));
        let Some(media) = media_type(&path) else {
            return self.call(input, ctx).await.map(ToolOutput::text);
        };
        let is_pdf = media == "application/pdf";
        if is_pdf && !ctx.media.pdf {
            return Err(ToolError::Failed(format!(
                "`{}` is a PDF and this model can't read PDFs (settings.json `media.pdf`). \
                 Extract the text with a tool instead, e.g. `pdftotext file.pdf -` or Python's \
                 pypdf, if one is installed.",
                path.display()
            )));
        }
        if !is_pdf && !ctx.media.images {
            return Err(ToolError::Failed(format!(
                "`{}` is an image and this model can't view images (settings.json \
                 `media.images`). Ask the user to describe it if you need its content.",
                path.display()
            )));
        }
        let meta = tokio::fs::metadata(&path).await.map_err(|e| ToolError::io("read", &path, e))?;
        if !meta.is_file() {
            return Err(not_a_file(&path));
        }
        let limit = if media == "application/pdf" { MAX_PDF_BYTES } else { MAX_IMAGE_BYTES };
        if meta.len() > limit {
            return Err(ToolError::Failed(format!(
                "`{}` is {} bytes; the limit for this kind of file is {limit}",
                path.display(),
                meta.len()
            )));
        }
        let bytes = read_capped(&path, limit).await?;
        Ok(ToolOutput {
            text: format!("{} ({media}, {} bytes) is attached.", path.display(), bytes.len()),
            attachments: vec![Attachment { media_type: media.to_owned(), data: base64::encode(&bytes) }],
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let path = ctx.resolve(&input.path);

        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ToolError::io("read", &path, e))?;
        if meta.is_dir() {
            return Err(ToolError::Failed(format!(
                "`{}` is a directory, not a file",
                path.display()
            )));
        }
        if !meta.is_file() {
            return Err(not_a_file(&path));
        }
        let office = super::office::kind(&path);
        let max = if office.is_some() { MAX_OFFICE_BYTES } else { MAX_FILE_BYTES };
        if meta.len() > max {
            return Err(ToolError::Failed(format!(
                "`{}` is {} bytes, over the {max} byte limit; use the shell tool to inspect parts of it",
                path.display(),
                meta.len()
            )));
        }

        // The same range of an unchanged file is already in the conversation:
        // say so instead of sending it again (models re-read the same files a lot).
        let (offset_key, limit_key) = (input.offset.unwrap_or(1).max(1), input.limit.unwrap_or(MAX_PAGE_LINES).clamp(1, MAX_PAGE_LINES));
        if ctx.already_read(&path, offset_key, limit_key, &meta) {
            return Ok(format!(
                "(`{}` has not changed since you read this part of it earlier in this conversation; \
                 use that output instead of reading it again. Move on with the task.)",
                path.display()
            ));
        }
        let result = self.read_text(&input, &path, office).await;
        if result.is_err() {
            ctx.unrecord_read(&path, offset_key, limit_key);
        }
        result
    }
}

impl ReadFile {
    async fn read_text(
        &self,
        input: &Input,
        path: &std::path::Path,
        office: Option<super::office::Kind>,
    ) -> Result<String, ToolError> {
        let path = path.to_path_buf();
        let text = if let Some(kind) = office {
            // Word, PowerPoint and spreadsheets come back as text, paged like any file.
            let p = path.clone();
            tokio::task::spawn_blocking(move || super::office::to_text(&p, kind))
                .await
                .map_err(|e| ToolError::Failed(e.to_string()))?
                .map_err(|why| ToolError::Failed(format!("`{}`: {why}", path.display())))?
        } else {
            let bytes = read_capped(&path, MAX_FILE_BYTES).await?;
            if super::notebook::is_notebook(&path) {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    return super::notebook::render(text, &path);
                }
            }
            String::from_utf8(bytes).map_err(|_| {
                ToolError::Failed(format!(
                    "`{}` is not valid UTF-8 text (it may be a binary file)",
                    path.display()
                ))
            })?
        };
        if text.is_empty() {
            return Ok("(file is empty)".to_owned());
        }

        let total = text.lines().count();
        let start = input.offset.unwrap_or(1).max(1);
        if start > total {
            return Err(ToolError::Failed(format!(
                "offset {start} is past the end of the file ({total} lines)"
            )));
        }
        let limit = input.limit.unwrap_or(MAX_PAGE_LINES).clamp(1, MAX_PAGE_LINES);

        let mut out = String::new();
        let mut used = 0;
        let mut end = start - 1;
        for (i, line) in text.lines().skip(start - 1).take(limit).enumerate() {
            let row = format!("{:>6}\t{}\n", start + i, truncate_chars(line, MAX_LINE_CHARS));
            let len = row.chars().count();
            if used + len > PAGE_BODY_CHARS {
                break;
            }
            out.push_str(&row);
            used += len;
            end = start + i;
        }
        if end < total {
            let _ = write!(out, "\n(showing lines {start}-{end} of {total}; next offset: {})", end + 1);
        } else if start > 1 {
            let _ = write!(out, "\n(showing lines {start}-{end} of {total})");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn endless_input_is_cut_off_instead_of_filling_the_memory() {
        // `repeat` never ends, like /dev/zero; its reported size would be 0.
        assert_eq!(read_to_end_capped(tokio::io::repeat(b'x'), 1000).await.unwrap(), None);
        // Exactly at the limit is fine; one byte more is not.
        assert_eq!(read_to_end_capped(&[7u8; 1000][..], 1000).await.unwrap().map(|b| b.len()), Some(1000));
        assert_eq!(read_to_end_capped(&[7u8; 1001][..], 1000).await.unwrap(), None);
        assert_eq!(read_to_end_capped(&b""[..], 1000).await.unwrap(), Some(Vec::new()));
    }

    #[tokio::test]
    async fn a_file_over_the_cap_is_refused_whatever_its_reported_size() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.txt");
        std::fs::write(&big, vec![b'a'; 3000]).unwrap();
        let err = read_capped(&big, 2000).await.unwrap_err();
        assert!(format!("{err:?}").contains("over the 2000 byte limit"), "{err:?}");
        assert_eq!(read_capped(&big, 3000).await.unwrap().len(), 3000);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn devices_and_pipes_are_not_read() {
        let ctx = ToolContext::new("/");
        for path in ["/dev/zero", "/dev/urandom", "/dev/null"] {
            let err = ReadFile.call(serde_json::json!({"path": path}), &ctx).await.unwrap_err();
            assert!(format!("{err:?}").contains("not a regular file"), "{path}: {err:?}");
        }
        // Not named like an image or PDF, so `call_rich` takes the text way and refuses too.
        let err = ReadFile.call_rich(serde_json::json!({"path": "/dev/zero"}), &ctx).await.unwrap_err();
        assert!(format!("{err:?}").contains("not a regular file"), "{err:?}");
    }

    #[tokio::test]
    async fn directories_and_ordinary_files_still_behave() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let out = ReadFile.call(serde_json::json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert!(out.contains("one") && out.contains("two"), "{out}");
        let err = ReadFile.call(serde_json::json!({"path": "."}), &ctx).await.unwrap_err();
        assert!(format!("{err:?}").contains("is a directory"), "{err:?}");
    }

    #[tokio::test]
    async fn images_become_attachments_unless_media_is_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.PNG"), [0x89, b'P', b'N', b'G']).unwrap();
        let ctx = ToolContext::new(dir.path());
        let out = ReadFile.call_rich(serde_json::json!({"path": "a.PNG"}), &ctx).await.unwrap();
        assert_eq!(out.attachments.len(), 1);
        assert_eq!(out.attachments[0].media_type, "image/png");
        assert_eq!(out.attachments[0].data, "iVBORw==");
        let no_images = ctx.clone().with_media(super::super::MediaSupport { images: false, pdf: true });
        let err = ReadFile.call_rich(serde_json::json!({"path": "a.PNG"}), &no_images).await.unwrap_err();
        assert!(format!("{err:?}").contains("media.images"), "{err:?}");
        std::fs::write(dir.path().join("d.pdf"), b"%PDF-1.4").unwrap();
        let no_pdf = ctx.clone().with_media(super::super::MediaSupport { images: true, pdf: false });
        let err = ReadFile.call_rich(serde_json::json!({"path": "d.pdf"}), &no_pdf).await.unwrap_err();
        assert!(format!("{err:?}").contains("pdftotext"), "{err:?}");
        assert!(ReadFile.call_rich(serde_json::json!({"path": "a.PNG"}), &no_pdf).await.is_ok());
        // Text files still go through the normal path.
        std::fs::write(dir.path().join("t.txt"), "hi\n").unwrap();
        let t = ReadFile.call_rich(serde_json::json!({"path": "t.txt"}), &ctx).await.unwrap();
        assert!(t.attachments.is_empty() && t.text.contains("hi"));
    }
    use serde_json::json;

    #[tokio::test]
    async fn reads_with_line_numbers_and_paging() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\r\ntwo\nthree\n").unwrap();
        let ctx = ToolContext::new(dir.path());

        let out = ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert_eq!(out, "     1\tone\n     2\ttwo\n     3\tthree\n");

        let out = ReadFile
            .call(json!({"path": "a.txt", "offset": 2, "limit": 1}), &ctx)
            .await
            .unwrap();
        assert_eq!(out, "     2\ttwo\n\n(showing lines 2-2 of 3; next offset: 3)");
    }

    #[tokio::test]
    async fn a_large_limit_returns_a_complete_page_and_a_usable_next_offset() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=40).map(|n| format!("row {n} {}", "x".repeat(1900)) + "\n").collect();
        std::fs::write(dir.path().join("wide.txt"), text).unwrap();
        let ctx = ToolContext::new(dir.path());
        let page = ReadFile.call(json!({"path": "wide.txt", "offset": 2, "limit": usize::MAX}), &ctx).await.unwrap();
        assert!(page.chars().count() <= MAX_TOOL_OUTPUT_CHARS);
        let next: usize = page.rsplit_once("next offset: ").unwrap().1.trim_end_matches(')').parse().unwrap();
        let rows: Vec<_> = page.lines().filter(|line| line.contains('\t')).collect();
        assert_eq!(rows.len(), next - 2);
        assert!(rows.last().unwrap().contains(&format!("row {} ", next - 1)));
        let tail = ReadFile.call(json!({"path": "wide.txt", "offset": next, "limit": 1}), &ctx).await.unwrap();
        assert!(tail.contains(&format!("row {next} ")));
    }

    #[tokio::test]
    async fn an_unchanged_reread_is_answered_briefly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let ctx = ToolContext::new(dir.path());
        let first = ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert!(first.contains("one"));
        let again = ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert!(again.contains("has not changed") && !again.contains("one"), "{again}");
        // Another range is new.
        let part = ReadFile.call(json!({"path": "a.txt", "offset": 2}), &ctx).await.unwrap();
        assert!(part.contains("two"), "{part}");
        // A change shows the new content.
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let changed = ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert!(changed.contains("three"), "{changed}");
        // After compaction (or a subagent) the content is shown again.
        ctx.forget_reads();
        assert!(ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap().contains("three"));
        let sub = ctx.with_fresh_reads();
        assert!(ReadFile.call(json!({"path": "a.txt"}), &sub).await.unwrap().contains("three"));
        // A failed read is not remembered.
        let err = ReadFile.call(json!({"path": "a.txt", "offset": 99}), &ctx).await;
        assert!(err.is_err());
        assert!(ReadFile.call(json!({"path": "a.txt", "offset": 99}), &ctx).await.is_err(), "still an error, not 'unchanged'");
    }

    #[tokio::test]
    async fn missing_file_error_mentions_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = ReadFile
            .call(json!({"path": "nope.txt"}), &ToolContext::new(dir.path()))
            .await
            .unwrap_err();
        assert!(err.render().starts_with("failed to read `"), "{}", err.render());
        assert!(err.render().contains("nope.txt"));
    }
}
