//! Skills: folders of instructions the model loads on demand.
//!
//! A skill is a directory holding `SKILL.md`, which starts with frontmatter:
//!
//! ```text
//! ---
//! name: release-notes
//! description: Write release notes from git history. Use when asked for a changelog.
//! ---
//! Instructions in Markdown...
//! ```
//!
//! Other files in the folder (scripts, templates) can be referenced from
//! the instructions. Skills come from `~/.ant/skills/` and
//! `<project>/.ant/skills/`, and also from `.claude/skills/` and
//! `.agents/skills/` beside each (where other agents and `npx skills add` put
//! them). A project skill replaces a user skill with the same name, and an
//! `.ant` skill replaces a `.claude` or `.agents` one.
//!
//! Ant ships built-in skills too (`create-skill`); a user or project skill
//! with the same name replaces it.
//!
//! Only names and descriptions go into the system prompt. The model calls
//! the `skill` tool to load a skill's full instructions when a task matches,
//! so unused skills cost a line each.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

pub const SKILL_FILE: &str = "SKILL.md";
const MAX_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 1024;
/// Larger instruction files are cut, to protect the context window.
pub(crate) const MAX_BODY_CHARS: usize = 40_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    Builtin,
    User,
    Project,
}

impl fmt::Display for SkillSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Builtin => "built-in",
            Self::User => "user",
            Self::Project => "project",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// The skill's folder.
    /// The skill's folder (empty for built-in skills).
    pub dir: PathBuf,
    pub source: SkillSource,
    #[serde(skip)]
    builtin_body: Option<&'static str>,
}

impl Skill {
    /// Where the skill lives, for messages.
    pub fn location(&self) -> String {
        if self.source == SkillSource::Builtin {
            "built into ant".to_owned()
        } else {
            crate::workspace::display_path(&self.dir)
        }
    }

    pub fn file(&self) -> PathBuf {
        self.dir.join(SKILL_FILE)
    }

    /// Reads the instructions (the text after the frontmatter).
    pub fn read_body(&self) -> std::io::Result<String> {
        if let Some(body) = self.builtin_body {
            return Ok(body.trim().to_owned());
        }
        let text = std::fs::read_to_string(self.file())?;
        Ok(split_frontmatter(&text).map_or(text.as_str(), |(_, body)| body).trim().to_owned())
    }
}

/// A skill folder that was skipped, with a reason a person can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillProblem {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for SkillProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "skipped skill `{}`: {}", self.path.display(), self.reason)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SkillSet {
    /// Sorted by name.
    pub skills: Vec<Skill>,
    /// Broken skills are skipped and reported here instead of failing.
    pub problems: Vec<SkillProblem>,
}

impl SkillSet {
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|s| s.name == name)
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

/// Skills compiled into ant.
fn builtin_skills() -> Vec<Skill> {
    vec![Skill {
        name: "create-skill".into(),
        description: "Create or update a skill (reusable instructions for a kind of task). Use when \
                      the user asks to make, save, or change a skill, or to remember a workflow \
                      for next time."
            .into(),
        dir: PathBuf::new(),
        source: SkillSource::Builtin,
        builtin_body: Some(include_str!("skills/create-skill.md")),
    }]
}

/// Folders other agents keep skills in (`npx skills add` installs there), read
/// next to `.ant/skills`. Earlier ones lose to later ones on a shared name.
const SHARED_SKILL_DIRS: [&str; 2] = [".claude", ".agents"];

/// For `<base>/.ant/skills`: `<base>/.claude/skills`, `<base>/.agents/skills`,
/// then the folder itself. Any other folder is read alone.
fn with_shared(dir: &Path) -> Vec<PathBuf> {
    let base = (dir.file_name().is_some_and(|n| n == "skills")
        && dir.parent().and_then(Path::file_name).is_some_and(|n| n == ".ant"))
    .then(|| dir.parent().and_then(Path::parent))
    .flatten();
    let mut dirs: Vec<PathBuf> = base
        .map(|base| SHARED_SKILL_DIRS.iter().map(|d| base.join(d).join("skills")).collect())
        .unwrap_or_default();
    dirs.push(dir.to_owned());
    dirs
}

/// Loads built-in skills, then the user folders, then the project folders.
/// Missing folders are fine.
pub fn load_skills(user_dir: Option<&Path>, project_dir: Option<&Path>) -> SkillSet {
    let mut set = SkillSet { skills: builtin_skills(), problems: Vec::new() };
    let folders = [(user_dir, SkillSource::User), (project_dir, SkillSource::Project)]
        .into_iter()
        .filter_map(|(dir, source)| dir.map(|d| (d, source)))
        .flat_map(|(dir, source)| with_shared(dir).into_iter().map(move |d| (d, source)));
    for (dir, source) in folders {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for skill_dir in dirs {
            match load_one(&skill_dir, source) {
                Ok(Some(skill)) => {
                    set.skills.retain(|s| s.name != skill.name);
                    set.skills.push(skill);
                }
                Ok(None) => {} // a plain folder without SKILL.md
                Err(reason) => set.problems.push(SkillProblem { path: skill_dir.join(SKILL_FILE), reason }),
            }
        }
    }
    set.skills.sort_by(|a, b| a.name.cmp(&b.name));
    for p in &set.problems {
        tracing::warn!(path = %p.path.display(), reason = %p.reason, "skipped skill");
    }
    tracing::info!(count = set.skills.len(), "skills loaded");
    set
}

fn load_one(dir: &Path, source: SkillSource) -> Result<Option<Skill>, String> {
    let file = dir.join(SKILL_FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("could not read it: {e}")),
    };
    let (front, _) = split_frontmatter(&text).ok_or_else(|| {
        "it must start with a `---` frontmatter block holding `name:` and `description:`".to_owned()
    })?;
    let (mut name, mut description) = (None, None);
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = unquote(value.trim());
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {} // other keys are allowed and ignored
        }
    }
    let name = name.filter(|n| !n.is_empty()).ok_or("frontmatter has no `name:`")?;
    validate_name(&name)?;
    let description = description
        .filter(|d| !d.is_empty())
        .ok_or("frontmatter has no `description:`; it tells the model when to use the skill")?;
    validate_description(&description)?;
    Ok(Some(Skill { name, description, dir: dir.to_owned(), source, builtin_body: None }))
}

pub(crate) fn validate_description(description: &str) -> Result<(), String> {
    if description.trim().is_empty() {
        Err("description is empty; it tells the model when to use the skill".to_owned())
    } else if description.contains(['\n', '\r']) {
        Err("description must be a single line".to_owned())
    } else if description.chars().count() > MAX_DESCRIPTION {
        Err(format!("description is longer than {MAX_DESCRIPTION} characters"))
    } else {
        Ok(())
    }
}

pub(crate) fn validate_name(name: &str) -> Result<(), String> {
    let ok = name.len() <= MAX_NAME
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "name `{name}` must be lowercase letters, digits and `-` (at most {MAX_NAME} characters)"
        ))
    }
}

pub(crate) fn unquote(v: &str) -> String {
    let v = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(v);
    let v = v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')).unwrap_or(v);
    v.to_owned()
}

/// Splits `---\n<front>\n---\n<body>`. Tolerates a BOM and CRLF.
pub(crate) fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches('\u{feff}');
    let rest = text.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// Where skills live, with the current set. Shared by the agent, the skill
/// tools and the front-end; [`SkillLibrary::reload`] picks up changes on disk.
#[derive(Debug)]
pub struct SkillLibrary {
    user_dir: Option<PathBuf>,
    project_dir: Option<PathBuf>,
    current: RwLock<Arc<SkillSet>>,
}

impl SkillLibrary {
    pub fn load(user_dir: Option<PathBuf>, project_dir: Option<PathBuf>) -> Self {
        let set = load_skills(user_dir.as_deref(), project_dir.as_deref());
        Self { user_dir, project_dir, current: RwLock::new(Arc::new(set)) }
    }

    /// The current skills. Cheap; holds no lock.
    pub fn snapshot(&self) -> Arc<SkillSet> {
        self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Re-reads both folders.
    pub fn reload(&self) -> Arc<SkillSet> {
        let set = Arc::new(load_skills(self.user_dir.as_deref(), self.project_dir.as_deref()));
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = set.clone();
        set
    }

    /// The folder new skills of this scope go into.
    pub fn dir_for(&self, source: SkillSource) -> Option<&Path> {
        match source {
            SkillSource::User => self.user_dir.as_deref(),
            SkillSource::Project => self.project_dir.as_deref(),
            SkillSource::Builtin => None,
        }
    }
}

/// The system prompt section listing skills, or "" when there are none.
pub fn render_skills(set: &SkillSet) -> String {
    if set.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n# Skills\n\
         Skills are instructions for specific kinds of tasks. When a task matches a skill's \
         description, call the `skill` tool with its name before starting, then follow what it \
         says. Don't load skills that don't apply.\n",
    );
    for s in &set.skills {
        out.push_str(&format!("- {}: {}\n", s.name, s.description));
    }
    out
}

/// The text for a user who invoked a skill directly (e.g. `/name args`).
pub fn skill_prompt(skill: &Skill, body: &str, args: &str) -> String {
    let args = args.trim();
    let mut out = format!(
        "The user invoked the `{}` skill. Its instructions (folder: {}):\n\n<skill name=\"{}\">\n{}\n</skill>",
        skill.name,
        skill.location(),
        skill.name,
        crate::tools::truncate_chars(body, MAX_BODY_CHARS)
    );
    if args.is_empty() {
        out.push_str("\n\nFollow these instructions now.");
    } else {
        out.push_str(&format!("\n\nFollow these instructions for this request:\n{args}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_skill_replaces_builtin_and_reload_sees_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let lib = SkillLibrary::load(Some(dir.path().to_owned()), None);
        assert_eq!(lib.snapshot().get("create-skill").unwrap().source, SkillSource::Builtin);
        skill(dir.path(), "cs", "---\nname: create-skill\ndescription: mine\n---\nmy body");
        skill(dir.path(), "new", "---\nname: fresh\ndescription: new one\n---\n");
        assert!(lib.snapshot().get("fresh").is_none(), "snapshot is not live");
        let set = lib.reload();
        assert_eq!(set.get("create-skill").unwrap().read_body().unwrap(), "my body");
        assert!(lib.snapshot().get("fresh").is_some());
    }

    fn skill(root: &Path, folder: &str, text: &str) {
        let d = root.join(folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(SKILL_FILE), text).unwrap();
    }

    #[test]
    fn parses_frontmatter_with_bom_crlf_and_quotes() {
        let t = "\u{feff}---\r\nname: x\r\ndescription: \"says: hi\"\r\n---\r\nbody\r\n";
        let (front, body) = split_frontmatter(t).unwrap();
        assert!(front.contains("name: x"));
        assert_eq!(body.trim(), "body");
        assert_eq!(unquote("\"says: hi\""), "says: hi");
        assert!(split_frontmatter("no frontmatter").is_none());
        assert!(split_frontmatter("---\nname: x\n").is_none()); // unclosed
    }

    #[test]
    fn loads_overrides_and_reports_problems() {
        let dir = tempfile::tempdir().unwrap();
        let (user, project) = (dir.path().join("u"), dir.path().join("p"));
        skill(&user, "a", "---\nname: alpha\ndescription: user alpha\n---\nuser body");
        skill(&user, "b", "---\nname: beta\ndescription: beta\n---\n");
        skill(&project, "a2", "---\nname: alpha\ndescription: project alpha\n---\nproject body");
        skill(&project, "bad", "---\nname: Bad Name\ndescription: x\n---\n");
        skill(&project, "nodesc", "---\nname: nodesc\n---\n");
        skill(&project, "nofront", "just text");
        std::fs::create_dir_all(project.join("plain")).unwrap();

        let set = load_skills(Some(&user), Some(&project));
        let names: Vec<_> = set.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta", "create-skill"]);
        let alpha = set.get("alpha").unwrap();
        assert_eq!(alpha.source, SkillSource::Project);
        assert_eq!(alpha.read_body().unwrap(), "project body");
        assert_eq!(set.problems.len(), 3, "{:?}", set.problems);
        assert!(set.problems.iter().any(|p| p.reason.contains("lowercase")));
        assert!(set.problems.iter().any(|p| p.reason.contains("description")));
        assert!(set.problems.iter().any(|p| p.reason.contains("frontmatter")));
    }

    #[test]
    fn reads_claude_and_agents_skills_beside_ant() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let ant = project.join(".ant").join("skills");
        skill(&project.join(".claude/skills"), "c", "---\nname: from-claude\ndescription: c\n---\n");
        skill(&project.join(".agents/skills"), "s", "---\nname: shared\ndescription: agents\n---\nagents body");
        skill(&project.join(".claude/skills"), "s", "---\nname: shared\ndescription: claude\n---\n");
        skill(&ant, "s", "---\nname: shared\ndescription: ant\n---\nant body");
        skill(&project.join(".agents/skills"), "only", "---\nname: only-agents\ndescription: a\n---\nhi");
        let set = load_skills(None, Some(&ant));
        let names: Vec<_> = set.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["create-skill", "from-claude", "only-agents", "shared"]);
        assert_eq!(set.get("shared").unwrap().read_body().unwrap(), "ant body", ".ant wins");
        assert_eq!(set.get("only-agents").unwrap().source, SkillSource::Project);
        // A folder not named .ant/skills is read on its own.
        assert_eq!(with_shared(Path::new("/x/skills")), [PathBuf::from("/x/skills")]);
    }

    #[test]
    fn missing_dirs_and_rendering() {
        let set = load_skills(Some(Path::new("/no/such/dir")), None);
        assert_eq!(set.skills.len(), 1, "only the built-in skill");
        assert!(set.get("create-skill").unwrap().read_body().unwrap().contains("create_skill"));
        assert_eq!(render_skills(&SkillSet::default()), "");
        let set = SkillSet {
            skills: vec![Skill {
                name: "x".into(),
                description: "does x".into(),
                dir: PathBuf::from("d"),
                source: SkillSource::User,
                builtin_body: None,
            }],
            problems: vec![],
        };
        assert!(render_skills(&set).contains("- x: does x"));
        let p = skill_prompt(&set.skills[0], "do it", "  for y ");
        assert!(p.contains("<skill name=\"x\">\ndo it\n</skill>") && p.ends_with("for y"));
    }
}
