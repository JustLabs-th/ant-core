//! The window's commands for the engine (Codex) and for the files it reads: skills and lessons.

use std::path::Path;

use crate::codex::{self, Codex};
use crate::{home, lessons, skills};
use serde_json::Value;
use tauri::{AppHandle, State};

#[tauri::command]
pub async fn codex_connect(app: AppHandle, codex: State<'_, Codex>) -> Result<Value, String> {
    codex.connect(app).await
}

#[tauri::command]
pub async fn codex_disconnect(codex: State<'_, Codex>) -> Result<(), String> {
    codex.disconnect().await;
    Ok(())
}

#[tauri::command]
pub async fn codex_pending(codex: State<'_, Codex>) -> Result<Value, String> {
    codex.pending().await
}

#[tauri::command]
pub async fn codex_respond(codex: State<'_, Codex>, connection_id: u64, id: Value, decision: String, answer: Option<String>) -> Result<(), String> {
    codex.respond(connection_id, id, &decision, answer.as_deref()).await
}

#[tauri::command]
pub async fn codex_request(codex: State<'_, Codex>, method: String, params: Value) -> Result<Value, String> {
    codex.request(&method, params).await
}

/// The running Codex's version, as its user agent names it.
#[tauri::command]
pub async fn engine_version(codex: State<'_, Codex>) -> Result<String, String> {
    codex.version().await.ok_or_else(|| "Codex is not running".to_owned())
}

// ---- skills ----

#[tauri::command]
pub fn skill_save(input: skills::SkillSaveInput) -> Result<skills::SkillSaved, String> {
    skills::save(&home::user_home()?, &input)
}

#[tauri::command]
pub fn skill_read(project: String, name: String) -> Result<skills::SkillText, String> {
    skills::read(&home::user_home()?, &home::ant_home()?, Path::new(&project), &name)
}

#[tauri::command]
pub fn skill_write(project: String, name: String, content: String) -> Result<(), String> {
    skills::write(&home::user_home()?, &home::ant_home()?, Path::new(&project), &name, &content)
}

// ---- lessons ----

#[tauri::command]
pub fn lessons_list(project: Option<String>) -> Result<lessons::LessonsView, String> {
    let (codex_home, _) = codex::codex_home()?;
    lessons::list(&codex_home, &home::ant_home()?, project.as_deref().map(Path::new))
}

#[tauri::command]
pub fn lesson_remove(path: String, lesson: String) -> Result<(), String> {
    let path = Path::new(&path);
    if !lessons::is_lessons_file(path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::remove(path, &lesson)
}

#[tauri::command]
pub fn lesson_update(path: String, old: String, new: String) -> Result<(), String> {
    let path = Path::new(&path);
    if !lessons::is_lessons_file(path) {
        return Err(format!("{} is not a lessons file", path.display()));
    }
    lessons::replace(path, &old, &new)
}
