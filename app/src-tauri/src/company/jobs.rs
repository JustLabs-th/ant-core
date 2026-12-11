//! Worker jobs, from ant-queen's `/v1/jobs` (ant-queen `docs/worker-jobs.md`): the jobs this person made for workers
//! they may drive. Queen runs them; this only asks it.

use std::path::Path;

use reqwest::Method;
use serde_json::Value;

use super::settings::{Config, discover, http, unreachable};
use super::token::access_token;

/// Calls `method` on `/v1/jobs{path}` as this person, with `body` as JSON, and returns queen's answer (or null for
/// an empty one).
pub async fn jobs_call(home: &Path, method: Method, path: &str, body: Option<Value>) -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let mut request = http()?.request(method, format!("{}/jobs{path}", c.gateway)).bearer_auth(&token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let resp = request.send().await.map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(refusal(status, &text));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// What to tell the person when queen refuses: its own words, or what the status means for jobs.
fn refusal(status: u16, text: &str) -> String {
    let said = text.trim();
    match status {
        404 if said.is_empty() || said == "404 page not found" => "This job is gone, or this ant-queen cannot run jobs yet; it needs an update.".to_owned(),
        _ if said.is_empty() => format!("ant-queen refused (HTTP {status})."),
        _ => said.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queens_own_words_reach_the_person() {
        assert_eq!(refusal(400, "the schedule \"x\" is not a cron expression\n"), "the schedule \"x\" is not a cron expression");
        assert_eq!(refusal(403, "you may not drive this worker, so you cannot give it jobs"), "you may not drive this worker, so you cannot give it jobs");
        assert!(refusal(404, "404 page not found\n").contains("needs an update"));
        assert_eq!(refusal(503, ""), "ant-queen refused (HTTP 503).");
    }
}
