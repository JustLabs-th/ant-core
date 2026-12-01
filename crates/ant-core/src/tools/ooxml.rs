//! Office Open XML packages (`.xlsx`, `.docx`, `.pptx`) as a list of named
//! parts, for the tools that change them. The parts the tool does not touch
//! are written back byte for byte, so styles, pictures, charts and the like
//! survive an edit.

use std::io::{Read, Write};
use std::path::Path;

/// Bigger packages are refused, rather than held in memory.
const MAX_PACKED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct Package {
    parts: Vec<(String, Vec<u8>)>,
}

impl Package {
    pub(crate) fn new(parts: Vec<(String, Vec<u8>)>) -> Self {
        Self { parts }
    }

    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("could not read it: {e}"))?;
        if meta.len() > MAX_PACKED_BYTES {
            return Err(format!("it is {} MB, more than the {} MB this tool edits", meta.len() >> 20, MAX_PACKED_BYTES >> 20));
        }
        let file = std::fs::File::open(path).map_err(|e| format!("could not open it: {e}"))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|_| {
            "it is not a readable Office file: it may be password-protected, damaged, or an old binary format".to_owned()
        })?;
        let mut total = 0u64;
        let mut parts = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).map_err(|e| format!("a part of it can't be read: {e}"))?;
            if f.is_dir() {
                continue;
            }
            total = total.saturating_add(f.size());
            if total > MAX_UNPACKED_BYTES {
                return Err("it unpacks to more than this tool will handle".to_owned());
            }
            let name = f.name().to_owned();
            let mut data = Vec::with_capacity(usize::try_from(f.size()).unwrap_or(0).min(1 << 20));
            f.read_to_end(&mut data).map_err(|e| format!("part `{name}` can't be read: {e}"))?;
            parts.push((name, data));
        }
        Ok(Self { parts })
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.parts.iter().any(|(n, _)| n == name)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&[u8]> {
        self.parts.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_slice())
    }

    pub(crate) fn get_str(&self, name: &str) -> Option<String> {
        self.get(name).and_then(|d| std::str::from_utf8(d).ok()).map(|s| s.trim_start_matches('\u{feff}').to_owned())
    }

    /// Replaces a part, or adds it at the end.
    pub(crate) fn set(&mut self, name: &str, data: Vec<u8>) {
        match self.parts.iter_mut().find(|(n, _)| n == name) {
            Some((_, d)) => *d = data,
            None => self.parts.push((name.to_owned(), data)),
        }
    }

    pub(crate) fn remove(&mut self, name: &str) {
        self.parts.retain(|(n, _)| n != name);
    }

    #[cfg(test)]
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().map(|(n, _)| n.as_str())
    }

    /// Writes the package next to `path` and moves it into place, so a failure
    /// never leaves a half-written file behind.
    pub(crate) fn write(&self, path: &Path) -> Result<(), String> {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create `{}`: {e}", dir.display()))?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".ant-office-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Match the previous File::create mode, including the process umask.
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let mut tmp = builder.tempfile_in(dir)
            .map_err(|e| format!("could not create a temporary file in `{}`: {e}", dir.display()))?;
        self.write_to(tmp.as_file_mut())?;
        tmp.persist(path).map_err(|e| {
            format!("could not replace `{}`: {} (is it open in another program?)", path.display(), e.error)
        })?;
        Ok(())
    }

    fn write_to(&self, file: &mut std::fs::File) -> Result<(), String> {
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in &self.parts {
            zip.start_file(name.as_str(), options).map_err(|e| format!("could not write part `{name}`: {e}"))?;
            zip.write_all(data).map_err(|e| format!("could not write part `{name}`: {e}"))?;
        }
        let file = zip.finish().map_err(|e| format!("could not finish the file: {e}"))?;
        file.flush().map_err(|e| format!("could not finish the file: {e}"))?;
        Ok(())
    }
}

/// Text that can go inside an XML element or attribute.
pub(crate) fn xml_escape(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

/// Why `s` can't be stored in an XML document, if it can't: control
/// characters other than tab and line breaks are not allowed in XML 1.0.
pub(crate) fn xml_unsafe(s: &str) -> Option<char> {
    s.chars().find(|&c| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{fffe}' || c == '\u{ffff}')
}

/// Removes the self-closing `<tag .../>` that holds `needle`.
pub(crate) fn remove_tag_containing(xml: &str, tag: &str, needle: &str) -> String {
    let Some(at) = xml.find(needle) else { return xml.to_owned() };
    let open = format!("<{tag}");
    let (Some(start), Some(end)) = (xml[..at].rfind(&open), xml[at..].find("/>")) else { return xml.to_owned() };
    format!("{}{}", &xml[..start], &xml[at + end + 2..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.zip");
        let pkg = Package::new(vec![("b.xml".into(), b"<b/>".to_vec()), ("a/c.xml".into(), b"<c/>".to_vec())]);
        pkg.write(&p).unwrap();
        let back = Package::read(&p).unwrap();
        assert_eq!(back.names().collect::<Vec<_>>(), ["b.xml", "a/c.xml"]);
        assert_eq!(back.get_str("a/c.xml").unwrap(), "<c/>");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_package_write_preserves_the_existing_file_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.docx");
        Package::new(vec![("word/document.xml".into(), b"original".to_vec())]).write(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let broken = Package::new(vec![
            ("word/document.xml".into(), b"first".to_vec()),
            ("word/document.xml".into(), b"duplicate".to_vec()),
        ]);
        assert!(broken.write(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(Package::read(&path).unwrap().get_str("word/document.xml").as_deref(), Some("original"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn package_write_leaves_other_staging_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join(".existing.xlsx.ant-tmp");
        std::fs::write(&other, "another writer").unwrap();
        Package::new(vec![("xl/workbook.xml".into(), b"workbook".to_vec())])
            .write(&dir.path().join("existing.xlsx")).unwrap();
        assert_eq!(std::fs::read_to_string(other).unwrap(), "another writer");
    }

    #[test]
    fn removes_one_self_closing_tag() {
        let xml = r#"<Types><Override PartName="/a" X="1"/><Override PartName="/xl/calcChain.xml" Y="2"/><Override PartName="/b"/></Types>"#;
        assert_eq!(
            remove_tag_containing(xml, "Override", "PartName=\"/xl/calcChain.xml\""),
            r#"<Types><Override PartName="/a" X="1"/><Override PartName="/b"/></Types>"#
        );
    }

    #[test]
    fn finds_characters_xml_cannot_hold() {
        assert_eq!(xml_unsafe("fine\ttext\n"), None);
        assert_eq!(xml_unsafe("a\u{1}b"), Some('\u{1}'));
    }
}
