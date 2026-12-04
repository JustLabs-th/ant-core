//! Saving, reading and editing skills (a folder holding a `SKILL.md`) where Codex finds them:
//! `<project>/.agents/skills/<name>/` for a project, `~/.agents/skills/<name>/` for the person. Skills made with the
//! Ant engine stay in `~/.ant/skills`, which Codex is given as an extra place to look ([`OLD_ROOT`]).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The Ant engine's skills folder, under Ant's home.
pub const OLD_ROOT: &str = "skills";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSaveInput {
    /// `project` or `global`.
    pub scope: String,
    pub project_path: Option<String>,
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SkillSaved {
    pub name: String,
    pub dir: String,
    /// Path of the written `SKILL.md`.
    pub path: String,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SkillText {
    pub name: String,
    pub path: String,
    pub content: String,
    pub editable: bool,
}

/// Where skills live for the person (`~/.agents/skills`) and for a project (`<project>/.agents/skills`).
fn agents_skills(dir: &Path) -> PathBuf {
    dir.join(".agents").join("skills")
}

/// Skill folder names are lowercase letters, digits and single hyphens, so they cannot carry a path separator or
/// `..` and can only ever name one folder under a skills root.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// The file must open with front matter whose `name` matches the folder and that has a `description`.
fn check_content(name: &str, content: &str) -> Result<(), String> {
    let mut lines = content.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err("SKILL.md must start with a `---` front matter block".into());
    }
    let (mut found_name, mut has_description, mut closed) = (None, false, false);
    for line in lines {
        let line = line.trim_end();
        if line.trim() == "---" {
            closed = true;
            break;
        }
        if let Some(value) = line.strip_prefix("name:") {
            found_name = Some(value.trim().trim_matches(['"', '\'']).to_owned());
        } else if let Some(value) = line.strip_prefix("description:") {
            has_description = !value.trim().trim_matches(['"', '\'']).is_empty();
        }
    }
    if !closed {
        return Err("The front matter block is not closed with `---`".into());
    }
    if found_name.as_deref() != Some(name) {
        return Err(format!("The front matter `name` must be `{name}`"));
    }
    if !has_description {
        return Err("The front matter needs a non-empty `description`".into());
    }
    Ok(())
}

fn skills_root(user_home: &Path, input: &SkillSaveInput) -> Result<PathBuf, String> {
    match input.scope.as_str() {
        "project" => {
            let project = PathBuf::from(input.project_path.as_deref().ok_or("This project has no folder")?);
            if !project.is_absolute() || !project.is_dir() {
                return Err("The project folder does not exist".into());
            }
            Ok(agents_skills(&project))
        }
        "global" => Ok(agents_skills(user_home)),
        _ => Err("Unknown skill location".into()),
    }
}

/// Writes beside the target and renames, so a failure never leaves a half-written SKILL.md.
fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    let temp = path.with_extension("md.tmp");
    fs::write(&temp, content).map_err(|e| format!("Could not write {}: {e}", temp.display()))?;
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("Could not save {}: {e}", path.display())
    })
}

fn save_in(root: &Path, name: &str, content: &str, overwrite: bool) -> Result<SkillSaved, String> {
    if !valid_name(name) {
        return Err("Use 1-64 lowercase letters, digits and single hyphens for the skill name".into());
    }
    check_content(name, content)?;
    let dir = root.join(name);
    let path = dir.join("SKILL.md");
    if path.exists() && !overwrite {
        return Err(format!("A skill named `{name}` already exists here"));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    write_atomic(&path, content)?;
    Ok(SkillSaved { name: name.to_owned(), dir: dir.display().to_string(), path: path.display().to_string() })
}

/// Saves a new skill (or, with `overwrite`, replaces one) for a project or for the person.
pub fn save(user_home: &Path, input: &SkillSaveInput) -> Result<SkillSaved, String> {
    save_in(&skills_root(user_home, input)?, &input.name, &input.content, input.overwrite)
}

/// The SKILL.md of the skill `name` this project sees: the project's own first, then the person's, then one made
/// with the Ant engine. Found by name, never by a path from the window.
fn find(user_home: &Path, ant_home: &Path, project: &Path, name: &str) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(format!("no skill named `{name}`"));
    }
    [agents_skills(project), agents_skills(user_home), ant_home.join(OLD_ROOT)]
        .into_iter()
        .map(|root| root.join(name).join("SKILL.md"))
        .find(|file| file.is_file())
        .ok_or_else(|| format!("no skill named `{name}`"))
}

/// The whole SKILL.md of one skill, to show and edit.
pub fn read(user_home: &Path, ant_home: &Path, project: &Path, name: &str) -> Result<SkillText, String> {
    let path = find(user_home, ant_home, project, name)?;
    let content = fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    Ok(SkillText { name: name.to_owned(), path: path.display().to_string(), content, editable: true })
}

/// Saves an edited SKILL.md over the skill's own file.
pub fn write(user_home: &Path, ant_home: &Path, project: &Path, name: &str, content: &str) -> Result<(), String> {
    let path = find(user_home, ant_home, project, name)?;
    check_content(name, content)?;
    write_atomic(&path, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "---\nname: weekly-report\ndescription: Summarise the week\n---\n\n# Weekly report\n";

    fn input(scope: &str, project: Option<&Path>) -> SkillSaveInput {
        SkillSaveInput {
            scope: scope.into(),
            project_path: project.map(|p| p.display().to_string()),
            name: "weekly-report".into(),
            content: GOOD.into(),
            overwrite: false,
        }
    }

    #[test]
    fn names_cannot_escape_the_skills_folder() {
        for bad in ["", "../x", "a/b", "a\\b", "UPPER", "-x", "x-", "a--b", "has space", "dot.name"] {
            assert!(!valid_name(bad), "{bad:?} should be rejected");
        }
        for good in ["weekly-report", "a", "x1-y2"] {
            assert!(valid_name(good), "{good:?} should be accepted");
        }
        assert!(!valid_name(&"a".repeat(65)));
    }

    #[test]
    fn skills_are_saved_where_codex_finds_them() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let mine = save(home.path(), &input("global", None)).unwrap();
        assert_eq!(PathBuf::from(&mine.path), home.path().join(".agents").join("skills").join("weekly-report").join("SKILL.md"));
        let ours = save(home.path(), &input("project", Some(project.path()))).unwrap();
        assert_eq!(PathBuf::from(&ours.path), project.path().join(".agents").join("skills").join("weekly-report").join("SKILL.md"));
        assert!(save(home.path(), &input("global", None)).unwrap_err().contains("already exists"));
        assert!(save(home.path(), &input("project", Some(Path::new("relative")))).is_err());
    }

    #[test]
    fn rejects_content_that_codex_would_not_load() {
        let root = tempfile::tempdir().unwrap().keep().join("skills");
        for (content, expect) in [
            ("# no front matter", "front matter"),
            ("---\nname: weekly-report\ndescription: x\n", "not closed"),
            ("---\nname: other\ndescription: x\n---\n", "must be `weekly-report`"),
            ("---\nname: weekly-report\ndescription:   \n---\n", "description"),
        ] {
            let error = save_in(&root, "weekly-report", content, false).unwrap_err();
            assert!(error.contains(expect), "{error:?} should mention {expect:?}");
        }
        assert!(!root.exists(), "nothing should be created when validation fails");
    }

    #[test]
    fn a_skill_is_found_in_the_project_first_then_the_person_then_the_old_ant_folder() {
        let home = tempfile::tempdir().unwrap();
        let ant = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        save_in(&ant.path().join(OLD_ROOT), "weekly-report", GOOD, false).unwrap();
        let old = read(home.path(), ant.path(), project.path(), "weekly-report").unwrap();
        assert_eq!(PathBuf::from(&old.path), ant.path().join(OLD_ROOT).join("weekly-report").join("SKILL.md"));
        save(home.path(), &input("project", Some(project.path()))).unwrap();
        let edited = GOOD.replace("Summarise the week", "Summarise the month");
        write(home.path(), ant.path(), project.path(), "weekly-report", &edited).unwrap();
        let project_file = project.path().join(".agents").join("skills").join("weekly-report").join("SKILL.md");
        assert_eq!(fs::read_to_string(project_file).unwrap(), edited, "the project's own skill wins");
        assert_eq!(fs::read_to_string(&old.path).unwrap(), GOOD, "the old one is untouched");
        assert!(read(home.path(), ant.path(), project.path(), "../x").is_err());
    }
}
