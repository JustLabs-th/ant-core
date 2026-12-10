//! What the company's settings (`/v1/client-config`) mean for a Codex session. Codex enforces its own sandbox and
//! approvals, so the settings it can express become config overrides given at launch: the sandbox, whether a
//! command may ask to leave it, the extra folders, no network for commands, the company's instructions, and the tool
//! set as far as Codex can hold it (`codex_rules`: no commands, or commands refused by their first words). What Codex
//! has no policy for is listed in [`CodexPolicy::unapplied`]. This reads values only: no process, no window.

mod native;
pub use native::NativePolicy;

use crate::codex_rules::{company_tools, rules_file};
use crate::company::ClientConfig;
use serde_json::{Value, json};

/// The company's settings as Codex sees them.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexPolicy {
    /// Config overrides for Codex's launch (`ant_codex::Launch::config`).
    pub overrides: Vec<(String, Value)>,
    /// The company's instructions to the model, placed before a project's own.
    pub instructions: String,
    /// Codex's rules file for the commands the company forbids (`rules/ant-company.rules` in Codex's home).
    pub rules: String,
    /// The company's settings Codex cannot apply, to report.
    pub unapplied: Vec<String>,
    /// Codex's sandbox mode and approval policy, given to each thread as well as at launch (see [`Self::apply`]).
    sandbox: &'static str,
    approval: &'static str,
    /// Whether commands get the network, checked on each thread like the sandbox and approvals.
    network: bool,
}

impl CodexPolicy {
    pub fn checked(company: &ClientConfig) -> Result<Self, String> {
        if let Some(policy) = &company.codex {
            return policy.compile();
        }
        let policy = Self::from_company(company);
        let mut unsupported: Vec<&str> = policy.unapplied.iter().map(String::as_str).collect();
        if !company.network_hosts.is_empty() && policy.approval == "on-request" {
            unsupported.push("network host restrictions outside the sandbox");
        }
        if company.max_steps > 0 {
            unsupported.push("maximum step count");
        }
        if !matches!(company.sandbox.as_str(), "" | "off") || !company.sandbox_readable.is_empty() {
            unsupported.push("custom sandbox profile");
        }
        if !matches!(company.max_mode.as_str(), "" | "auto" | "default" | "plan") {
            unsupported.push("maximum permission mode");
        }
        if !matches!(company.sandbox_outside.as_str(), "" | "never" | "ask") {
            unsupported.push("outside-sandbox policy");
        }
        if !unsupported.is_empty() {
            return Err(format!(
                "Codex cannot enforce your company's policy: {}. Ask your Queen administrator to review these settings.",
                unsupported.join("; ")
            ));
        }
        Ok(policy)
    }

    pub fn from_company(company: &ClientConfig) -> Self {
        let tools = company_tools(&company.tools, &company.deny_rules);
        // Without a tool set the agent may read and talk, nothing more.
        let (sandbox, approval) = if tools.any { sandbox_and_approval(company) } else { ("read-only", "never") };
        let mut overrides = vec![
            ("sandbox_mode".to_owned(), json!(sandbox)),
            ("approval_policy".to_owned(), json!(approval)),
            ("approvals_reviewer".to_owned(), json!("user")),
            ("windows.sandbox".to_owned(), json!("unelevated")),
            // The tool set's folders besides the project.
            ("sandbox_workspace_write.writable_roots".to_owned(), json!(company.paths)),
            // Codex cannot limit commands to the tool set's hosts, so commands get no network and the hosted web
            // search is off.
            ("sandbox_workspace_write.network_access".to_owned(), json!(false)),
            ("web_search".to_owned(), json!("disabled")),
        ];
        if !tools.any || !tools.shell {
            // Both of Codex's ways to run a command.
            overrides.push(("features.shell_tool".to_owned(), json!(false)));
            overrides.push(("features.unified_exec".to_owned(), json!(false)));
        }
        let instructions = company.instructions.trim().to_owned();
        if !instructions.is_empty() {
            overrides.push(("developer_instructions".to_owned(), json!(company_instructions(&instructions))));
        }
        Self { overrides, instructions, rules: rules_file(&tools.forbidden), unapplied: tools.unapplied, sandbox, approval, network: false }
    }

    /// Refuses before any thread when the machine's Codex requirements (`configRequirements/read`, from a managed
    /// `requirements.toml` or device management) do not allow the approval policy Queen asks for. Codex would replace
    /// it, and [`Self::verify_thread`] would then stop every thread with a less specific message.
    pub fn check_requirements(&self, response: &Value) -> Result<(), String> {
        let Some(allowed) = response.pointer("/requirements/allowedApprovalPolicies").and_then(Value::as_array) else {
            return Ok(());
        };
        let names: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
        if names.contains(&self.approval) {
            return Ok(());
        }
        let allowed = if names.is_empty() { "only granular approval policies".to_owned() } else { names.join(", ") };
        Err(format!(
            "This computer's Codex requirements allow the approval policies {allowed}, but your company's Drones policy asks for {}. Ask your Queen administrator to choose an approval policy this computer allows.",
            self.approval
        ))
    }

    /// Codex can normalize requested settings because of its own requirements.
    pub fn verify_thread(&self, method: &str, response: &Value) -> Result<Option<&'static str>, String> {
        if !matches!(method, "thread/start" | "thread/resume" | "thread/fork") {
            return Ok(None);
        }
        let sandbox = if self.sandbox == "read-only" { "readOnly" } else { "workspaceWrite" };
        let actual_sandbox = response.pointer("/sandbox/type").and_then(Value::as_str);
        let actual_approval = response["approvalPolicy"].as_str();
        let stricter_sandbox = sandbox == "workspaceWrite" && actual_sandbox == Some("readOnly");
        let network = response.pointer("/sandbox/networkAccess").and_then(Value::as_bool);
        let network_is_safe = if self.network { network.is_some() } else { network == Some(false) };
        if (actual_sandbox != Some(sandbox) && !stricter_sandbox)
            || actual_approval != Some(self.approval)
            || !network_is_safe
        {
            return Err(format!(
                "Codex did not apply your company's thread policy (expected {sandbox} and {}, received {} and {}, network access {}). Contact your administrator.",
                self.approval,
                actual_sandbox.unwrap_or("unknown sandbox"),
                actual_approval.unwrap_or("unknown approval policy"),
                network.map_or("unknown", |enabled| if enabled { "enabled" } else { "disabled" })
            ));
        }
        let narrower_network = self.network && network == Some(false);
        Ok((stricter_sandbox || narrower_network).then_some(
            "This Codex session uses a stricter sandbox or network policy than Queen requested.",
        ))
    }

    /// Puts the company's settings on a request that opens a thread. Codex does not take the launch-time approval
    /// policy for every thread (a resumed one keeps the policy it was made with), so each thread is told it.
    /// A new chat that brings the project's instructions keeps the company's before them: the thread's
    /// `developerInstructions` would otherwise replace the launch-time ones.
    pub fn apply(&self, method: &str, params: &mut Value) -> Result<(), String> {
        if matches!(method, "config/value/write" | "config/batchWrite" | "experimentalFeature/enablement/set") {
            return Err("Codex settings are managed by Queen. Change them in the company configuration.".into());
        }
        if !matches!(method, "thread/start" | "thread/resume" | "thread/fork") {
            return Ok(());
        }
        let params = params.as_object_mut().ok_or("A managed thread requires an object with thread parameters.")?;
        params.insert("sandbox".to_owned(), json!(self.sandbox));
        params.insert("approvalPolicy".to_owned(), json!(self.approval));
        params.insert("approvalsReviewer".to_owned(), json!("user"));
        if self.instructions.is_empty() || method == "thread/resume" {
            return Ok(());
        }
        let company = company_instructions(&self.instructions);
        let combined = match params.get("developerInstructions").and_then(Value::as_str).map(str::trim) {
            Some(project) if !project.is_empty() => format!("{company}\n\n{project}"),
            _ => company,
        };
        params.insert("developerInstructions".to_owned(), json!(combined));
        Ok(())
    }
}

fn company_instructions(text: &str) -> String {
    format!("# Company instructions\n{text}")
}

/// Codex's sandbox and approval policy. A company that caps people at plan mode gets a read-only sandbox; any other
/// gets the workspace. A command leaves Codex's sandbox only through an approval: `on-request` lets the model ask
/// for it, when the company allows leaving the sandbox; `never` keeps every command inside and asks nobody.
fn sandbox_and_approval(company: &ClientConfig) -> (&'static str, &'static str) {
    if company.max_mode.trim().eq_ignore_ascii_case("plan") {
        return ("read-only", "never");
    }
    let approval = if company.may_run_outside_sandbox() { "on-request" } else { "never" };
    ("workspace-write", approval)
}

/// Removes what a request from the window could use to change the session's sandbox, approvals or provider: those
/// are set once, at launch.
pub fn without_overrides(method: &str, params: &mut Value) {
    let keys: &[&str] = match method {
        "thread/start" | "thread/resume" | "thread/fork" => {
            &["sandbox", "approvalPolicy", "approvalsReviewer", "permissions", "config", "modelProvider"]
        }
        "turn/start" => &["mode", "sandboxPolicy", "approvalPolicy", "approvalsReviewer", "permissions"],
        _ => return,
    };
    if let Some(params) = params.as_object_mut() {
        for key in keys {
            params.remove(*key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn company(max_mode: &str, outside: &str) -> ClientConfig {
        ClientConfig { max_mode: max_mode.into(), sandbox_outside: outside.into(), ..ClientConfig::default() }
    }

    fn setting<'a>(policy: &'a CodexPolicy, key: &str) -> &'a Value {
        &policy.overrides.iter().find(|(k, _)| k == key).unwrap_or_else(|| panic!("no {key}")).1
    }

    fn mode_of(c: &ClientConfig) -> (String, String) {
        let p = CodexPolicy::from_company(c);
        (setting(&p, "sandbox_mode").as_str().unwrap().into(), setting(&p, "approval_policy").as_str().unwrap().into())
    }

    #[test]
    fn commands_leave_the_sandbox_only_when_the_company_says_ask() {
        assert_eq!(mode_of(&company("", "")), ("workspace-write".into(), "never".into()), "nothing said keeps commands inside");
        assert_eq!(mode_of(&company("auto", "never")), ("workspace-write".into(), "never".into()));
        assert_eq!(mode_of(&company("auto", "ask")), ("workspace-write".into(), "on-request".into()));
    }

    #[test]
    fn plan_mode_is_read_only_and_other_modes_get_the_workspace() {
        assert_eq!(mode_of(&company("plan", "ask")), ("read-only".into(), "never".into()));
        // Codex cannot ask before every edit or command; those modes get what Codex has.
        assert_eq!(mode_of(&company("default", "never")), ("workspace-write".into(), "never".into()));
        assert_eq!(mode_of(&company("accept-edits", "ask")), ("workspace-write".into(), "on-request".into()));
    }

    #[test]
    fn unsupported_tool_and_sandbox_restrictions_refuse_startup() {
        let c: ClientConfig = serde_json::from_value(json!({
            "deny_rules": ["shell(git push:*)"], "sandbox": "appcontainer", "tools": {"deny": ["fetch"]}
        }))
        .unwrap();
        let p = CodexPolicy::from_company(&c);
        assert_eq!(mode_of(&c), ("workspace-write".into(), "never".into()));
        assert!(p.rules.contains(r#"pattern = ["git","push"], decision = "forbidden""#), "{}", p.rules);
        assert_eq!(p.unapplied, ["deny fetch"]);
        let error = CodexPolicy::checked(&c).unwrap_err();
        assert!(error.contains("deny fetch") && error.contains("custom sandbox profile"));
    }

    #[test]
    fn a_tool_set_without_commands_takes_both_command_tools_away() {
        let c: ClientConfig = serde_json::from_value(json!({"tools": {"deny": ["shell"]}})).unwrap();
        let p = CodexPolicy::from_company(&c);
        assert_eq!((setting(&p, "features.shell_tool"), setting(&p, "features.unified_exec")), (&json!(false), &json!(false)));
        assert_eq!(mode_of(&c), ("workspace-write".into(), "never".into()), "edits still allowed");
        let open = CodexPolicy::from_company(&ClientConfig::default());
        assert!(open.overrides.iter().all(|(k, _)| !k.starts_with("features.")), "commands stay when nothing denies them");
    }

    #[test]
    fn no_tool_set_refuses_startup_even_if_shell_is_disabled() {
        let c: ClientConfig = serde_json::from_value(json!({"tools": {"deny": ["*"]}, "sandbox_outside": "ask"})).unwrap();
        let p = CodexPolicy::from_company(&c);
        assert_eq!(mode_of(&c), ("read-only".into(), "never".into()));
        assert_eq!(setting(&p, "features.shell_tool"), &json!(false));
        assert!(CodexPolicy::checked(&c).unwrap_err().contains("deny all tools"));
    }

    #[test]
    fn checked_policy_accepts_supported_tool_rules() {
        let c: ClientConfig = serde_json::from_value(json!({
            "max_mode": "plan",
            "tools": {"deny": ["shell(git push:*)"]}
        })).unwrap();
        let policy = CodexPolicy::checked(&c).unwrap();
        assert_eq!(policy.sandbox, "read-only");
        assert!(policy.rules.contains("forbidden"));
    }

    #[test]
    fn rejects_effective_thread_policy_mismatch() {
        let policy = CodexPolicy::checked(&company("plan", "never")).unwrap();
        let correct = json!({"sandbox": {"type": "readOnly", "networkAccess": false}, "approvalPolicy": "never"});
        let relaxed = json!({"sandbox": {"type": "readOnly", "networkAccess": false}, "approvalPolicy": "on-request"});
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            assert!(policy.verify_thread(method, &correct).is_ok());
            assert!(policy.verify_thread(method, &relaxed).is_err());
            assert!(policy.verify_thread(method, &json!({})).is_err());
        }
    }

    #[test]
    fn the_legacy_path_checks_network_and_accepts_a_stricter_sandbox_like_the_native_one() {
        let policy = CodexPolicy::checked(&ClientConfig::default()).unwrap();
        let asked = json!({"sandbox": {"type": "workspaceWrite", "networkAccess": false}, "approvalPolicy": "never"});
        assert_eq!(policy.verify_thread("thread/start", &asked), Ok(None));
        let mut with_network = asked.clone();
        with_network["sandbox"]["networkAccess"] = json!(true);
        assert!(policy.verify_thread("thread/start", &with_network).is_err(), "legacy commands never get the network");
        let mut read_only = asked;
        read_only["sandbox"]["type"] = json!("readOnly");
        assert!(policy.verify_thread("thread/resume", &read_only).unwrap().is_some(), "stricter proceeds with a notice");
    }

    #[test]
    fn refuses_an_approval_policy_the_machine_does_not_allow() {
        let policy = CodexPolicy::checked(&company("plan", "never")).unwrap();
        let managed = json!({"requirements": {"allowedApprovalPolicies": ["on-request", "untrusted"]}});
        let error = policy.check_requirements(&managed).unwrap_err();
        assert!(error.contains("on-request, untrusted") && error.contains("never"), "{error}");
        let allows = json!({"requirements": {"allowedApprovalPolicies": ["never", "on-request"]}});
        assert!(policy.check_requirements(&allows).is_ok());
        for unmanaged in [json!({"requirements": null}), json!({"requirements": {"allowedApprovalPolicies": null}})] {
            assert!(policy.check_requirements(&unmanaged).is_ok());
        }
    }

    /// Starts the real Codex with the policy, opens a thread, and checks it the way `codex.rs` does.
    async fn open_a_real_codex_thread(policy: CodexPolicy) {
        use ant_codex::{AppServer, Launch};

        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut config = policy.overrides.clone();
        config.push(("features.daemon_auto_start".into(), json!(false)));
        let (server, _events, init) = AppServer::start(Launch {
            binary: "codex".into(),
            home: home.path().to_owned(),
            config,
            env: vec![],
            client: "ant-drones-policy-test",
            version: env!("CARGO_PKG_VERSION"),
        })
        .await
        .unwrap();
        let mut params = json!({"cwd": workspace.path()});
        policy.apply("thread/start", &mut params).unwrap();
        let requirements = server.request("configRequirements/read", Value::Null).await;
        let result = server.request("thread/start", params).await;
        server.stop().await;
        policy.check_requirements(&requirements.unwrap()).unwrap();
        let result = result.unwrap();
        assert!(init["userAgent"].as_str().unwrap().contains("ant-drones-policy-test"));
        assert!(result["thread"]["id"].as_str().is_some());
        policy.verify_thread("thread/start", &result).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires the Codex CLI on PATH"]
    async fn supported_company_policy_opens_a_real_codex_thread() {
        open_a_real_codex_thread(NativePolicy::decode(json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": []},
            "web_search": "disabled", "instructions": ""
        })).unwrap().compile().unwrap())
        .await;
    }

    /// The legacy fields stay the fallback until Step 6 of Queen's `docs/codex-policy.md`, so they keep a real test.
    /// `sandbox_outside: ask` gives `on-request`, which the managed review machine allows.
    #[tokio::test]
    #[ignore = "requires the Codex CLI on PATH"]
    async fn legacy_company_policy_opens_a_real_codex_thread() {
        open_a_real_codex_thread(CodexPolicy::checked(&company("auto", "ask")).unwrap()).await;
    }

    #[test]
    fn managed_sessions_refuse_local_config_writes() {
        let policy = CodexPolicy::checked(&ClientConfig::default()).unwrap();
        for method in ["config/value/write", "config/batchWrite", "experimentalFeature/enablement/set"] {
            assert!(policy.apply(method, &mut json!({})).is_err());
        }
        assert!(policy.apply("config/mcpServer/reload", &mut json!({})).is_ok());
    }

    #[test]
    fn checked_policy_refuses_rules_without_an_enforcement_point() {
        for config in [
            json!({"tools": {"deny": ["mcp(example)"]}}),
            json!({"tools": {"allow": ["read_file"]}}),
            json!({"max_steps": 7}),
            json!({"network_hosts": ["example.org"], "sandbox_outside": "ask"}),
        ] {
            let c: ClientConfig = serde_json::from_value(config).unwrap();
            assert!(CodexPolicy::checked(&c).is_err(), "{c:?}");
        }
    }

    #[test]
    fn the_tool_sets_folders_are_writable_and_commands_get_no_network() {
        let c = ClientConfig { paths: vec![r"D:\shared\libs".into()], ..ClientConfig::default() };
        let p = CodexPolicy::from_company(&c);
        assert_eq!(setting(&p, "sandbox_workspace_write.writable_roots"), &json!([r"D:\shared\libs"]));
        assert_eq!(setting(&p, "sandbox_workspace_write.network_access"), &json!(false));
        assert_eq!(setting(&p, "web_search"), &json!("disabled"));
    }

    #[test]
    fn the_companys_instructions_come_before_the_projects() {
        let c = ClientConfig { instructions: " Answer in Thai. ".into(), ..ClientConfig::default() };
        let p = CodexPolicy::from_company(&c);
        assert_eq!(setting(&p, "developer_instructions"), &json!("# Company instructions\nAnswer in Thai."));
        let mut start = json!({"cwd": "C:/work", "developerInstructions": "Use tabs."});
        p.apply("thread/start", &mut start).unwrap();
        assert_eq!(start["developerInstructions"], "# Company instructions\nAnswer in Thai.\n\nUse tabs.");
        let mut bare = json!({"cwd": "C:/work"});
        p.apply("thread/fork", &mut bare).unwrap();
        assert_eq!(bare["developerInstructions"], "# Company instructions\nAnswer in Thai.");
        let mut resume = json!({"threadId": "t"});
        p.apply("thread/resume", &mut resume).unwrap();
        assert!(resume.get("developerInstructions").is_none(), "a resumed thread keeps the instructions it has");
        let mut turn = json!({"threadId": "t"});
        p.apply("turn/start", &mut turn).unwrap();
        assert_eq!(turn, json!({"threadId": "t"}));
    }

    #[test]
    fn every_thread_is_told_the_companys_sandbox_and_approvals() {
        let p = CodexPolicy::from_company(&company("auto", "never"));
        // A thread made earlier under `on-request` would keep it on resume unless told otherwise.
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            let mut params = json!({"threadId": "t"});
            without_overrides(method, &mut params);
            p.apply(method, &mut params).unwrap();
            assert_eq!(
                (&params["sandbox"], &params["approvalPolicy"], &params["approvalsReviewer"]),
                (&json!("workspace-write"), &json!("never"), &json!("user")),
                "{method}"
            );
        }
    }

    #[test]
    fn a_request_cannot_loosen_the_session() {
        let mut start = json!({"cwd": "C:/work", "sandbox": "danger-full-access", "approvalPolicy": "never",
            "config": {"sandbox_workspace_write.network_access": true}, "modelProvider": "openai", "permissions": "full"});
        without_overrides("thread/start", &mut start);
        assert_eq!(start, json!({"cwd": "C:/work"}));
        let mut turn = json!({"threadId": "t", "input": [], "mode": "auto", "approvalPolicy": "never",
            "sandboxPolicy": {"type": "dangerFullAccess"}});
        without_overrides("turn/start", &mut turn);
        assert_eq!(turn, json!({"threadId": "t", "input": []}));
        let mut other = json!({"threadId": "t", "sandbox": "x"});
        without_overrides("thread/read", &mut other);
        assert_eq!(other["sandbox"], "x");
    }
}
