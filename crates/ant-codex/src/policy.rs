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
