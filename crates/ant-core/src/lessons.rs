//! Lessons: short, lasting notes the agent learned the hard way.
//!
//! A lesson is one line in a Markdown list, e.g. "- The console is cp874:
//! write script output to a UTF-8 file instead of printing it". They live in
//! `~/.ant/lessons.md` (this machine: shell, OS, tools) and
//! `<project>/.ant/lessons.md` (this project), are sent with every request,
//! and are added with the `remember_lesson` tool, which always asks the user
//! first: a wrong lesson would steer every later session.

use std::path::{Path, PathBuf};

pub const LESSONS_FILE: &str = "lessons.md";
/// Most lessons kept per file; the oldest go first.
pub const MAX_LESSONS: usize = 40;
/// Longest lesson, in characters.
pub const MAX_LESSON_CHARS: usize = 300;

#[derive(Debug, Clone, Default)]
pub struct Lessons {
    /// `~/.ant/lessons.md`.
    pub machine: Option<PathBuf>,
    /// `<project>/.ant/lessons.md`.
    pub project: Option<PathBuf>,
}

/// Which file a lesson goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonScope {
    Machine,
    Project,
}

/// What adding a lesson did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    Added,
    /// The same lesson (ignoring case and spacing) is already there.
    AlreadyKnown,
}

impl Lessons {
    /// `home` is ant's home (`~/.ant`), `project` the project's root folder.
    pub fn new(home: Option<&Path>, project: Option<&Path>) -> Self {
        Self {
            machine: home.map(|h| h.join(LESSONS_FILE)),
            project: project.map(|p| p.join(".ant").join(LESSONS_FILE)),
        }
    }

    pub fn path(&self, scope: LessonScope) -> Option<&Path> {
        match scope {
            LessonScope::Machine => self.machine.as_deref(),
            LessonScope::Project => self.project.as_deref(),
        }
    }

    /// The system prompt section. `can_save` adds how to save new ones.
    pub fn render(&self, can_save: bool) -> String {
        let machine = self.machine.as_deref().map(read).unwrap_or_default();
        let project = self.project.as_deref().map(read).unwrap_or_default();
        if machine.is_empty() && project.is_empty() && !can_save {
            return String::new();
        }
        let mut out = String::from("\n\n# Lessons learned\n");
        if !machine.is_empty() || !project.is_empty() {
            out.push_str("Learned in earlier sessions. Follow them; they save failed attempts.\n");
        }
        for (title, items) in [("On this machine", &machine), ("In this project", &project)] {
            if items.is_empty() {
                continue;
            }
            out.push_str(&format!("## {title}\n"));
            for l in items {
                out.push_str(&format!("- {l}\n"));
            }
        }
        if can_save {
            out.push_str(
                "When you fix a problem after a failed attempt and the fix will apply again (a quirk \
                 of this machine, shell, tool or project, not a detail of this one task), save it \
                 with `remember_lesson`: one short line saying what to do. Use scope `machine` for the \
                 shell, OS and installed tools, `project` for this codebase. Don't save task progress, \
                 guesses, or anything already listed.\n",
            );
        }
        out
    }
}

/// The lessons in a file, one per list item. A missing file has none.
pub fn read(path: &Path) -> Vec<String> {
    read_for_update(path).unwrap_or_default()
}

fn read_for_update(path: &Path) -> Result<Vec<String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    Ok(text.lines()
        .filter_map(|l| l.trim().strip_prefix("- "))
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect())
}

fn same(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    norm(a) == norm(b)
}

/// Checks a lesson before it is saved.
pub fn validate(lesson: &str) -> Result<String, String> {
    let lesson = lesson.trim().trim_start_matches("- ").trim();
    if lesson.is_empty() {
        return Err("the lesson is empty".into());
    }
    if lesson.contains(['\n', '\r']) {
        return Err("a lesson is one line".into());
    }
    if lesson.chars().count() > MAX_LESSON_CHARS {
        return Err(format!("a lesson is at most {MAX_LESSON_CHARS} characters; keep only what to do"));
    }
    if crate::context::holds_history_marker(lesson) {
        return Err(crate::context::HISTORY_MARKER_REFUSAL.into());
    }
    Ok(lesson.to_owned())
}

/// Adds a lesson at the end, keeping at most [`MAX_LESSONS`].
pub fn add(path: &Path, lesson: &str) -> Result<Added, String> {
    let lesson = validate(lesson)?;
    let mut items = read_for_update(path)?;
    if items.iter().any(|l| same(l, &lesson)) {
        return Ok(Added::AlreadyKnown);
    }
    items.push(lesson);
    let skip = items.len().saturating_sub(MAX_LESSONS);
    write(path, &items[skip..])?;
    Ok(Added::Added)
}

/// Removes the lesson with this text. False if it was not there.
pub fn remove(path: &Path, lesson: &str) -> Result<bool, String> {
    let items = read_for_update(path)?;
    let kept: Vec<String> = items.iter().filter(|l| !same(l, lesson)).cloned().collect();
    if kept.len() == items.len() {
        return Ok(false);
    }
    write(path, &kept)?;
    Ok(true)
}

/// Rewrites one lesson in place. Errors if `old` is not there or `new` is not a valid lesson.
pub fn replace(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let new = validate(new)?;
    let mut items = read_for_update(path)?;
    let at = items.iter().position(|l| same(l, old)).ok_or("that lesson is no longer in the file")?;
    if items.iter().enumerate().any(|(i, l)| i != at && same(l, &new)) {
        return Err("the same lesson is already saved".into());
    }
    items[at] = new;
    write(path, &items)
}

fn write(path: &Path, items: &[String]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let mut text = String::from("# Lessons\n\nOne per line. ant reads these every session; delete any that are wrong.\n\n");
    for l in items {
        text.push_str(&format!("- {l}\n"));
    }
    std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Whether `path` is a lessons file, which is always confirmed before writing.
pub fn is_lessons_file(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == LESSONS_FILE)
        && path.parent().and_then(Path::file_name).is_some_and(|n| n == ".ant")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_refuse_to_overwrite_unreadable_lesson_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lessons.md");
        let contents = [0xff, 0xfe];
        std::fs::write(&path, contents).unwrap();

        assert!(add(&path, "Use the local tool.").unwrap_err().contains("could not read"));
        assert!(remove(&path, "Use the local tool.").is_err());
        assert!(replace(&path, "old", "new").is_err());
        assert_eq!(std::fs::read(path).unwrap(), contents);
    }

    #[test]
    fn add_dedupes_caps_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".ant").join(LESSONS_FILE);
        assert_eq!(add(&path, "Use -LiteralPath for paths with [ ]").unwrap(), Added::Added);
        assert_eq!(add(&path, "  use -literalpath   for paths with [ ] ").unwrap(), Added::AlreadyKnown);
        assert_eq!(read(&path), ["Use -LiteralPath for paths with [ ]"]);
        assert!(is_lessons_file(&path));
        assert!(validate("two\nlines").is_err());
        assert!(validate(&"x".repeat(MAX_LESSON_CHARS + 1)).is_err());
        for i in 0..MAX_LESSONS + 5 {
            add(&path, &format!("lesson {i}")).unwrap();
        }
        let items = read(&path);
        assert_eq!(items.len(), MAX_LESSONS);
        assert_eq!(items.last().unwrap(), &format!("lesson {}", MAX_LESSONS + 4), "newest kept");
        assert!(remove(&path, "lesson 44").unwrap());
        assert!(!remove(&path, "lesson 44").unwrap());
    }

    #[test]
    fn replace_edits_one_lesson_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".ant").join(LESSONS_FILE);
        for l in ["first", "second", "third"] {
            add(&path, l).unwrap();
        }
        replace(&path, "second", "second, reworded").unwrap();
        assert_eq!(read(&path), ["first", "second, reworded", "third"]);
        assert!(replace(&path, "gone", "x").is_err(), "unknown lesson");
        assert!(replace(&path, "first", "third").is_err(), "would duplicate");
        assert!(replace(&path, "first", "two\nlines").is_err(), "still validated");
    }

    #[test]
    fn render_lists_both_files_and_says_how_to_save() {
        let dir = tempfile::tempdir().unwrap();
        let lessons = Lessons::new(Some(&dir.path().join("home")), Some(&dir.path().join("proj")));
        assert_eq!(lessons.render(false), "");
        add(lessons.path(LessonScope::Machine).unwrap(), "Console is cp874: write output to a UTF-8 file").unwrap();
        add(lessons.path(LessonScope::Project).unwrap(), "Run the seed with --reset").unwrap();
        let text = lessons.render(true);
        assert!(text.contains("## On this machine\n- Console is cp874"), "{text}");
        assert!(text.contains("## In this project\n- Run the seed with --reset"), "{text}");
        assert!(text.contains("remember_lesson"));
    }
}
