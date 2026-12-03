//! What the company's settings (`/v1/client-config`) mean for a Codex session. Codex enforces its own sandbox and
//! approvals, so the settings become Codex config overrides given at launch. A setting Codex cannot enforce refuses
//! the session instead of running without it. This reads values only: no process, no window.

use ant_core::{PermissionMode, ToolFilter};
use ant_core::company::ClientConfig;
use serde_json::{Value, json};

/// Where to go when Codex cannot honour the company's settings.
const USE_ANT: &str = "Start Ant Drones with ANT_CODEX_COMPANY_SSO=0 to use the Ant engine, which applies them.";

/// The company's settings as Codex sees them.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexPolicy {
    /// `key = value` overrides for `codex -c`; they outrank the Codex home's own config.toml.
    pub overrides: Vec<(String, Value)>,
    /// The company's instructions to the model, placed before a project's own.
    pub instructions: String,
    /// Codex's sandbox mode and approval policy, given to each thread as well as at launch (see [`Self::apply`]).
    sandbox: &'static str,
    approval: &'static str,
}

impl CodexPolicy {
    pub fn from_company(company: &ClientConfig) -> Result<Self, String> {
        let tools = ToolFilter::new(company.tools.allow.clone(), company.tools.deny.clone());
        if !company.deny_rules.is_empty() || !tools.is_open() {
            return Err(format!(
                "Your company limits which tools and commands may be used, and Codex sessions cannot enforce those limits yet. {USE_ANT}"
            ));
        }
        if company.sandbox.trim().eq_ignore_ascii_case("appcontainer") {
            return Err(format!("Your company requires the AppContainer sandbox for commands, which Codex does not have. {USE_ANT}"));
        }
        let (sandbox, approval) = sandbox_and_approval(company)?;
        let mut overrides = vec![
            ("sandbox_mode".to_owned(), json!(sandbox)),
            ("approval_policy".to_owned(), json!(approval)),
            ("approvals_reviewer".to_owned(), json!("user")),
            ("windows.sandbox".to_owned(), json!("unelevated")),
            // The tool set's folders besides the project.
            ("sandbox_workspace_write.writable_roots".to_owned(), json!(company.paths)),
            // Ant limits web requests to the tool set's hosts; Codex cannot name hosts, so commands get no network and
            // the hosted web search is off. Stricter than Ant, never looser.
            ("sandbox_workspace_write.network_access".to_owned(), json!(false)),
            ("web_search".to_owned(), json!("disabled")),
        ];
        let instructions = company.instructions.trim().to_owned();
        if !instructions.is_empty() {
            overrides.push(("developer_instructions".to_owned(), json!(company_instructions(&instructions))));
        }
        Ok(Self { overrides, instructions, sandbox, approval })
    }

    /// The overrides as `codex` arguments.
    pub fn args(&self) -> Vec<String> {
        self.overrides.iter().flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")]).collect()
    }

    /// Puts the company's settings on a request that opens a thread. Codex does not take the launch-time approval
    /// policy for every thread (a resumed one keeps the policy it was made with), so each thread is told it.
    /// A new chat that brings the project's instructions keeps the company's before them: the thread's
    /// `developerInstructions` would otherwise replace the launch-time ones.
    pub fn apply(&self, method: &str, params: &mut Value) {
        if !matches!(method, "thread/start" | "thread/resume" | "thread/fork") {
            return;
        }
        let Some(params) = params.as_object_mut() else { return };
        params.insert("sandbox".to_owned(), json!(self.sandbox));
        params.insert("approvalPolicy".to_owned(), json!(self.approval));
        params.insert("approvalsReviewer".to_owned(), json!("user"));
        if self.instructions.is_empty() || method == "thread/resume" {
            return;
        }
        let company = company_instructions(&self.instructions);
        let combined = match params.get("developerInstructions").and_then(Value::as_str).map(str::trim) {
            Some(project) if !project.is_empty() => format!("{company}\n\n{project}"),
            _ => company,
        };
        params.insert("developerInstructions".to_owned(), json!(combined));
    }
}

fn company_instructions(text: &str) -> String {
    format!("# Company instructions\n{text}")
}

/// Codex's sandbox and approval policy for the most the company lets a person choose in Ant (its `max_mode`, or
/// auto when it sets none). Codex has no mode selector, so that is the session's mode.
///
/// A command leaves Codex's sandbox only through an approval: `on-request` lets the model ask for it, so it needs the
/// company to allow leaving the sandbox; `never` keeps every command inside and asks nobody, like Ant's auto mode in
/// a sandbox. Codex has no policy that asks before each edit or command (it refuses to start with `untrusted`), so a
/// company that caps people below auto cannot use it.
fn sandbox_and_approval(company: &ClientConfig) -> Result<(&'static str, &'static str), String> {
    let mode = PermissionMode::parse(&company.max_mode).unwrap_or(PermissionMode::Auto);
    let may_leave = company.may_run_outside_sandbox();
    match mode {
        PermissionMode::Plan => Ok(("read-only", "never")),
        PermissionMode::Auto if may_leave => Ok(("workspace-write", "on-request")),
        PermissionMode::Auto => Ok(("workspace-write", "never")),
        PermissionMode::Default | PermissionMode::AcceptEdits => Err(format!(
            "Your company has each edit or command approved first, and Codex cannot ask before each one. {USE_ANT}"
        )),
    }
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
        let p = CodexPolicy::from_company(c).unwrap();
        (setting(&p, "sandbox_mode").as_str().unwrap().into(), setting(&p, "approval_policy").as_str().unwrap().into())
    }

    #[test]
    fn commands_leave_the_sandbox_only_when_the_company_says_ask() {
        assert_eq!(mode_of(&company("", "")), ("workspace-write".into(), "never".into()), "nothing said keeps commands inside");
        assert_eq!(mode_of(&company("auto", "never")), ("workspace-write".into(), "never".into()));
        assert_eq!(mode_of(&company("auto", "ask")), ("workspace-write".into(), "on-request".into()));
    }

    #[test]
    fn the_companys_most_permissive_mode_caps_the_session() {
        assert_eq!(mode_of(&company("plan", "ask")), ("read-only".into(), "never".into()));
        assert_eq!(mode_of(&company("plan", "never")), ("read-only".into(), "never".into()));
    }

    #[test]
    fn what_codex_cannot_enforce_refuses_the_session() {
        // Codex cannot ask before each edit or command, whatever the company says about leaving the sandbox.
        for (mode, outside) in [("default", "never"), ("default", "ask"), ("accept-edits", "ask")] {
            let refused = CodexPolicy::from_company(&company(mode, outside)).unwrap_err();
            assert!(refused.contains("ANT_CODEX_COMPANY_SSO=0"), "{mode}/{outside}: {refused}");
        }
        let rules = ClientConfig { deny_rules: vec!["shell(git push:*)".into()], ..ClientConfig::default() };
        assert!(CodexPolicy::from_company(&rules).is_err());
        let mut tools = ClientConfig::default();
        tools.tools.deny = vec!["fetch".into()];
        assert!(CodexPolicy::from_company(&tools).is_err());
        let mut only_some = ClientConfig::default();
        only_some.tools.allow = vec!["read_file".into()];
        assert!(CodexPolicy::from_company(&only_some).is_err());
        // The default member tool set allows `*`: that limits nothing.
        let mut everything = ClientConfig::default();
        everything.tools.allow = vec!["*".into()];
        assert!(CodexPolicy::from_company(&everything).is_ok());
        let appcontainer = ClientConfig { sandbox: " AppContainer ".into(), ..ClientConfig::default() };
        assert!(CodexPolicy::from_company(&appcontainer).unwrap_err().contains("AppContainer"));
    }

    #[test]
    fn the_tool_sets_folders_are_writable_and_commands_get_no_network() {
        let c = ClientConfig { paths: vec![r"D:\shared\libs".into()], ..ClientConfig::default() };
        let p = CodexPolicy::from_company(&c).unwrap();
        assert_eq!(setting(&p, "sandbox_workspace_write.writable_roots"), &json!([r"D:\shared\libs"]));
        assert_eq!(setting(&p, "sandbox_workspace_write.network_access"), &json!(false));
        assert_eq!(setting(&p, "web_search"), &json!("disabled"));
        // A Windows path survives as a TOML string: JSON's escaped backslash is TOML's too.
        assert!(p.args().contains(&r#"sandbox_workspace_write.writable_roots=["D:\\shared\\libs"]"#.to_owned()));
    }

    #[test]
    fn the_companys_instructions_come_before_the_projects() {
        let c = ClientConfig { instructions: " Answer in Thai. ".into(), ..ClientConfig::default() };
        let p = CodexPolicy::from_company(&c).unwrap();
        assert_eq!(setting(&p, "developer_instructions"), &json!("# Company instructions\nAnswer in Thai."));
        let mut start = json!({"cwd": "C:/work", "developerInstructions": "Use tabs."});
        p.apply("thread/start", &mut start);
        assert_eq!(start["developerInstructions"], "# Company instructions\nAnswer in Thai.\n\nUse tabs.");
        let mut bare = json!({"cwd": "C:/work"});
        p.apply("thread/fork", &mut bare);
        assert_eq!(bare["developerInstructions"], "# Company instructions\nAnswer in Thai.");
        let mut resume = json!({"threadId": "t"});
        p.apply("thread/resume", &mut resume);
        assert!(resume.get("developerInstructions").is_none(), "a resumed thread keeps the instructions it has");
        let mut turn = json!({"threadId": "t"});
        p.apply("turn/start", &mut turn);
        assert_eq!(turn, json!({"threadId": "t"}));
    }

    #[test]
    fn every_thread_is_told_the_companys_sandbox_and_approvals() {
        let p = CodexPolicy::from_company(&company("auto", "never")).unwrap();
        // A thread made earlier under `on-request` would keep it on resume unless told otherwise.
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            let mut params = json!({"threadId": "t"});
            without_overrides(method, &mut params);
            p.apply(method, &mut params);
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
