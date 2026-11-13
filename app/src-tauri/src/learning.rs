//! Settings › Learning: the saved lessons, and skills suggested from work that
//! repeated in a project's sessions.
use std::path::{Path, PathBuf};

use ant_core::lessons;
use ant_core::recipes::{self, Suggestion};
use serde::Serialize;

use crate::engine::ant_home;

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

#[tauri::command]
pub fn lessons_list(project: Option<String>) -> Result<LessonsView, String> {
    let all = lessons::Lessons::new(Some(&ant_home()?), project.as_deref().map(Path::new));
    Ok(LessonsView {
        machine: file(all.machine.clone().ok_or("no home folder")?),
        project: all.project.map(file),
    })
}

/// Deletes one lesson. Only lessons files can be changed this way.
#[tauri::command]
pub fn lesson_remove(path: String, lesson: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !lessons::is_lessons_file(&path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::remove(&path, &lesson).map(|_| ())
}

/// Rewrites one lesson. Only lessons files can be changed this way.
#[tauri::command]
pub fn lesson_update(path: String, old: String, new: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !lessons::is_lessons_file(&path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::replace(&path, &old, &new)
}

/// Work that repeated in this project, best first.
#[tauri::command]
pub async fn skill_suggestions(project: String) -> Result<Vec<Suggestion>, String> {
    let sessions = ant_home()?.join("sessions");
    tauri::async_runtime::spawn_blocking(move || recipes::suggest(&sessions, Path::new(&project)))
        .await
        .map_err(|e| e.to_string())
}
