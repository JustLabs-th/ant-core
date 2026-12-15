//! A Codex policy as both ant-drones and ant-worker apply it: config overrides and a rules file at launch, a check
//! of the machine's own requirements before any thread, and on every request that opens a thread the sandbox,
//! approvals and instructions it is told and the thread Codex reports back. Queen's policy v1 arrives as a
//! [`NativePolicy`]; ant-drones still builds one from the legacy fields until Queen removes them.

mod native;

use std::path::Path;

use serde_json::{Value, json};

use crate::AppServer;

pub use native::NativePolicy;

/// A policy as Codex applies it: launch-time config overrides, a rules file, and what each thread is told and
/// checked against.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// Config overrides for Codex's launch (`ant_codex::Launch::config`).
    pub overrides: Vec<(String, Value)>,
    /// The company's instructions to the model, placed before a project's own.
    pub instructions: String,
    /// Codex's rules file for the commands the company forbids (`rules/ant-company.rules` in Codex's home).
    pub rules: String,
    /// The company's settings Codex cannot apply, to report.
    pub unapplied: Vec<String>,
    /// Codex's sandbox mode and approval policy, given to each thread as well as at launch (see [`Self::apply`]).
    pub sandbox: &'static str,
    pub approval: &'static str,
    /// Whether commands get the network, checked on each thread like the sandbox and approvals.
    pub network: bool,
}

impl Policy {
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
        if !opens_thread(method) {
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
        if !opens_thread(method) {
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

    /// Puts the policy's command rules where Codex reads its rules, replacing what an earlier start wrote, so a rule
    /// that was removed stops applying too.
    pub async fn write_rules(&self, codex_home: &Path) -> Result<(), String> {
        let dir = codex_home.join("rules");
        let write = async {
            tokio::fs::create_dir_all(&dir).await?;
            tokio::fs::write(dir.join("ant-company.rules"), &self.rules).await
        };
        write.await.map_err(|error| format!("could not write the company's command rules for Codex: {error}"))
    }

    /// Reads the machine's Codex requirements from a started Codex and stops it when they refuse this policy.
    pub async fn check_machine(&self, server: &AppServer) -> Result<(), String> {
        let checked = match server.request("configRequirements/read", Value::Null).await {
            Ok(requirements) => self.check_requirements(&requirements),
            Err(error) => Err(format!("Could not read this computer's Codex requirements: {error}")),
        };
        if checked.is_err() {
            server.stop().await;
        }
        checked
    }
}

/// Sends a request from a person's window to Codex under `policy`: what could loosen the session is taken out, the
/// policy is put on a request that opens a thread, and the thread Codex opened is checked. A thread looser than the
/// policy stops Codex; a stricter one carries a notice in `thread.companyPolicyNotice`.
pub async fn request(server: &AppServer, policy: Option<&Policy>, method: &str, mut params: Value) -> Result<Value, String> {
    without_overrides(method, &mut params);
    if let Some(policy) = policy {
        policy.apply(method, &mut params)?;
    }
    let mut response = server.request(method, params).await?;
    if let Some(policy) = policy {
        match policy.verify_thread(method, &response) {
            Ok(Some(notice)) => response["thread"]["companyPolicyNotice"] = json!(notice),
            Ok(None) => {}
            Err(error) => {
                server.stop().await;
                return Err(error);
            }
        }
    }
    Ok(response)
}

/// Whether a request opens a thread: the requests a policy is put on and checked against.
pub fn opens_thread(method: &str) -> bool {
    matches!(method, "thread/start" | "thread/resume" | "thread/fork")
}

/// The Codex app-server methods a person may call on a worker, a company machine: open a thread under the policy
/// (start, or resume one of their own), list, read, rename and archive their threads, run and stop a turn, list
/// models and read the account. A person's threads are the ones in their own Codex home on the worker, and `thread/resume` takes a thread
/// id, not a path, and opens it under the policy like `thread/start` (`apply`, `verify_thread`). Everything else
/// Codex offers its client (`command/exec` with its own `sandboxPolicy`, `fs/*`, `config/*`, `process/*`, plugins)
/// would reach past the sandbox and approvals the session was launched with, so it is refused. Widen this list when
/// ant-drones or Queen's jobs need a method, after checking it cannot do that.
const WORKER_METHODS: &[&str] = &[
    "thread/start",
    "thread/resume",
    "thread/list",
    "thread/read",
    "thread/name/set",
    "thread/archive",
    "turn/start",
    "turn/interrupt",
    "model/list",
    "account/read",
];

/// Refuses an app-server method a person may not call on a worker (see [`WORKER_METHODS`]).
pub fn check_worker_method(method: &str) -> Result<(), String> {
    if WORKER_METHODS.contains(&method) {
        return Ok(());
    }
    Err(format!(
        "{method} is not allowed on a worker: a session there may only start threads and turns under your company's policy. Ask your Queen administrator if you need it."
    ))
}

/// Managed desktop RPCs exposed to the webview. Local development mode retains its existing API.
pub fn check_desktop_method(method: &str) -> Result<(), String> {
    if WORKER_METHODS.contains(&method) || matches!(method,
        "command/list" | "mcpServerStatus/list" | "config/mcpServer/reload" | "app/list"
        | "thread/compact/start" | "thread/goal/get" | "thread/goal/set" | "thread/goal/clear"
    ) {
        return Ok(());
    }
    Err(format!("{method} is not allowed in a managed desktop session. Ask your Queen administrator."))
}

/// Refresh policy at execution boundaries, not only when opening a thread.
pub fn needs_policy_refresh(method: &str) -> bool {
    opens_thread(method) || matches!(method, "turn/start" | "thread/compact/start" | "thread/goal/set")
}

/// The company's instructions as the block Codex is given before a project's own.
pub fn company_instructions(text: &str) -> String {
    format!("# Company instructions\n{text}")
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

    /// A v1 policy as Queen sends it, with `changes` applied.
    fn policy(changes: Value) -> Policy {
        let mut value = json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": []},
            "web_search": "disabled", "instructions": ""
        });
        for (key, change) in changes.as_object().into_iter().flatten() {
            value[key] = change.clone();
        }
        NativePolicy::decode(value).unwrap().compile().unwrap()
    }

    #[test]
    fn refuses_an_approval_policy_the_machine_does_not_allow() {
        let never = policy(json!({"approvals": "never"}));
        let managed = json!({"requirements": {"allowedApprovalPolicies": ["on-request", "untrusted"]}});
        let error = never.check_requirements(&managed).unwrap_err();
        assert!(error.contains("on-request, untrusted") && error.contains("never"), "{error}");
        let allows = json!({"requirements": {"allowedApprovalPolicies": ["never", "on-request"]}});
        assert!(never.check_requirements(&allows).is_ok());
        for unmanaged in [json!({"requirements": null}), json!({"requirements": {"allowedApprovalPolicies": null}})] {
            assert!(never.check_requirements(&unmanaged).is_ok());
        }
    }

    #[test]
    fn rejects_a_thread_that_is_looser_than_the_policy() {
        let read_only = policy(json!({"sandbox": "read-only", "approvals": "never"}));
        let correct = json!({"sandbox": {"type": "readOnly", "networkAccess": false}, "approvalPolicy": "never"});
        let relaxed = json!({"sandbox": {"type": "readOnly", "networkAccess": false}, "approvalPolicy": "on-request"});
        let wider = json!({"sandbox": {"type": "workspaceWrite", "networkAccess": false}, "approvalPolicy": "never"});
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            assert_eq!(read_only.verify_thread(method, &correct), Ok(None));
            assert!(read_only.verify_thread(method, &relaxed).is_err());
            assert!(read_only.verify_thread(method, &wider).is_err());
            assert!(read_only.verify_thread(method, &json!({})).is_err());
        }
        assert_eq!(read_only.verify_thread("thread/read", &json!({})), Ok(None), "only opening a thread is checked");
    }

    #[test]
    fn managed_sessions_refuse_local_config_writes() {
        let managed = policy(json!({}));
        for method in ["config/value/write", "config/batchWrite", "experimentalFeature/enablement/set"] {
            assert!(managed.apply(method, &mut json!({})).is_err());
        }
        assert!(managed.apply("config/mcpServer/reload", &mut json!({})).is_ok());
    }

    #[test]
    fn every_thread_is_told_the_policys_sandbox_and_approvals() {
        let managed = policy(json!({"approvals": "untrusted"}));
        // A thread made earlier under another approval policy would keep it on resume unless told otherwise.
        for method in ["thread/start", "thread/resume", "thread/fork"] {
            let mut params = json!({"threadId": "t", "sandbox": "danger-full-access"});
            without_overrides(method, &mut params);
            managed.apply(method, &mut params).unwrap();
            assert_eq!(
                (&params["sandbox"], &params["approvalPolicy"], &params["approvalsReviewer"]),
                (&json!("workspace-write"), &json!("untrusted"), &json!("user")),
                "{method}"
            );
        }
    }

    #[test]
    fn the_companys_instructions_come_before_the_projects() {
        let managed = policy(json!({"instructions": " Answer in Thai. "}));
        let launched = managed.overrides.iter().find(|(key, _)| key == "developer_instructions").map(|(_, value)| value);
        assert_eq!(launched, Some(&json!("# Company instructions\nAnswer in Thai.")));
        let mut start = json!({"cwd": "C:/work", "developerInstructions": "Use tabs."});
        managed.apply("thread/start", &mut start).unwrap();
        assert_eq!(start["developerInstructions"], "# Company instructions\nAnswer in Thai.\n\nUse tabs.");
        let mut bare = json!({"cwd": "C:/work"});
        managed.apply("thread/fork", &mut bare).unwrap();
        assert_eq!(bare["developerInstructions"], "# Company instructions\nAnswer in Thai.");
        let mut resume = json!({"threadId": "t"});
        managed.apply("thread/resume", &mut resume).unwrap();
        assert!(resume.get("developerInstructions").is_none(), "a resumed thread keeps the instructions it has");
        let mut turn = json!({"threadId": "t"});
        managed.apply("turn/start", &mut turn).unwrap();
        assert_eq!(turn, json!({"threadId": "t"}));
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

    #[test]
    fn a_worker_allows_only_threads_turns_and_models() {
        for method in [
            "thread/start", "thread/resume", "thread/list", "thread/read", "thread/name/set", "thread/archive", "turn/start",
            "turn/interrupt", "model/list", "account/read",
        ] {
            assert!(check_worker_method(method).is_ok(), "{method}");
        }
        for method in [
            "command/exec", "fs/writeFile", "fs/readFile", "fs/remove", "config/value/write", "config/batchWrite",
            "process/spawn", "plugin/install", "thread/shellCommand", "", "THREAD/START",
        ] {
            let refusal = check_worker_method(method).unwrap_err();
            assert!(refusal.contains("not allowed on a worker"), "{method}: {refusal}");
        }
    }

    #[test]
    fn managed_desktop_rpc_boundary_is_allowlisted() {
        for method in ["thread/start", "turn/start", "command/list", "mcpServerStatus/list", "config/mcpServer/reload", "app/list", "thread/goal/set", "thread/compact/start"] {
            assert!(check_desktop_method(method).is_ok(), "{method}");
        }
        for method in ["command/exec", "fs/readFile", "plugin/install", "config/value/write", "thread/shellCommand", "account/login/start", "unknown"] {
            assert!(check_desktop_method(method).is_err(), "{method}");
        }
        assert!(needs_policy_refresh("turn/start"));
        assert!(needs_policy_refresh("thread/compact/start"));
        assert!(!needs_policy_refresh("turn/interrupt"));
    }

    /// Starts the real Codex under a v1 policy, checks the machine's requirements and opens a thread under it, as
    /// ant-drones and ant-worker do.
    #[tokio::test]
    #[ignore = "requires the Codex CLI on PATH"]
    async fn a_v1_policy_opens_a_real_codex_thread() {
        use crate::Launch;

        let managed = policy(json!({}));
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut config = managed.overrides.clone();
        config.push(("features.daemon_auto_start".into(), json!(false)));
        let (server, _events, init) = AppServer::start(Launch {
            binary: std::env::var_os("ANT_CODEX_SMOKE_BIN").map(std::path::PathBuf::from).unwrap_or_else(|| "codex".into()),
            home: home.path().to_owned(),
            config,
            env: vec![],
            folder: None,
            client: "ant-codex-policy-test",
            version: env!("CARGO_PKG_VERSION"),
        })
        .await
        .unwrap();
        managed.check_machine(&server).await.unwrap();
        let checked = async {
            let result = request(&server, Some(&managed), "thread/start", json!({"cwd": workspace.path(), "sandbox": "danger-full-access", "approvalPolicy": "never"})).await?;
            let thread = result["thread"]["id"].as_str().ok_or("Codex returned no thread id")?;
            assert!(result["thread"].get("companyPolicyNotice").is_none(), "Codex applied the policy as asked");
            // An empty thread has no persisted rollout in Codex 0.175.0.
            // The desktop keeps newly opened threads loaded instead of resuming them.
            // If a future binary persists empty threads, still verify its returned policy.
            match request(&server, Some(&managed), "thread/resume", json!({"threadId": thread, "sandbox": "danger-full-access", "approvalPolicy": "never"})).await {
                Ok(resumed) => {
                    assert_eq!(resumed["thread"]["id"], thread);
                    assert_eq!(resumed["approvalPolicy"], managed.approval);
                    assert_eq!(resumed["sandbox"]["type"], "workspaceWrite");
                    assert_eq!(resumed["sandbox"]["networkAccess"], false);
                }
                Err(error) if error == format!("no rollout found for thread id {thread}") => {
                    eprintln!("Native empty-thread resume behavior verified; persisted turn resume requires a separate test.");
                }
                Err(error) => return Err(error),
            }
            let models = server.request("model/list", json!({"limit": 1})).await?;
            assert!(models["data"].is_array(), "native model/list shape changed");
            Ok::<(), String>(())
        }.await;
        server.stop().await;
        checked.unwrap();
        assert!(init["userAgent"].as_str().unwrap().contains("ant-codex-policy-test"));
        assert!(server.is_closed());
    }
}
