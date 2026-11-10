use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;
use crate::skills::{MAX_BODY_CHARS, SkillSet};
use crate::workspace::display_path;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Name of the skill, exactly as listed under "Skills" in the system prompt.
    name: String,
}

/// Loads a skill's full instructions into the conversation.
#[derive(Debug, Clone)]
pub struct LoadSkill {
    skills: Arc<SkillSet>,
}

impl LoadSkill {
    pub fn new(skills: Arc<SkillSet>) -> Self {
        Self { skills }
    }
}

#[async_trait]
impl Tool for LoadSkill {
    fn name(&self) -> &'static str {
        "skill"
    }

    fn description(&self) -> &'static str {
        "Load the full instructions of a skill listed under \"Skills\" in the system prompt. \
         Call it when a task matches a skill's description, then follow the instructions. \
         Files the instructions mention are relative to the skill's folder, which the result names."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // Reads only SKILL.md files the user installed; nothing else.
        Vec::new()
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        str_field(input, "name").to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let Some(skill) = self.skills.get(input.name.trim()) else {
            let known: Vec<_> = self.skills.skills.iter().map(|s| s.name.as_str()).collect();
            return Err(ToolError::InvalidInput {
                tool: "skill",
                message: if known.is_empty() {
                    format!("no skill named `{}`; no skills are installed", input.name)
                } else {
                    format!("no skill named `{}`; available: {}", input.name, known.join(", "))
                },
            });
        };
        let body = skill
            .read_body()
            .map_err(|source| ToolError::io("read", &skill.file(), source))?;
        Ok(format!(
            "Skill `{}` (folder: {})\n\n{}",
            skill.name,
            display_path(&skill.dir),
            truncate_chars(&body, MAX_BODY_CHARS)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::load_skills;

    #[tokio::test]
    async fn loads_body_and_explains_unknown_names() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("hello");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("SKILL.md"), "---\nname: hello\ndescription: greets\n---\nSay hello.\n").unwrap();
        let tool = LoadSkill::new(Arc::new(load_skills(Some(dir.path()), None)));
        let ctx = ToolContext::new(dir.path());

        let out = tool.call(serde_json::json!({"name": "hello"}), &ctx).await.unwrap();
        assert!(out.starts_with("Skill `hello`") && out.ends_with("Say hello."), "{out}");

        let err = tool.call(serde_json::json!({"name": "nope"}), &ctx).await.unwrap_err();
        assert!(err.to_string().contains("available: hello") || format!("{err:?}").contains("available: hello"));
    }
}
