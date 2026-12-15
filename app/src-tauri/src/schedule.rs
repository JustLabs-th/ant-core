//! Scheduled tasks: prompts ant runs by itself, each in a new session of
//! its project.
//!
//! Every task is a skill of its own, `~/.ant/scheduled-tasks/<id>/SKILL.md`
//! (frontmatter `name` and `description`, then the prompt), so it can be
//! read and edited like any skill. When and where it runs is kept in
//! `~/.ant/schedules.json`: a 5-field cron expression in local time, or one
//! moment (`fire_at`), or neither (run by hand only).
//!
//! Tasks run while the app is open. One that came due while it was closed runs once when it opens.
//! The app only keeps time ([`start_clock`]): a due task goes to the window as `schedule-fire`, and
//! the window starts a Codex session with it like a typed message, so approvals and output show as
//! usual.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local, TimeZone};
use croner::Cron;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};

/// Serialises changes to the files between the clock and the requests.
pub type Lock = Arc<Mutex<()>>;

/// When and where a task runs (`schedules.json`). The prompt is in its SKILL.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    id: String,
    /// What the list shows, in the user's own words.
    title: String,
    /// The project folder the session runs in.
    cwd: PathBuf,
    /// 5-field cron in local time; `None` with `fire_at` `None` means by hand only.
    #[serde(default)]
    cron: Option<String>,
    /// One run at this moment (RFC 3339), then the task turns itself off.
    #[serde(default)]
    fire_at: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
    /// Unix seconds.
    created_at: i64,
    #[serde(default)]
    last_run: Option<i64>,
}

fn yes() -> bool {
    true
}

/// A task as the page sees it: its schedule plus its skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    /// Empty when adding: one is made from the title.
    #[serde(default)]
    pub id: String,
    pub title: String,
    pub description: String,
    pub prompt: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub fire_at: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub last_run: Option<i64>,
    /// Unix seconds of the next run; filled in for the page.
    #[serde(default)]
    pub next_run: Option<i64>,
    /// The task's SKILL.md, for people who want to open it.
    #[serde(default)]
    pub skill_path: Option<PathBuf>,
}

fn parse_cron(text: &str) -> Result<Cron, String> {
    if text.split_whitespace().count() != 5 {
        return Err(format!("`{text}` needs 5 fields: minute hour day-of-month month day-of-week"));
    }
    Cron::new(text.trim()).parse().map_err(|e| format!("`{text}` is not a valid cron expression: {e}"))
}

fn parse_fire_at(text: &str) -> Result<DateTime<Local>, String> {
    DateTime::parse_from_rfc3339(text.trim())
        .map(|t| t.with_timezone(&Local))
        .map_err(|_| format!("`{text}` is not a date and time"))
}

impl Meta {
    /// When the task should next run, counted from its last run (or its
    /// creation). A time already past means it is due now.
    fn due_at(&self) -> Option<DateTime<Local>> {
        if !self.enabled {
            return None;
        }
        if let Some(at) = &self.fire_at {
            return if self.last_run.is_some() { None } else { parse_fire_at(at).ok() };
        }
        let cron = parse_cron(self.cron.as_deref()?).ok()?;
        let since = Local.timestamp_opt(self.last_run.unwrap_or(self.created_at), 0).single()?;
        cron.find_next_occurrence(&since, false).ok()
    }
}

fn root(home: &Path) -> PathBuf {
    home.join("scheduled-tasks")
}

fn meta_file(home: &Path) -> PathBuf {
    home.join("schedules.json")
}

fn skill_file(home: &Path, id: &str) -> PathBuf {
    root(home).join(id).join("SKILL.md")
}

/// `description` and the prompt from a SKILL.md.
fn read_skill(path: &Path) -> (String, String) {
    let Ok(text) = std::fs::read_to_string(path) else { return (String::new(), String::new()) };
    let text = text.trim_start_matches('\u{feff}');
    let Some(rest) = text.strip_prefix("---") else { return (String::new(), text.trim().to_owned()) };
    let Some((front, body)) = rest.split_once("\n---") else { return (String::new(), text.trim().to_owned()) };
    let description = front
        .lines()
        .find_map(|l| l.trim().strip_prefix("description:"))
        .map(|d| d.trim().trim_matches('"').to_owned())
        .unwrap_or_default();
    (description, body.trim().to_owned())
}

fn write_skill(home: &Path, id: &str, description: &str, prompt: &str) -> Result<PathBuf, String> {
    let path = skill_file(home, id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let description = description.replace(['\n', '\r'], " ");
    let text = format!("---\nname: {id}\ndescription: {}\n---\n\n{}\n", serde_json::to_string(description.trim()).unwrap_or_default(), prompt.trim());
    std::fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

fn read_meta(home: &Path) -> Result<Vec<Meta>, String> {
    let path = meta_file(home);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{} is not valid: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

fn write_meta(home: &Path, list: &[Meta]) -> Result<(), String> {
    let path = meta_file(home);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(list).map_err(|e| e.to_string())?)
        .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("could not save {}: {e}", path.display()))
}

fn to_task(home: &Path, m: &Meta) -> Task {
    let path = Some(skill_file(home, &m.id));
    let (description, prompt) = path.as_deref().map(read_skill).unwrap_or_default();
    Task {
        id: m.id.clone(),
        title: m.title.clone(),
        description,
        prompt,
        cwd: m.cwd.clone(),
        cron: m.cron.clone(),
        fire_at: m.fire_at.clone(),
        enabled: m.enabled,
        last_run: m.last_run,
        next_run: m.due_at().map(|t| t.timestamp()),
        skill_path: path,
    }
}

/// A kebab-case id from the title, not yet taken.
fn new_id(title: &str, taken: &[String]) -> String {
    let base = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if base.is_empty() { "task".to_owned() } else { base };
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// What the page needs to start the run.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Fire {
    id: String,
    name: String,
    cwd: PathBuf,
    prompt: String,
}

/// The `schedule/fired` notification for a task, or `None` when its SKILL.md has no prompt.
fn fire(home: &Path, m: &Meta) -> Option<Value> {
    let (_, prompt) = read_skill(&skill_file(home, &m.id));
    if prompt.trim().is_empty() {
        eprintln!("scheduled task {} has no prompt in its SKILL.md; skipped", m.id);
        return None;
    }
    serde_json::to_value(Fire { id: m.id.clone(), name: m.title.clone(), cwd: m.cwd.clone(), prompt }).ok()
}

/// Marks every due task as run, turning one-time tasks off, and returns them.
fn take_due(home: &Path, now: DateTime<Local>) -> Result<Vec<Meta>, String> {
    let mut list = read_meta(home)?;
    let mut due = Vec::new();
    for m in &mut list {
        if m.due_at().is_some_and(|t| t <= now) {
            m.last_run = Some(now.timestamp());
            if m.fire_at.is_some() {
                m.enabled = false;
            }
            due.push(m.clone());
        }
    }
    if !due.is_empty() {
        write_meta(home, &list)?;
    }
    Ok(due)
}

/// The tasks that are due now, as `schedule-fire` payloads; they count as run. Called by the clock.
fn due_now(home: &Path, lock: &Lock) -> Vec<Value> {
    let _guard = lock.lock();
    match take_due(home, Local::now()) {
        Ok(due) => due.iter().filter_map(|m| fire(home, m)).collect(),
        Err(e) => {
            eprintln!("scheduled tasks: {e}");
            Vec::new()
        }
    }
}

fn all(home: &Path) -> Result<Vec<Task>, String> {
    Ok(read_meta(home)?.iter().map(|m| to_task(home, m)).collect())
}

/// Every task, with when it runs next.
pub fn list(home: &Path, lock: &Lock) -> Result<Vec<Task>, String> {
    let _guard = lock.lock();
    all(home)
}

/// Adds (empty id) or replaces a task: its SKILL.md and its schedule.
pub fn save(home: &Path, lock: &Lock, task: &Task) -> Result<Vec<Task>, String> {
    let title = task.title.trim();
    if title.is_empty() {
        return Err("give the task a name".into());
    }
    if task.prompt.trim().is_empty() {
        return Err("write what ant should do".into());
    }
    if !task.cwd.is_dir() {
        return Err(format!("the project folder {} does not exist", task.cwd.display()));
    }
    let cron = task.cron.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned);
    let fire_at = task.fire_at.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned);
    if cron.is_some() && fire_at.is_some() {
        return Err("choose a repeating schedule or one time, not both".into());
    }
    if let Some(c) = &cron {
        parse_cron(c)?;
    }
    let now = Local::now();
    if let Some(at) = &fire_at
        && parse_fire_at(at)? <= now
        && task.enabled
    {
        return Err("the one-time run must be in the future".into());
    }

    let _guard = lock.lock();
    let mut metas = read_meta(home)?;
    let taken: Vec<String> = metas.iter().map(|m| m.id.clone()).collect();
    let id = if task.id.trim().is_empty() { new_id(title, &taken) } else { task.id.trim().to_owned() };
    let existing = metas.iter().position(|m| m.id == id);
    let changed_when = existing.is_none_or(|i| metas[i].cron != cron || metas[i].fire_at != fire_at);
    let meta = Meta {
        id: id.clone(),
        title: title.to_owned(),
        cwd: task.cwd.clone(),
        cron,
        fire_at,
        enabled: task.enabled,
        // A new schedule counts from now, so it does not fire at once for a past time.
        created_at: if changed_when { now.timestamp() } else { existing.map_or(now.timestamp(), |i| metas[i].created_at) },
        last_run: if changed_when { None } else { existing.and_then(|i| metas[i].last_run) },
    };
    write_skill(home, &id, &task.description, &task.prompt)?;
    match existing {
        Some(i) => metas[i] = meta,
        None => metas.push(meta),
    }
    write_meta(home, &metas)?;
    all(home)
}

/// Removes a task and its skill folder.
pub fn remove(home: &Path, lock: &Lock, id: &str) -> Result<Vec<Task>, String> {
    let _guard = lock.lock();
    let mut metas = read_meta(home)?;
    metas.retain(|m| m.id != id);
    write_meta(home, &metas)?;
    if !id.is_empty() && !id.contains(['/', '\\', '.']) {
        let dir = root(home).join(id);
        if dir.is_dir() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("could not remove {}: {e}", dir.display()))?;
        }
    }
    all(home)
}

/// The `schedule-fire` payload to run a task now; its schedule is unchanged.
pub fn run_now(home: &Path, lock: &Lock, id: &str) -> Result<Value, String> {
    let _guard = lock.lock();
    let metas = read_meta(home)?;
    let m = metas.iter().find(|m| m.id == id).ok_or("this task no longer exists")?;
    fire(home, m).ok_or_else(|| "this task has no prompt to run".to_owned())
}

/// Checks for due tasks (catching up on ones missed while the app was closed) and then every 20 seconds while
/// the app runs, sending each to the window as `schedule-fire`.
pub fn start_clock(app: AppHandle, home: PathBuf, lock: Lock) {
    tauri::async_runtime::spawn(async move {
        // Let the page load and start listening first.
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        loop {
            let (h, l) = (home.clone(), lock.clone());
            let due = tokio::task::spawn_blocking(move || due_now(&h, &l)).await.unwrap_or_default();
            for payload in due {
                let _ = app.emit("schedule-fire", payload);
            }
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        }
    });
}

// ---- the Scheduled page ----

/// Ant's home and the lock the page shares with the clock.
pub struct Schedules {
    pub home: PathBuf,
    pub lock: Lock,
}

#[tauri::command]
pub fn schedules_list(s: State<'_, Schedules>) -> Result<Vec<Task>, String> {
    list(&s.home, &s.lock)
}

#[tauri::command]
pub fn schedule_save(s: State<'_, Schedules>, task: Task) -> Result<Vec<Task>, String> {
    save(&s.home, &s.lock, &task)
}

#[tauri::command]
pub fn schedule_remove(s: State<'_, Schedules>, id: String) -> Result<Vec<Task>, String> {
    remove(&s.home, &s.lock, &id)
}

#[tauri::command]
pub fn schedule_run_now(app: AppHandle, s: State<'_, Schedules>, id: String) -> Result<Vec<Task>, String> {
    let payload = run_now(&s.home, &s.lock, &id)?;
    app.emit("schedule-fire", payload).map_err(|e| e.to_string())?;
    list(&s.home, &s.lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(cron: Option<&str>, fire_at: Option<&str>, created: &str, last: Option<&str>) -> Meta {
        let ts = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().timestamp();
        Meta {
            id: "t".into(),
            title: "T".into(),
            cwd: ".".into(),
            cron: cron.map(Into::into),
            fire_at: fire_at.map(Into::into),
            enabled: true,
            created_at: ts(created),
            last_run: last.map(ts),
        }
    }

    #[test]
    fn cron_counts_from_the_last_run_so_missed_runs_catch_up_once() {
        // Cron is evaluated in the host's timezone; use local wall time rather than assuming UTC+7.
        let monday = Local.with_ymd_and_hms(2026, 11, 9, 9, 0, 0).single().unwrap();
        let tuesday = Local.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).single().unwrap();
        let m = meta(Some("0 9 * * 1-5"), None, "2026-11-01T00:00:00+07:00", Some(&monday.to_rfc3339()));
        let due = m.due_at().unwrap();
        assert_eq!(due.timestamp(), tuesday.timestamp());
        // Compare to a fixed later time, independent of the test execution date.
        let later = Local.with_ymd_and_hms(2026, 11, 11, 9, 0, 0).single().unwrap();
        assert!(due <= later);
    }

    #[test]
    fn one_time_tasks_run_once() {
        let m = meta(None, Some("2030-01-01T08:00:00+07:00"), "2026-11-01T00:00:00+07:00", None);
        assert!(m.due_at().is_some());
        let ran = meta(None, Some("2030-01-01T08:00:00+07:00"), "2026-11-01T00:00:00+07:00", Some("2030-01-01T08:00:00+07:00"));
        assert!(ran.due_at().is_none());
        let manual = meta(None, None, "2026-11-01T00:00:00+07:00", None);
        assert!(manual.due_at().is_none());
    }

    #[test]
    fn bad_input_is_refused() {
        assert!(parse_cron("0 9 * *").is_err());
        assert!(parse_cron("61 9 * * *").is_err());
        assert!(parse_cron("*/15 * * * *").is_ok());
        assert!(parse_fire_at("tomorrow").is_err());
    }

    #[test]
    fn skill_files_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SKILL.md");
        std::fs::write(&path, "---\nname: morning\ndescription: \"Check the build\"\n---\n\nRun the tests.\n").unwrap();
        assert_eq!(read_skill(&path), ("Check the build".to_owned(), "Run the tests.".to_owned()));
        assert_eq!(new_id("Morning check!", &[]), "morning-check");
        assert_eq!(new_id("Morning check", &["morning-check".into()]), "morning-check-2");
    }

    #[test]
    fn a_task_that_came_due_while_nothing_was_connected_fires_once() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let lock = Lock::default();
        // Every minute, created long ago and never run: due at the first look.
        let m = Meta {
            id: "build-check".into(),
            title: "Build check".into(),
            cwd: project.path().to_owned(),
            cron: Some("* * * * *".into()),
            fire_at: None,
            enabled: true,
            created_at: 1_700_000_000,
            last_run: None,
        };
        write_meta(home.path(), &[m]).unwrap();
        write_skill(home.path(), "build-check", "Check the build", "Run the tests.").unwrap();

        let due = due_now(home.path(), &lock);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0]["id"], "build-check");
        assert_eq!(due[0]["prompt"], "Run the tests.");
        // It counts as run, so the next look finds nothing until the next minute.
        assert!(due_now(home.path(), &lock).is_empty());
    }

    #[test]
    fn a_task_without_a_prompt_is_skipped_rather_than_started() {
        let home = tempfile::tempdir().unwrap();
        let lock = Lock::default();
        let m = Meta {
            id: "empty".into(),
            title: "Empty".into(),
            cwd: ".".into(),
            cron: Some("* * * * *".into()),
            fire_at: None,
            enabled: true,
            created_at: 1_700_000_000,
            last_run: None,
        };
        write_meta(home.path(), &[m]).unwrap();
        assert!(due_now(home.path(), &lock).is_empty());
    }
}
