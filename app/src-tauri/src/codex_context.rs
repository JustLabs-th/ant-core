//! What the Ant engine tells its model about the person's skills and lessons, given to a Codex thread instead.
//! Codex finds skills only in its own folders and knows nothing of Ant's lessons, so a new thread's instructions
//! carry both. Skills are listed with the file to read; Codex has no `skill` tool to load them.

use std::path::Path;

use ant_core::lessons::Lessons;
use ant_core::skills::{SkillSet, SkillSource, load_skills};
use serde_json::{Value, json};

/// The skills and lessons for a project, read from Ant's home and the project's `.ant` folder.
pub fn for_project(ant_home: &Path, project: &Path) -> String {
    let skills = load_skills(Some(&ant_home.join("skills")), Some(&project.join(".ant").join("skills")));
    let lessons = Lessons::new(Some(ant_home), Some(project)).render(false);
    instructions(&skills, &lessons)
}

/// The skills section and the lessons section, or "" when there is neither.
fn instructions(skills: &SkillSet, lessons: &str) -> String {
    let mut out = String::new();
    // Built-in skills are part of the Ant engine and have no file to read.
    let listed: Vec<_> = skills.skills.iter().filter(|skill| skill.source != SkillSource::Builtin).collect();
    if !listed.is_empty() {
        out.push_str(
            "# Skills\nSkills are instructions for specific kinds of tasks. When a task matches a skill's description, \
             read its SKILL.md before starting and follow it. Don't read skills that don't apply.\n",
        );
        for skill in listed {
            out.push_str(&format!("- {}: {} ({})\n", skill.name, skill.description, skill.file().display()));
        }
    }
    let lessons = lessons.trim();
    if !lessons.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(lessons);
        out.push('\n');
    }
    out
}

/// Adds `text` after the instructions a new thread already carries.
pub fn add_to_thread(method: &str, params: &mut Value, text: &str) {
    if text.trim().is_empty() || !matches!(method, "thread/start" | "thread/fork") {
        return;
    }
    let Some(params) = params.as_object_mut() else { return };
    let combined = match params.get("developerInstructions").and_then(Value::as_str).map(str::trim) {
        Some(before) if !before.is_empty() => format!("{before}\n\n{}", text.trim()),
        _ => text.trim().to_owned(),
    };
    params.insert("developerInstructions".to_owned(), json!(combined));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn skill(dir: &Path, name: &str, description: &str) {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("SKILL.md"), format!("---\nname: {name}\ndescription: {description}\n---\nSteps.\n")).unwrap();
    }

    #[test]
    fn a_projects_skills_and_lessons_reach_a_codex_thread() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        skill(&home.path().join("skills"), "release", "Ship a release");
        skill(&project.path().join(".ant").join("skills"), "migrate", "Move PHP pages to Next.js");
        fs::write(home.path().join("lessons.md"), "- Use pnpm, not npm\n").unwrap();
        fs::create_dir_all(project.path().join(".ant")).unwrap();
        fs::write(project.path().join(".ant").join("lessons.md"), "- Run tests from frontend/\n").unwrap();

        let text = for_project(home.path(), project.path());
        assert!(text.contains("- release: Ship a release ("), "{text}");
        assert!(text.contains("- migrate: Move PHP pages to Next.js ("), "{text}");
        assert!(text.contains("SKILL.md)"), "the file to read: {text}");
        assert!(text.contains("Use pnpm, not npm") && text.contains("Run tests from frontend/"), "{text}");
        assert!(!text.contains("remember_lesson"), "Codex has no tool to save lessons: {text}");
    }

    #[test]
    fn nothing_to_say_adds_nothing() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let text = for_project(home.path(), project.path());
        assert!(!text.contains("# Skills") && !text.contains("Lessons"), "{text:?}");
        let mut params = json!({"cwd": "C:/work"});
        add_to_thread("thread/start", &mut params, &text);
        assert!(params.get("developerInstructions").is_none());
    }

    #[test]
    fn the_context_follows_what_a_new_thread_already_says() {
        let mut start = json!({"developerInstructions": "# Company instructions\nBe brief."});
        add_to_thread("thread/start", &mut start, "# Skills\n- a: b (x)\n");
        assert_eq!(start["developerInstructions"], "# Company instructions\nBe brief.\n\n# Skills\n- a: b (x)");
        let mut resume = json!({"threadId": "t"});
        add_to_thread("thread/resume", &mut resume, "# Skills\n");
        assert!(resume.get("developerInstructions").is_none(), "a resumed thread keeps what it has");
    }
}
