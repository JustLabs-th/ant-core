//! The model catalog Codex gets for the company's models. Codex reads each model's abilities (its tools, how it
//! calls them, what it accepts) from a catalog entry. Queen's models are open models behind chat completions, so
//! their entries start from a bundled entry with plain tool calls and leave out what only OpenAI's service offers.
//! Values in, values out.

use serde_json::{Value, json};

/// What ant-queen says about a model alias. `None` means it did not say, so the app's own default applies.
#[derive(Debug, Clone, Default)]
pub struct ModelInfo {
    pub context_window: Option<u64>,
    pub images: Option<bool>,
}

impl ModelInfo {
    /// One entry of queen's `/v1/models`: the alias and what queen says about it.
    pub fn read(model: &Value) -> Option<(String, ModelInfo)> {
        Some((
            model.get("id")?.as_str()?.to_owned(),
            ModelInfo {
                context_window: model.get("context_window").and_then(Value::as_u64),
                images: model.get("images").and_then(Value::as_bool),
            },
        ))
    }
}

/// The catalog entry for each of the person's models, from the bundled Codex catalog `source`.
pub fn queen_catalog(source: &Value, models: &[(String, ModelInfo)]) -> Result<Value, String> {
    let profile = plain_tool_profile(source)?;
    let entries: Vec<Value> = models.iter().map(|(name, info)| entry(profile, name, info)).collect();
    Ok(json!({"models": entries}))
}

/// A bundled entry the model can use as is: `apply_patch` as free text, tools called directly rather than from code
/// the model writes (`tool_mode`), and tools declared in the request rather than in its history (Responses Lite).
fn plain_tool_profile(source: &Value) -> Result<&Value, String> {
    source["models"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| {
            entry["apply_patch_tool_type"] == "freeform"
                && entry["tool_mode"].is_null()
                && entry["use_responses_lite"] != true
        })
        .ok_or_else(|| "The bundled Codex model catalog has no entry with plain tool calls and native patches.".into())
}

fn entry(profile: &Value, name: &str, info: &ModelInfo) -> Value {
    let mut entry = profile.clone();
    let images = info.images != Some(false);
    let overrides = json!({
        "slug": name,
        "display_name": name,
        "description": "A model offered by your company's gateway.",
        "input_modalities": if images { json!(["text", "image"]) } else { json!(["text"]) },
        "supports_image_detail_original": false,
        // The company's connectors bring about a hundred tools. Codex holds them back and offers tool_search, which it
        // runs itself, so the model loads only the tools it looks for. Needs a Queen whose /v1/responses translates it.
        "supports_search_tool": true,
        // Hosted tools and service tiers belong to OpenAI's service; Queen offers neither.
        "experimental_supported_tools": [],
        "service_tiers": [],
        "additional_speed_tiers": [],
        "default_service_tier": null,
        "multi_agent_version": null,
        "upgrade": null,
        "availability_nux": null,
        // Queen streams the model's raw thinking, not summaries, and ignores verbosity.
        "supports_reasoning_summary_parameter": false,
        "support_verbosity": false,
    });
    for (key, value) in overrides.as_object().into_iter().flatten() {
        entry[key] = value.clone();
    }
    if let Some(window) = info.context_window {
        entry["context_window"] = json!(window);
        entry["max_context_window"] = json!(window);
    }
    // Codex's own instructions are written for GPT (about 5k tokens, with a persona that names GPT-5); these keep
    // what an open model needs to work in the project, in about a quarter of that.
    entry["base_instructions"] = json!(INSTRUCTIONS);
    entry["model_messages"]["instructions_template"] = json!(INSTRUCTIONS);
    entry
}

/// Queen's current Responses translator accepts but ignores reasoning.effort.
/// Native model entries can inherit reasoning levels from their bundled template.
/// Expose only real catalog entries and don't advertise an ineffective control.
/// An optional allowlist is used by the desktop, where Queen's aliases can change
/// while the engine still has the catalog it was launched with.
pub fn managed_model_page(mut page: Value, allowed: Option<&[String]>, default: Option<&str>) -> Result<Value, String> {
    let data = page.get_mut("data").and_then(Value::as_array_mut).ok_or("Codex returned an invalid model catalog.")?;
    data.retain_mut(|entry| {
        let Some(alias) = entry["model"].as_str().or_else(|| entry["id"].as_str()).map(str::to_owned) else { return false };
        if allowed.is_some_and(|names| !names.contains(&alias)) || !entry.is_object() { return false; }
        entry["id"] = json!(alias);
        entry["model"] = json!(alias);
        entry["provider"] = json!(crate::provider::PROVIDER);
        entry["supportedReasoningEfforts"] = json!([]);
        if allowed.is_some() {
            entry["isDefault"] = json!(default == Some(alias.as_str()));
        }
        true
    });
    Ok(page)
}

const INSTRUCTIONS: &str = include_str!("codex_instructions.md");

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled() -> Value {
        json!({"models": [
            {"slug": "gpt-6", "apply_patch_tool_type": "freeform", "tool_mode": "code_mode_only", "use_responses_lite": true,
             "multi_agent_version": "v2", "prefer_websockets": true},
            {"slug": "gpt-old", "apply_patch_tool_type": "function", "tool_mode": null},
            {"slug": "gpt-5.5", "apply_patch_tool_type": "freeform", "tool_mode": null, "use_responses_lite": false,
             "prefer_websockets": true, "input_modalities": ["text", "image"], "service_tiers": [{"id": "priority"}],
             "shell_type": "shell_command", "model_messages": {"instructions_template": "You are Codex."},
             "context_window": 272000, "max_context_window": 272000}
        ]})
    }

    #[test]
    fn queen_models_call_tools_directly_with_native_patches() {
        let info = ModelInfo { context_window: Some(100_000), images: Some(false) };
        let catalog = queen_catalog(&bundled(), &[("SRT-Think".into(), info)]).unwrap();
        let entry = &catalog["models"][0];
        assert_eq!(entry["slug"], "SRT-Think");
        assert!(entry["tool_mode"].is_null(), "not code mode: {entry}");
        assert_eq!(entry["use_responses_lite"], false);
        assert_eq!(entry["apply_patch_tool_type"], "freeform");
        assert_eq!(entry["shell_type"], "shell_command");
        let instructions = entry["model_messages"]["instructions_template"].as_str().unwrap();
        assert!(instructions.starts_with("You are Ant") && !instructions.contains("GPT"), "our own instructions: {instructions}");
        assert_eq!(entry["base_instructions"], instructions);
        assert!(instructions.len() < 6000, "short: {} chars", instructions.len());
        assert_eq!(entry["service_tiers"], json!([]));
        assert_eq!(entry["supports_search_tool"], true, "connector tools load through tool search");
        assert!(entry["multi_agent_version"].is_null());
        assert_eq!(entry["input_modalities"], json!(["text"]), "queen says it reads no images");
        assert_eq!((entry["context_window"].as_u64(), entry["max_context_window"].as_u64()), (Some(100_000), Some(100_000)));
    }

    #[test]
    fn a_model_queen_says_nothing_about_keeps_images_and_the_profile_window() {
        let catalog = queen_catalog(&bundled(), &[("m".into(), ModelInfo::default())]).unwrap();
        assert_eq!(catalog["models"][0]["input_modalities"], json!(["text", "image"]));
        assert_eq!(catalog["models"][0]["context_window"], 272000);
    }

    #[test]
    fn managed_catalog_exposes_native_allowed_aliases_without_inherited_effort_controls() {
        let native = json!({"data":[
            {"id":"native-id","model":"allowed","displayName":"Native name","defaultReasoningEffort":"high","supportedReasoningEfforts":[{"reasoningEffort":"high"}]},
            {"id":"revoked","model":"revoked","isDefault":true},
            {"id":"unlisted","model":"unlisted"}
        ],"nextCursor":"page-2"});
        let page = managed_model_page(native.clone(), Some(&["allowed".into()]), Some("allowed")).unwrap();
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        assert_eq!(page["data"][0]["id"], "allowed");
        assert_eq!(page["data"][0]["displayName"], "Native name");
        assert_eq!(page["data"][0]["supportedReasoningEfforts"], json!([]));
        assert_eq!(page["data"][0]["isDefault"], true);
        assert_eq!(page["nextCursor"], "page-2");
        let worker = managed_model_page(native, None, None).unwrap();
        assert_eq!(worker["data"].as_array().unwrap().len(), 3);
        assert_eq!(worker["data"][0]["supportedReasoningEfforts"], json!([]));
        assert!(managed_model_page(json!({}), None, None).is_err());
    }

    #[test]
    fn a_catalog_without_a_plain_tool_entry_is_refused() {
        let only_code_mode = json!({"models": [bundled()["models"][0].clone()]});
        assert!(queen_catalog(&only_code_mode, &[]).is_err());
    }
}
