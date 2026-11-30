//! Settings › Learning: the saved lessons, and skills suggested from work that
//! repeated in a project's sessions.
use std::path::{Path, PathBuf};

use ant_core::lessons;
use ant_core::recipes::{self, Suggestion};
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LessonFile {
    path: PathBuf,
    items: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LessonsView {
    machine: LessonFile,
    /// None when no project is open.
    project: Option<LessonFile>,
}

fn file(path: PathBuf) -> LessonFile {
    LessonFile { items: lessons::read(&path), path }
}

pub fn list(home: &Path, project: Option<&str>) -> Result<LessonsView, String> {
    let all = lessons::Lessons::new(Some(home), project.map(Path::new));
    Ok(LessonsView {
        machine: file(all.machine.clone().ok_or("no home folder")?),
        project: all.project.map(file),
    })
}

/// Deletes one lesson. Only lessons files can be changed this way.
pub fn remove(path: &str, lesson: &str) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !lessons::is_lessons_file(&path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::remove(&path, lesson).map(|_| ())
}

/// Rewrites one lesson. Only lessons files can be changed this way.
pub fn update(path: &str, old: &str, new: &str) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !lessons::is_lessons_file(&path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::replace(&path, old, new)
}

/// Work that repeated in this project, best first.
pub async fn suggestions(home: &Path, project: &str) -> Result<Vec<Suggestion>, String> {
    let sessions = home.join("sessions");
    let project = project.to_owned();
    tokio::task::spawn_blocking(move || recipes::suggest(&sessions, Path::new(&project)))
        .await
        .map_err(|e| e.to_string())
}
