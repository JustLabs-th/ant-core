//! Lessons: one-line fixes learned in earlier sessions, kept under a `## Lessons` heading in an `AGENTS.md`, which
//! Codex reads at the start of every session. The machine's lessons are in the Codex home's `AGENTS.md`, a
//! project's in the project's own. The model adds project lessons itself (its instructions say how); the window
//! lists, edits and removes them. Lessons saved by the Ant engine (`lessons.md`) move here the first time they are
//! read.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

const FILE: &str = "AGENTS.md";
const HEADING: &str = "## Lessons";
/// Where the Ant engine kept lessons: `~/.ant/lessons.md` and `<project>/.ant/lessons.md`.
const OLD_FILE: &str = "lessons.md";

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LessonFile {
    pub path: PathBuf,
    pub items: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LessonsView {
    pub machine: LessonFile,
    /// None when no project is open.
    pub project: Option<LessonFile>,
}

/// The lessons of this machine and, when one is open, of a project; old Ant lessons are moved in first.
pub fn list(codex_home: &Path, ant_home: &Path, project: Option<&Path>) -> Result<LessonsView, String> {
    let machine = codex_home.join(FILE);
    move_old(&ant_home.join(OLD_FILE), &machine)?;
    let project = match project {
        Some(dir) => {
            let file = dir.join(FILE);
            move_old(&dir.join(".ant").join(OLD_FILE), &file)?;
            Some(LessonFile { items: read(&file), path: file })
        }
        None => None,
    };
    Ok(LessonsView { machine: LessonFile { items: read(&machine), path: machine }, project })
}

/// The lessons in an `AGENTS.md`: the `- ` lines under `## Lessons`, up to the next heading.
pub fn read(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let (_, body, _) = split(&text);
    body.iter().filter_map(|line| line.trim().strip_prefix("- ")).map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect()
}

/// Deletes one lesson.
pub fn remove(path: &Path, lesson: &str) -> Result<(), String> {
    edit(path, |items| items.retain(|l| l != lesson.trim()))
}

/// Rewrites one lesson.
pub fn replace(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let new = new.split_whitespace().collect::<Vec<_>>().join(" ");
    if new.is_empty() {
        return remove(path, old);
    }
    edit(path, |items| {
        for item in items.iter_mut().filter(|l| *l == old.trim()) {
            item.clone_from(&new);
        }
    })
}

/// Only an `AGENTS.md` can be changed this way, never a path the window made up.
pub fn is_lessons_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == FILE)
}

/// Adds the lessons of an Ant `lessons.md` to `target` and renames the old file, so they move once.
fn move_old(old: &Path, target: &Path) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(old) else { return Ok(()) };
    let lessons: Vec<String> = text.lines().filter_map(|l| l.trim().strip_prefix("- ")).map(|l| l.trim().to_owned()).collect();
    if !lessons.is_empty() {
        edit(target, |items| {
            for lesson in lessons {
                if !items.contains(&lesson) {
                    items.push(lesson);
                }
            }
        })?;
    }
    fs::rename(old, old.with_extension("md.moved")).map_err(|e| format!("could not set aside {}: {e}", old.display()))
}

/// Splits an `AGENTS.md` into what comes before the lessons, the lessons section's lines, and what comes after.
fn split(text: &str) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim_end() == HEADING) else { return (lines, Vec::new(), Vec::new()) };
    let end = lines[start + 1..].iter().position(|l| l.starts_with('#')).map_or(lines.len(), |n| start + 1 + n);
    (lines[..start].to_vec(), lines[start + 1..end].to_vec(), lines[end..].to_vec())
}

/// Rewrites the lessons section with `change` applied to its lessons, keeping the rest of the file as it was.
fn edit(path: &Path, change: impl FnOnce(&mut Vec<String>)) -> Result<(), String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut items = read(path);
    change(&mut items);
    let (before, _, after) = split(&text);
    let mut out: Vec<String> = before.iter().map(|l| (*l).to_owned()).collect();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if !items.is_empty() {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(HEADING.to_owned());
        out.push(String::new());
        out.extend(items.iter().map(|l| format!("- {l}")));
    }
    if !after.is_empty() {
        out.push(String::new());
        out.extend(after.iter().map(|l| (*l).to_owned()));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let body = if out.is_empty() { String::new() } else { out.join("\n") + "\n" };
    let temp = path.with_extension("md.tmp");
    fs::write(&temp, body).and_then(|()| fs::rename(&temp, path)).map_err(|e| format!("could not save {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENTS: &str = "# Project\n\nUse pnpm.\n\n## Lessons\n\n- Run tests from frontend/\n- Restart the dev server\n\n## Style\n\nTabs.\n";

    #[test]
    fn lessons_are_the_lines_under_their_heading() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        fs::write(&file, AGENTS).unwrap();
        assert_eq!(read(&file), ["Run tests from frontend/", "Restart the dev server"]);
        assert!(read(&dir.path().join("missing.md")).is_empty());
    }

    #[test]
    fn editing_a_lesson_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        fs::write(&file, AGENTS).unwrap();
        replace(&file, "Restart the dev server", "Restart  the dev\nserver in the background").unwrap();
        remove(&file, "Run tests from frontend/").unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, "# Project\n\nUse pnpm.\n\n## Lessons\n\n- Restart the dev server in the background\n\n## Style\n\nTabs.\n");
        remove(&file, "Restart the dev server in the background").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "# Project\n\nUse pnpm.\n\n## Style\n\nTabs.\n", "no empty heading left");
    }

    #[test]
    fn ant_lessons_move_into_agents_md_once() {
        let ant = tempfile::tempdir().unwrap();
        let codex = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        fs::write(ant.path().join(OLD_FILE), "- Use PowerShell syntax\n").unwrap();
        fs::create_dir_all(project.path().join(".ant")).unwrap();
        fs::write(project.path().join(".ant").join(OLD_FILE), "- Build with pnpm\n").unwrap();
        fs::write(project.path().join(FILE), "# Notes\n").unwrap();

        let view = list(codex.path(), ant.path(), Some(project.path())).unwrap();
        assert_eq!(view.machine.items, ["Use PowerShell syntax"]);
        assert_eq!(view.project.as_ref().unwrap().items, ["Build with pnpm"]);
        assert_eq!(fs::read_to_string(project.path().join(FILE)).unwrap(), "# Notes\n\n## Lessons\n\n- Build with pnpm\n");
        assert!(!ant.path().join(OLD_FILE).exists() && ant.path().join("lessons.md.moved").exists());
        // Listing again does not add them twice.
        assert_eq!(list(codex.path(), ant.path(), Some(project.path())).unwrap().machine.items.len(), 1);
    }

    #[test]
    fn only_agents_md_can_be_changed() {
        assert!(is_lessons_file(Path::new("C:/work/AGENTS.md")));
        assert!(!is_lessons_file(Path::new("C:/work/notes.md")));
    }
}
