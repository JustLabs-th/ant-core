//! Where ant-queen is, as IT says on a machine in a file it deploys (`queen.toml`, exported by ant-queen), so a new
//! address, or another company's queen, needs no new build of ant-drones and no new enrollment of a worker.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The file's name in the machine-wide folder IT deploys to.
pub const FILE: &str = "queen.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueenFile {
    url: String,
}

/// Where the file is on this machine: `%ProgramData%\Ant` on Windows, `/Library/Application Support/Ant` on macOS,
/// `/etc/ant` elsewhere. `None` on a Windows machine without `ProgramData`.
pub fn machine_path() -> Option<PathBuf> {
    #[cfg(windows)]
    let folder = std::env::var_os("ProgramData").map(|data| PathBuf::from(data).join("Ant"));
    #[cfg(target_os = "macos")]
    let folder = Some(PathBuf::from("/Library/Application Support/Ant"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let folder = Some(PathBuf::from("/etc/ant"));
    folder.map(|folder| folder.join(FILE))
}

/// Queen's address from the file's text: its `url`, without a trailing `/` or `/v1`, so the file reads the same
/// whether IT copied the address of the Admin UI or the gateway's.
pub fn parse(text: &str) -> Result<String, String> {
    let file: QueenFile = toml::from_str(text).map_err(|error| format!("it is not a queen.toml Ant Queen exports: {}", error.message()))?;
    let url = file.url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/v1").unwrap_or(url).trim_end_matches('/');
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("its url must start with https:// ({url:?})"));
    }
    Ok(url.to_owned())
}

/// Queen's address from the file at `path`; `None` when there is no file.
pub fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).map(Some).map_err(|error| format!("{} cannot be used: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Queen's address as this machine's file says; `None` when IT deployed none.
pub fn on_this_machine() -> Result<Option<String>, String> {
    machine_path().map_or(Ok(None), |path| read(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_the_same_whether_it_names_queen_or_its_gateway() {
        for text in ["url = \"https://queen.example\"", "url = \"https://queen.example/\"", "url = \"https://queen.example/v1\"", "# exported\nurl = \" https://queen.example/v1/ \"\n"] {
            assert_eq!(parse(text).unwrap(), "https://queen.example", "{text}");
        }
    }

    #[test]
    fn reads_the_file_ant_queen_exports() {
        // As ant-queen's queenFileTOML writes it (internal/transport/http/queen_file.go).
        let exported = "# Where Ant Queen is, for ant-drones and ant-worker on this machine. Exported by Ant Queen.\n\
                        # Deploy as %ProgramData%\\Ant\\queen.toml on Windows, ...\n\
                        url = \"https://ant-queen.example\"\n";
        assert_eq!(parse(exported).unwrap(), "https://ant-queen.example");
    }

    #[test]
    fn a_file_that_is_not_queens_is_refused_with_why() {
        assert!(parse("").unwrap_err().contains("queen.toml"));
        assert!(parse("url = \"https://q\"\nmodel = \"x\"").is_err(), "unknown keys are a mistake, not ignored");
        assert!(parse("url = \"queen.example\"").unwrap_err().contains("https://"));
    }

    #[test]
    fn a_machine_without_the_file_has_no_address_from_it() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(read(&folder.path().join(FILE)).unwrap(), None);
        std::fs::write(folder.path().join(FILE), "url = \"https://queen.example\"").unwrap();
        assert_eq!(read(&folder.path().join(FILE)).unwrap().as_deref(), Some("https://queen.example"));
        std::fs::write(folder.path().join(FILE), "url = 3").unwrap();
        assert!(read(&folder.path().join(FILE)).unwrap_err().contains(FILE));
    }
}
