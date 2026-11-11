//! User-defined slash commands and subagents, each a Markdown file.
//!
//! Commands: `~/.ant/commands/<name>.md` and `<project>/.ant/commands/<name>.md`.
//! Typing `/<name> some text` sends the file's body as the prompt, with
//! `$ARGUMENTS` replaced by `some text` (or the text appended when the body
//! has no `$ARGUMENTS`). Optional frontmatter: `description:`.
//!
//! Subagents: `~/.ant/agents/<name>.md` and `<project>/.ant/agents/<name>.md`.
//! Frontmatter `description:` (required: it tells the model when to use
//! the agent), optional `tools:` (comma-separated tool names) and
//! `model:`. The body is the agent's instructions. The model runs one with
//! the `task` tool's `agent` field.
//!
//! In both cases a project file replaces a user file with the same name,
//! and broken files are skipped with a reason.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::skills::{SkillProblem, SkillSource, split_frontmatter, unquote, validate_description, validate_name};

/// A `/name` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub body: String,
    pub source: SkillSource,
    pub path: PathBuf,
}

impl CustomCommand {
    /// The prompt for `/name args`.
    pub fn prompt(&self, args: &str) -> String {
        let args = args.trim();
        if self.body.contains("$ARGUMENTS") {
            self.body.replace("$ARGUMENTS", args)
        } else if args.is_empty() {
            self.body.clone()
        } else {
            format!("{}\n\n{args}", self.body)
        }
    }
}

/// A named subagent the model can delegate to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    /// Tools it may use; `None` means the default set for `task`.
    pub tools: Option<Vec<String>>,
    /// Model to use instead of the parent's.
    pub model: Option<String>,
    pub instructions: String,
    pub source: SkillSource,
    pub path: PathBuf,
}

/// Loaded commands and agents, plus files that were skipped.
#[derive(Debug, Clone, Default)]
pub struct CustomDefinitions {
    pub commands: Vec<CustomCommand>,
    pub agents: Vec<AgentDefinition>,
    pub problems: Vec<SkillProblem>,
}

impl CustomDefinitions {
    pub fn command(&self, name: &str) -> Option<&CustomCommand> {
        self.commands.iter().find(|c| c.name == name)
    }

    pub fn agent(&self, name: &str) -> Option<&AgentDefinition> {
        self.agents.iter().find(|a| a.name == name)
    }
}

/// Fields of a definition file.
struct Parsed {
    description: Option<String>,
    tools: Option<Vec<String>>,
    model: Option<String>,
    body: String,
}

fn parse(text: &str) -> Parsed {
    let (front, body) = split_frontmatter(text).unwrap_or(("", text.trim_start_matches('\u{feff}')));
    let mut p = Parsed { description: None, tools: None, model: None, body: body.trim().to_owned() };
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = unquote(value.trim());
        match key.trim() {
            "description" => p.description = Some(value),
            "model" if !value.is_empty() => p.model = Some(value),
            "tools" if !value.is_empty() => {
                p.tools = Some(
                    value
                        .trim_matches(['[', ']'])
                        .split(',')
                        .map(|t| unquote(t.trim().trim_matches(['[', ']']).trim()))
                        .filter(|t| !t.is_empty())
                        .collect(),
                );
            }
            _ => {}
        }
    }
    p
}

/// Every `*.md` file in `dir`, sorted, as (name, path).
fn md_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")))
        .filter_map(|p| Some((p.file_stem()?.to_str()?.to_owned(), p)))
        .collect();
    out.sort();
    out
}

/// Loads `commands/` and `agents/` from the user's ant folder, then the
/// project's `.ant` folder.
pub fn load_custom(user_root: Option<&Path>, project_root: Option<&Path>) -> CustomDefinitions {
    let mut defs = CustomDefinitions::default();
    for (root, source) in [(user_root, SkillSource::User), (project_root, SkillSource::Project)] {
        let Some(root) = root else { continue };
        for (name, path) in md_files(&root.join("commands")) {
            match load_command(&name, &path, source) {
                Ok(c) => {
                    defs.commands.retain(|x| x.name != c.name);
                    defs.commands.push(c);
                }
                Err(reason) => defs.problems.push(SkillProblem { path, reason }),
            }
        }
        for (name, path) in md_files(&root.join("agents")) {
            match load_agent(&name, &path, source) {
                Ok(a) => {
                    defs.agents.retain(|x| x.name != a.name);
                    defs.agents.push(a);
                }
                Err(reason) => defs.problems.push(SkillProblem { path, reason }),
            }
        }
    }
    defs.commands.sort_by(|a, b| a.name.cmp(&b.name));
    defs.agents.sort_by(|a, b| a.name.cmp(&b.name));
    for p in &defs.problems {
        tracing::warn!(path = %p.path.display(), reason = %p.reason, "skipped definition file");
    }
    defs
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("could not read it: {e}"))
}

fn load_command(name: &str, path: &Path, source: SkillSource) -> Result<CustomCommand, String> {
    validate_name(name).map_err(|e| format!("the file name {e}"))?;
    let p = parse(&read(path)?);
    if p.body.is_empty() {
        return Err("the command has no text".to_owned());
    }
    let description = p.description.unwrap_or_default();
    if !description.is_empty() {
        validate_description(&description)?;
    }
    Ok(CustomCommand { name: name.to_owned(), description, body: p.body, source, path: path.to_owned() })
}

fn load_agent(name: &str, path: &Path, source: SkillSource) -> Result<AgentDefinition, String> {
    validate_name(name).map_err(|e| format!("the file name {e}"))?;
    let p = parse(&read(path)?);
    let description = p
        .description
        .filter(|d| !d.is_empty())
        .ok_or("frontmatter has no `description:`; it tells the model when to use this agent")?;
    validate_description(&description)?;
    if p.body.is_empty() {
        return Err("the agent has no instructions".to_owned());
    }
    Ok(AgentDefinition {
        name: name.to_owned(),
        description,
        tools: p.tools,
        model: p.model,
        instructions: p.body,
        source,
        path: path.to_owned(),
    })
}

/// The system-prompt section listing named subagents, or "".
pub(crate) fn render_agents(agents: &[AgentDefinition]) -> String {
    if agents.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n# Subagents\nThese specialised subagents can be run with the task tool by setting \
         `agent` to the name. Use one when the task matches its description.\n",
    );
    for a in agents {
        out.push_str(&format!("- {}: {}\n", a.name, a.description));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn loads_commands_and_agents_with_overrides_and_problems() {
        let dir = tempfile::tempdir().unwrap();
        let (user, project) = (dir.path().join("u"), dir.path().join("p"));
        write(&user, "commands/review.md", "Review the code. Focus: $ARGUMENTS");
        write(&user, "commands/plain.md", "---\ndescription: Says hi\n---\nSay hi.");
        write(&project, "commands/review.md", "Project review of $ARGUMENTS, twice: $ARGUMENTS");
        write(&project, "commands/Bad Name.md", "x");
        write(&project, "commands/empty.md", "---\ndescription: d\n---\n");
        write(&user, "agents/tester.md", "---\ndescription: Writes tests\ntools: read_file, grep, [write_file]\nmodel: fast-model\n---\nWrite tests only.");
        write(&project, "agents/nodesc.md", "Do things.");
        write(&project, "commands/notes.txt", "ignored: not .md");

        let defs = load_custom(Some(&user), Some(&project));
        let names: Vec<_> = defs.commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["plain", "review"]);
        let review = defs.command("review").unwrap();
        assert_eq!(review.source, SkillSource::Project);
        assert_eq!(review.prompt("  auth.rs "), "Project review of auth.rs, twice: auth.rs");
        assert_eq!(defs.command("plain").unwrap().prompt("now"), "Say hi.\n\nnow");
        assert_eq!(defs.command("plain").unwrap().description, "Says hi");

        let tester = defs.agent("tester").unwrap();
        assert_eq!(tester.tools.as_deref().unwrap(), ["read_file", "grep", "write_file"]);
        assert_eq!((tester.model.as_deref(), tester.instructions.as_str()), (Some("fast-model"), "Write tests only."));
        assert!(defs.agent("nodesc").is_none());
        assert_eq!(defs.problems.len(), 3, "{:?}", defs.problems);
        assert!(render_agents(&defs.agents).contains("- tester: Writes tests"));
    }
}
