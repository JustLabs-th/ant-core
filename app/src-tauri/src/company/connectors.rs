//! The company's connectors (Gitea and the rest) that ant-queen offers this person, and their own accounts on them.
//! Codex reaches the connectors' tools through the local bridge (`codex_gateway`); this is the Connectors page.

use std::path::Path;

use serde_json::{Value, json};

use super::settings::{Config, discover, http, unreachable};
use super::token::access_token;

/// The MCP server name the company's connectors appear under in Codex.
pub const MCP_SERVER: &str = "ant-queen";

/// The company connectors this person may use, from ant-queen's `/v1/connectors`:
/// `[{name, auth, connected, account?, connect_url?}]`. `connect_url` is a personal link, valid for a few minutes,
/// that connects the person's own account.
pub async fn connectors(home: &Path) -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let resp = http()?.get(format!("{}/connectors", c.gateway)).bearer_auth(&token).send().await.map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let said = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("no reason given");
        return Err(format!("ant-queen refused (HTTP {}): {said}", status.as_u16()));
    }
    Ok(body.get("connectors").cloned().unwrap_or_else(|| json!([])))
}

/// Forgets this person's account for a company connector (ant-queen keeps no token for it afterwards).
pub async fn disconnect_connector(home: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("not a connector name".to_owned());
    }
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let resp = http()?
        .delete(format!("{}/connectors/{name}/connection", c.gateway))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| unreachable("ant-queen", &e))?;
    match resp.status().as_u16() {
        204 | 404 => Ok(()),
        s => Err(format!("ant-queen refused (HTTP {s})")),
    }
}
