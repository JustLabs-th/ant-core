//! `@file` mentions in what the user types: the named file is attached to
//! the message, so the model sees it without spending a tool call.
//!
//! `fix the bug in @src/main.rs` or `what is in @"my notes.txt"` or
//! `explain @screenshot.png`. A mention must start the message or follow a
//! space or an opening bracket, and name a file that exists; anything else (an email address, a
//! decorator like `@Override`) is left as ordinary text.
//!
//! The user chose these files themselves, so no permission prompt is shown,
//! unlike when the model decides to read a file.

use std::path::{Path, PathBuf};

use crate::tools::{MediaSupport, base64_encode};
use crate::types::{ContentBlock, MediaSource};

/// Text files larger than this are cut.
const MAX_TEXT_CHARS: usize = 60_000;
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
const MAX_MENTIONS: usize = 10;

/// The message content for `text`, plus notes about mentions that could
/// not be attached (for the front-end to show).
#[derive(Debug, Clone, PartialEq)]
pub struct Expanded {
    pub content: Vec<ContentBlock>,
    /// Paths that were attached.
    pub attached: Vec<PathBuf>,
    pub notes: Vec<String>,
}

/// Finds `@path` mentions, in order, without duplicates.
fn find_mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // A mention starts the text or follows a space or an opening bracket.
    let mut can_start = true;
    for (i, c) in text.char_indices() {
        if c == '@' && can_start {
            let rest = &text[i + 1..];
            let path = if let Some(quoted) = rest.strip_prefix('"') {
                quoted.split('"').next().unwrap_or("")
            } else {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                // Trailing punctuation belongs to the sentence, not the path.
                rest[..end].trim_end_matches([',', ';', ':', '!', '?', ')', '.'])
            };
            if !path.is_empty() && !out.iter().any(|p| p == path) {
                out.push(path.to_owned());
            }
        }
        can_start = c.is_whitespace() || matches!(c, '(' | '[' | '{');
    }
    out
}

fn media_type(path: &Path) -> Option<&'static str> {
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

/// Builds the user message for `text`, attaching every mentioned file that
/// exists (relative paths are resolved against `cwd`).
pub fn expand_mentions(text: &str, cwd: &Path, media: MediaSupport) -> Expanded {
    let mut out = Expanded { content: Vec::new(), attached: Vec::new(), notes: Vec::new() };
    let mut files = String::new();
    let mut blocks = Vec::new();

    for mention in find_mentions(text) {
        let path = {
            let p = Path::new(&mention);
            let joined = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
            joined.components().collect::<PathBuf>()
        };
        let Ok(meta) = std::fs::metadata(&path) else { continue }; // not a file: plain text
        if out.attached.len() >= MAX_MENTIONS {
            out.notes.push(format!("@{mention} was not attached: at most {MAX_MENTIONS} files per message"));
            continue;
        }
        if meta.is_dir() {
            let mut names: Vec<String> = std::fs::read_dir(&path)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| {
                            let n = e.file_name().to_string_lossy().into_owned();
                            if e.path().is_dir() { format!("{n}/") } else { n }
                        })
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names.truncate(200);
            files.push_str(&format!("\n\n<directory path=\"{mention}\">\n{}\n</directory>", names.join("\n")));
            out.attached.push(path);
            continue;
        }
        match media_type(&path) {
            Some(kind) => {
                let is_pdf = kind == "application/pdf";
                let (allowed, limit, what) = if is_pdf {
                    (media.pdf, MAX_PDF_BYTES, "PDFs")
                } else {
                    (media.images, MAX_IMAGE_BYTES, "images")
                };
                if !allowed {
                    out.notes.push(format!("@{mention} was not attached: this model is set up without support for {what}"));
                } else if meta.len() > limit {
                    out.notes.push(format!("@{mention} was not attached: it is {} bytes, over the {limit} byte limit", meta.len()));
                } else {
                    match std::fs::read(&path) {
                        Ok(bytes) => {
                            let source = MediaSource::base64(kind, base64_encode(&bytes));
                            blocks.push(if is_pdf {
                                ContentBlock::Document { source }
                            } else {
                                ContentBlock::Image { source }
                            });
                            out.attached.push(path);
                        }
                        Err(e) => out.notes.push(format!("@{mention} was not attached: {e}")),
                    }
                }
            }
            None => match std::fs::read(&path).map(String::from_utf8) {
                Ok(Ok(content)) => {
                    let total = content.chars().count();
                    let shown: String = content.chars().take(MAX_TEXT_CHARS).collect();
                    files.push_str(&format!("\n\n<file path=\"{mention}\">\n{}\n</file>", shown.trim_end()));
                    if total > MAX_TEXT_CHARS {
                        files.push_str(&format!(
                            "\n(only the first {MAX_TEXT_CHARS} of {total} characters of {mention} are shown; read the rest with read_file)"
                        ));
                    }
                    out.attached.push(path);
                }
                Ok(Err(_)) => out.notes.push(format!("@{mention} was not attached: it is not a text file")),
                Err(e) => out.notes.push(format!("@{mention} was not attached: {e}")),
            },
        }
    }

    let mut message = text.to_owned();
    if !files.is_empty() {
        message.push_str("\n\n[ant] Files the user mentioned:");
        message.push_str(&files);
    }
    out.content.push(ContentBlock::Text { text: message });
    out.content.extend(blocks);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_real_mentions() {
        let m = find_mentions("see @src/a.rs, and @\"my notes.txt\" but not me@example.com or x@y. Also @src/a.rs again (@b.png).");
        assert_eq!(m, ["src/a.rs", "my notes.txt", "b.png"]);
        assert!(find_mentions("no mentions @ here").is_empty());
    }

    #[test]
    fn attaches_text_images_and_dirs_and_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(dir.path().join("shot.png"), [1, 2, 3]).unwrap();
        std::fs::write(dir.path().join("bin.dat"), [0xff, 0xfe, 0x00]).unwrap();

        let e = expand_mentions(
            "explain @src/a.rs and @shot.png, list @src, skip @missing.rs @Override @bin.dat",
            dir.path(),
            MediaSupport::default(),
        );
        assert_eq!(e.attached.len(), 3);
        let ContentBlock::Text { text } = &e.content[0] else { panic!() };
        assert!(text.starts_with("explain @src/a.rs"));
        assert!(text.contains("<file path=\"src/a.rs\">\nfn a() {}\n</file>"), "{text}");
        assert!(text.contains("<directory path=\"src\">\na.rs\n</directory>"), "{text}");
        assert!(matches!(&e.content[1], ContentBlock::Image { source } if source.media_type == "image/png" && source.data == "AQID"));
        assert_eq!(e.notes.len(), 1, "{:?}", e.notes);
        assert!(e.notes[0].contains("bin.dat") && e.notes[0].contains("not a text file"));

        let no_images = MediaSupport { images: false, pdf: true };
        let e = expand_mentions("@shot.png", dir.path(), no_images);
        assert_eq!(e.content.len(), 1);
        assert!(e.notes[0].contains("images"));
    }

    #[test]
    fn plain_text_is_untouched() {
        let e = expand_mentions("hello", Path::new("."), MediaSupport::default());
        assert_eq!(e.content, vec![ContentBlock::Text { text: "hello".into() }]);
        assert!(e.attached.is_empty() && e.notes.is_empty());
    }
}
