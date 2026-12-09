//! The ant-workers this person may drive, from ant-queen's `GET /v1/link/workers`. Driving one is `worker_link`.

use std::path::Path;

use serde_json::{Value, json};

use super::settings::{Config, discover, http, unreachable};
use super::token::access_token;

/// `[{id, label, online}]`: the workers queen lets this person drive, and whether each is connected now.
pub async fn drivable_workers(home: &Path) -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let resp = http()?.get(format!("{}/link/workers", c.gateway)).bearer_auth(&token).send().await.map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status();
    if status.as_u16() == 404 {
        return Err("This ant-queen cannot list workers yet; it needs an update.".to_owned());
    }
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let said = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("no reason given");
        return Err(format!("ant-queen refused (HTTP {}): {said}", status.as_u16()));
    }
    Ok(body.get("workers").cloned().unwrap_or_else(|| json!([])))
}
