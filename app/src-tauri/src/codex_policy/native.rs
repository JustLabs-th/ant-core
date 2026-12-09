use serde::Deserialize;
use serde_json::{Value, json};

use super::{CodexPolicy, company_instructions};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePolicy {
    version: u32,
    sandbox: String,
    approvals: String,
    writable_roots: Vec<String>,
    network: Network,
    commands: Commands,
    web_search: String,
    instructions: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Commands {
    enabled: bool,
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    prefix: Vec<String>,
    decision: String,
    justification: Option<String>,
}

impl NativePolicy {
    pub fn decode(value: Value) -> Result<Self, String> {
        let version = value.get("version").and_then(Value::as_u64);
        if version != Some(1) {
            return Err("Queen sent an unsupported Codex policy version. Update Drones or contact your administrator.".into());
        }
        serde_json::from_value(value).map_err(|_| {
            "Queen sent unknown or invalid Codex policy fields. Contact your administrator.".into()
        })
    }

    pub(super) fn compile(&self) -> Result<CodexPolicy, String> {
        if self.version != 1 {
            return Err("Queen sent an unsupported Codex policy version.".into());
        }
        let sandbox = match self.sandbox.as_str() {
            "workspace-write" => "workspace-write",
            "read-only" => "read-only",
            _ => return Err("Queen sent an unsupported Codex sandbox.".into()),
        };
        let approval = match self.approvals.as_str() {
            "never" => "never",
            "on-request" => "on-request",
            "untrusted" => "untrusted",
            _ => return Err("Queen sent an unsupported Codex approval policy.".into()),
        };
        if !matches!(
            self.web_search.as_str(),
            "disabled" | "cached" | "indexed" | "live"
        ) {
            return Err("Queen sent an unsupported Codex web search mode.".into());
        }
        if sandbox == "read-only" && (self.network.enabled || !self.writable_roots.is_empty()) {
            return Err(
                "Queen sent network or writable roots for a read-only Codex policy.".into(),
            );
        }
        let mut rules = String::from("# Managed by Queen.\n");
        for rule in &self.commands.rules {
            if rule.prefix.is_empty()
                || rule.prefix.iter().any(|word| word.trim().is_empty())
                || !matches!(rule.decision.as_str(), "forbidden" | "prompt" | "allow")
            {
                return Err("Queen sent an invalid Codex command rule.".into());
            }
            let prefix = json!(rule.prefix);
            let decision = json!(rule.decision);
            let justification = rule
                .justification
                .as_deref()
                .map(|text| format!(", justification = {}", json!(text)))
                .unwrap_or_default();
            rules.push_str(&format!(
                "prefix_rule(pattern = {prefix}, decision = {decision}{justification})\n"
            ));
        }
        let mut overrides = vec![
            ("sandbox_mode".into(), json!(sandbox)),
            ("approval_policy".into(), json!(approval)),
            ("approvals_reviewer".into(), json!("user")),
            ("windows.sandbox".into(), json!("unelevated")),
            (
                "sandbox_workspace_write.writable_roots".into(),
                json!(self.writable_roots),
            ),
            (
                "sandbox_workspace_write.network_access".into(),
                json!(self.network.enabled),
            ),
            ("web_search".into(), json!(self.web_search)),
            ("features.shell_tool".into(), json!(self.commands.enabled)),
            ("features.unified_exec".into(), json!(self.commands.enabled)),
        ];
        let instructions = self.instructions.trim().to_owned();
        if !instructions.is_empty() {
            overrides.push((
                "developer_instructions".into(),
                json!(company_instructions(&instructions)),
            ));
        }
        Ok(CodexPolicy {
            overrides,
            instructions,
            rules,
            unapplied: vec![],
            sandbox,
            approval,
            native_network: Some(self.network.enabled),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": false, "rules": [
                {"prefix": ["git", "push"], "decision": "forbidden", "justification": "Review first."},
                {"prefix": ["npm", "install"], "decision": "prompt"},
                {"prefix": ["git", "status"], "decision": "allow"}
            ]},
            "web_search": "cached", "instructions": "Use project conventions."
        })
    }

    #[test]
    fn maps_native_values_and_command_decisions() {
        let policy = NativePolicy::decode(sample()).unwrap().compile().unwrap();
        for (key, value) in [
            ("sandbox_mode", json!("workspace-write")),
            ("approval_policy", json!("on-request")),
            ("sandbox_workspace_write.network_access", json!(false)),
            ("features.shell_tool", json!(false)),
            ("features.unified_exec", json!(false)),
            ("web_search", json!("cached")),
        ] {
            assert!(
                policy.overrides.contains(&(key.to_owned(), value)),
                "missing {key}"
            );
        }
        for decision in ["allow", "prompt", "forbidden"] {
            assert!(policy.rules.contains(&format!("decision = {decision:?}")));
        }
        assert!(policy.rules.contains("Review first."));
    }

    #[test]
    fn rejects_future_schema_or_unrecognized_nested_fields() {
        let mut newer = sample();
        newer["version"] = json!(2);
        assert!(NativePolicy::decode(newer).unwrap_err().contains("version"));

        let mut unknown = sample();
        unknown["network"]["allowed_domains"] = json!(["example.org"]);
        assert!(
            NativePolicy::decode(unknown)
                .unwrap_err()
                .contains("fields")
        );
    }

    #[test]
    fn accepts_narrower_sandbox_without_weakening_other_controls() {
        let policy = NativePolicy::decode(sample()).unwrap().compile().unwrap();
        let safe = json!({"sandbox":{"type":"readOnly","networkAccess":false},"approvalPolicy":"on-request"});
        assert!(
            policy
                .verify_thread("thread/start", &safe)
                .unwrap()
                .is_some()
        );
        let mut unsafe_network = safe.clone();
        unsafe_network["sandbox"]["networkAccess"] = json!(true);
        assert!(
            policy
                .verify_thread("thread/start", &unsafe_network)
                .is_err()
        );
        let mut other_approvals = safe;
        other_approvals["approvalPolicy"] = json!("untrusted");
        assert!(
            policy
                .verify_thread("thread/resume", &other_approvals)
                .is_err()
        );
    }
}
