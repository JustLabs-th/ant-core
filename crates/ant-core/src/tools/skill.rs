use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{MAX_TOOL_OUTPUT_CHARS, Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;
use crate::skills::SkillLibrary;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Name of the skill, exactly as listed under "Skills" in the system prompt.
    name: String,
    /// Zero-based character offset into the skill body. Defaults to 0.
    #[serde(default)]
    start_char: usize,
}

/// Loads a skill's full instructions into the conversation.
#[derive(Debug, Clone)]
pub struct LoadSkill {
    library: Arc<SkillLibrary>,
}

impl LoadSkill {
    pub fn new(library: Arc<SkillLibrary>) -> Self {
        Self { library }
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
         Read each page before following the instructions. Files the instructions mention are relative \
         to the skill's folder, which the result names."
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
        let skills = self.library.snapshot();
        let Some(skill) = skills.get(input.name.trim()) else {
            let known: Vec<_> = skills.skills.iter().map(|s| s.name.as_str()).collect();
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
        let mut out = format!("Skill `{}` (folder: {})\n\n", skill.name, skill.location());
        let total = body.chars().count();
        if input.start_char > total {
            return Err(ToolError::InvalidInput {
                tool: "skill",
                message: format!("start_char {} is past the end of the skill ({total} characters)", input.start_char),
            });
        }
        // Keep each page and its continuation marker within the agent's output budget.
        let budget = (MAX_TOOL_OUTPUT_CHARS - 128).saturating_sub(out.chars().count());
        let start = body.char_indices().nth(input.start_char).map_or(body.len(), |(index, _)| index);
        let page = truncate_chars(&body[start..], budget);
        out.push_str(page);
        let next = input.start_char + page.chars().count();
        if next < total {
            out.push_str(&format!("\n\n[More instructions remain. Call skill again with start_char: {next}.]"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::SkillLibrary;

    #[tokio::test]
    async fn pages_long_instructions_without_losing_the_middle() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("long");
        std::fs::create_dir(&folder).unwrap();
        let body = "ก".repeat(MAX_TOOL_OUTPUT_CHARS + 50) + "end";
        std::fs::write(folder.join("SKILL.md"), format!("---\nname: long\ndescription: d\n---\n{body}")).unwrap();
        let tool = LoadSkill::new(Arc::new(SkillLibrary::load(Some(dir.path().to_owned()), None)));
        let ctx = ToolContext::new(dir.path());
        let first = tool.call(serde_json::json!({"name":"long"}), &ctx).await.unwrap();
        assert!(first.chars().count() <= MAX_TOOL_OUTPUT_CHARS);
        let (page, footer) = first.split_once("\n\n[More").unwrap();
        let next: usize = footer.split_once("start_char: ").unwrap().1.trim_end_matches(".]").parse().unwrap();
        let second = tool.call(serde_json::json!({"name":"long","start_char":next}), &ctx).await.unwrap();
        assert_eq!(page.split_once("\n\n").unwrap().1.to_owned() + second.split_once("\n\n").unwrap().1, body);
    }

    #[tokio::test]
    async fn loads_body_and_explains_unknown_names() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("hello");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("SKILL.md"), "---\nname: hello\ndescription: greets\n---\nSay hello.\n").unwrap();
        let tool = LoadSkill::new(Arc::new(SkillLibrary::load(Some(dir.path().to_owned()), None)));
        let ctx = ToolContext::new(dir.path());

        let out = tool.call(serde_json::json!({"name": "hello"}), &ctx).await.unwrap();
        assert!(out.starts_with("Skill `hello`") && out.ends_with("Say hello."), "{out}");

        let err = tool.call(serde_json::json!({"name": "nope"}), &ctx).await.unwrap_err();
        assert!(format!("{err:?}").contains("available: create-skill, hello"), "{err:?}");
    }
}
