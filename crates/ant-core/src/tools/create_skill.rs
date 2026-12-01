use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;

use super::{Tool, ToolContext, parse_input, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;
use crate::skills::{SKILL_FILE, SkillLibrary, SkillSource, validate_description, validate_name};
use crate::workspace::display_path;

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    /// This repository's `.ant/skills/` (can be committed and shared).
    #[default]
    Project,
    /// The user's `~/.ant/skills/` (available in every project).
    User,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Lowercase letters, digits and `-`, e.g. `release-notes`.
    name: String,
    /// One line: what the skill does and when to use it.
    description: String,
    /// The skill's instructions in Markdown, written for the model that will follow them.
    instructions: String,
    /// Where to save it. Defaults to `project`.
    #[serde(default)]
    scope: Scope,
    /// Replace an existing skill with this name in the same scope.
    #[serde(default)]
    overwrite: bool,
}

/// Saves a skill as `<scope dir>/<name>/SKILL.md` and reloads the library.
#[derive(Debug, Clone)]
pub struct CreateSkill {
    library: Arc<SkillLibrary>,
}

impl CreateSkill {
    pub fn new(library: Arc<SkillLibrary>) -> Self {
        Self { library }
    }

    fn target(&self, name: &str, scope: Scope) -> Option<PathBuf> {
        let source = match scope {
            Scope::Project => SkillSource::Project,
            Scope::User => SkillSource::User,
        };
        Some(self.library.dir_for(source)?.join(name).join(SKILL_FILE))
    }

    fn scope_of(input: &Value) -> Scope {
        match input.get("scope").and_then(Value::as_str) {
            Some("user") => Scope::User,
            _ => Scope::Project,
        }
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidInput { tool: "create_skill", message: message.into() }
}

#[async_trait]
impl Tool for CreateSkill {
    fn name(&self) -> &'static str {
        "create_skill"
    }

    fn description(&self) -> &'static str {
        "Save a skill: reusable instructions the model loads when a task matches its description. \
         Load the `create-skill` skill first for how to write a good one. Fails if the skill \
         exists unless overwrite is true. The new skill is available immediately."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // The policy asks before writing: skills become instructions later.
        let name = str_field(input, "name").trim();
        match self.target(name, Self::scope_of(input)) {
            Some(path) if validate_name(name).is_ok() => vec![Operation::Write(path)],
            _ => Vec::new(), // call() rejects it with a clear message
        }
    }

    fn summarize(&self, input: &Value) -> String {
        let scope = match Self::scope_of(input) {
            Scope::User => "user",
            Scope::Project => "project",
        };
        format!("{} ({scope})", str_field(input, "name"))
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let name = input.name.trim();
        validate_name(name).map_err(invalid)?;
        let description = input.description.trim();
        validate_description(description).map_err(invalid)?;
        let instructions = input.instructions.trim();
        if instructions.is_empty() {
            return Err(invalid("instructions are empty"));
        }
        let path = self.target(name, input.scope).ok_or_else(|| {
            invalid("that scope has no skills folder here; try the other scope")
        })?;
        let text = format!("---\nname: {name}\ndescription: {description}\n---\n\n{instructions}\n");
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|source| ToolError::io("create", dir, source))?;
        }
        if input.overwrite {
            tokio::fs::write(&path, text)
                .await
                .map_err(|source| ToolError::io("write", &path, source))?;
        } else {
            let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path)
                .await
                .map_err(|source| {
                    if source.kind() == std::io::ErrorKind::AlreadyExists {
                        invalid(format!(
                            "skill `{name}` already exists at {}; load it with the `skill` tool and pass overwrite: true to replace it",
                            display_path(&path)
                        ))
                    } else {
                        ToolError::io("create", &path, source)
                    }
                })?;
            file.write_all(text.as_bytes()).await.map_err(|source| ToolError::io("write", &path, source))?;
            file.flush().await.map_err(|source| ToolError::io("write", &path, source))?;
        }

        // Reload so the saved skill is available by name without restarting.
        let set = self.library.reload();
        if let Some(problem) = set.problems.iter().find(|p| p.path == path) {
            return Err(ToolError::Failed(format!(
                "saved {}, but it does not load: {}",
                display_path(&path),
                problem.reason
            )));
        }
        if let Some(active) = set.get(name)
            && active.file() != path
        {
            return Ok(format!(
                "Saved skill `{name}` to {}. In this project, /{name} still uses the skill at {}.",
                display_path(&path),
                display_path(&active.file())
            ));
        }
        Ok(format!(
            "Saved skill `{name}` to {}. It is available now; the user can run it with /{name}.",
            display_path(&path)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setup() -> (tempfile::TempDir, Arc<SkillLibrary>, CreateSkill) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(SkillLibrary::load(
            Some(dir.path().join("user")),
            Some(dir.path().join("proj")),
        ));
        let tool = CreateSkill::new(lib.clone());
        (dir, lib, tool)
    }

    #[tokio::test]
    async fn creates_reloads_and_refuses_to_clobber() {
        let (dir, lib, tool) = setup();
        let ctx = ToolContext::new(dir.path());
        let input = json!({"name": "deploy", "description": "Deploy the app. Use when asked to ship.",
                           "instructions": "Run `make deploy`."});
        let ops = tool.operations(&input, &ctx);
        assert_eq!(ops, vec![Operation::Write(dir.path().join("proj/deploy/SKILL.md"))]);

        let out = tool.call(input.clone(), &ctx).await.unwrap();
        assert!(out.contains("/deploy"), "{out}");
        let skill = lib.snapshot().get("deploy").cloned().unwrap();
        assert_eq!(skill.source, SkillSource::Project);
        assert_eq!(skill.read_body().unwrap(), "Run `make deploy`.");

        let err = tool.call(input.clone(), &ctx).await.unwrap_err();
        assert!(format!("{err:?}").contains("overwrite"), "{err:?}");

        let mut again = input;
        again["overwrite"] = json!(true);
        again["instructions"] = json!("New steps.");
        tool.call(again, &ctx).await.unwrap();
        assert_eq!(lib.snapshot().get("deploy").unwrap().read_body().unwrap(), "New steps.");
    }

    #[tokio::test]
    async fn concurrent_creates_without_overwrite_have_one_winner() {
        let (dir, _, tool) = setup();
        let ctx = ToolContext::new(dir.path());
        let input = |instructions: &str| json!({"name":"same","description":"d","instructions":instructions});
        let (first, second) = tokio::join!(
            tool.call(input("first"), &ctx),
            tool.call(input("second"), &ctx)
        );
        let (err, saved) = match (first, second) {
            (Ok(_), Err(err)) => (err, "first"),
            (Err(err), Ok(_)) => (err, "second"),
            results => panic!("expected exactly one successful create: {results:?}"),
        };
        assert!(err.to_string().contains("already exists"));
        let text = std::fs::read_to_string(dir.path().join("proj/same/SKILL.md")).unwrap();
        assert_eq!(text.lines().last(), Some(saved));
    }

    #[tokio::test]
    async fn reports_when_the_project_skill_shadows_the_new_user_skill() {
        let (dir, lib, tool) = setup();
        let ctx = ToolContext::new(dir.path());
        let mut input = json!({"name":"same","description":"d","instructions":"project"});
        tool.call(input.clone(), &ctx).await.unwrap();
        input["scope"] = json!("user");
        input["instructions"] = json!("user");
        let out = tool.call(input, &ctx).await.unwrap();
        assert!(out.contains("/same still uses the skill at"), "{out}");
        assert!(dir.path().join("user/same/SKILL.md").is_file());
        assert_eq!(lib.snapshot().get("same").unwrap().source, SkillSource::Project);
    }

    #[tokio::test]
    async fn user_scope_and_bad_input() {
        let (dir, lib, tool) = setup();
        let ctx = ToolContext::new(dir.path());
        let ok = json!({"name": "mine", "description": "d", "instructions": "x", "scope": "user"});
        tool.call(ok, &ctx).await.unwrap();
        assert_eq!(lib.snapshot().get("mine").unwrap().source, SkillSource::User);

        for bad in [
            json!({"name": "Bad Name", "description": "d", "instructions": "x"}),
            json!({"name": "ok", "description": "two\nlines", "instructions": "x"}),
            json!({"name": "ok", "description": "d", "instructions": "  "}),
        ] {
            assert!(tool.operations(&bad, &ctx).len() <= 1);
            assert!(tool.call(bad, &ctx).await.is_err());
        }
        assert!(!dir.path().join("proj/ok").exists());
    }
}
