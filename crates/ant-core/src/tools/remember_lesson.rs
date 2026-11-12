use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, parse_input, schema_for, str_field};
use crate::error::ToolError;
use crate::lessons::{self, Added, LessonScope, Lessons};
use crate::policy::Operation;

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    /// This project's `.ant/lessons.md`.
    #[default]
    Project,
    /// `~/.ant/lessons.md`: about this machine, its shell, OS and tools.
    Machine,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// One short line saying what to do, e.g. "Paths with [ ] need -LiteralPath in PowerShell".
    lesson: String,
    /// `project` (default) or `machine`.
    #[serde(default)]
    scope: Scope,
}

/// Saves a lesson for later sessions. The user is always asked first.
#[derive(Debug, Clone)]
pub struct RememberLesson {
    lessons: Lessons,
}

impl RememberLesson {
    pub fn new(lessons: Lessons) -> Self {
        Self { lessons }
    }

    fn scope_of(input: &Value) -> LessonScope {
        match input.get("scope").and_then(Value::as_str) {
            Some("machine") => LessonScope::Machine,
            _ => LessonScope::Project,
        }
    }
}

#[async_trait]
impl Tool for RememberLesson {
    fn name(&self) -> &'static str {
        "remember_lesson"
    }

    fn description(&self) -> &'static str {
        "Save a lesson for later sessions: one short line about what to do, learned from a problem \
         you just fixed (a quirk of this machine, shell, tool or project). It is added to the \
         'Lessons learned' list every session sees. The user is asked before it is saved."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // A lessons file is always confirmed (see the policy), whatever the mode.
        self.lessons.path(Self::scope_of(input)).map(|p| vec![Operation::Write(p.to_path_buf())]).unwrap_or_default()
    }

    fn summarize(&self, input: &Value) -> String {
        crate::tools::truncate_chars(str_field(input, "lesson"), 120).to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let scope = match input.scope {
            Scope::Project => LessonScope::Project,
            Scope::Machine => LessonScope::Machine,
        };
        let path = self
            .lessons
            .path(scope)
            .ok_or_else(|| ToolError::Failed("there is no lessons file for that scope here".into()))?;
        match lessons::add(path, &input.lesson).map_err(ToolError::Failed)? {
            Added::Added => Ok(format!("Saved. Later sessions will see it under 'Lessons learned' ({}).", path.display())),
            Added::AlreadyKnown => Ok("That lesson is already saved; nothing changed.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn saves_to_the_chosen_file() {
        let dir = tempfile::tempdir().unwrap();
        let lessons = Lessons::new(Some(&dir.path().join("home")), Some(&dir.path().join("proj")));
        let tool = RememberLesson::new(lessons.clone());
        let ctx = ToolContext::new(dir.path());
        let input = json!({"lesson": "Use -LiteralPath for [ip] folders", "scope": "machine"});
        assert_eq!(tool.operations(&input, &ctx), vec![Operation::Write(dir.path().join("home").join("lessons.md"))]);
        tool.call(input.clone(), &ctx).await.unwrap();
        assert!(tool.call(input, &ctx).await.unwrap().contains("already"));
        tool.call(json!({"lesson": "Seed with --reset"}), &ctx).await.unwrap();
        assert_eq!(lessons::read(lessons.path(LessonScope::Project).unwrap()), ["Seed with --reset"]);
        assert!(tool.call(json!({"lesson": "a\nb"}), &ctx).await.is_err());
    }
}
