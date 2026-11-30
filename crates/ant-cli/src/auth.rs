//! Signing in to ant-queen from the terminal, and the model client that follows.
//!
//! Two ways in: the company sign-in (`ant --login`, a code to enter in the browser; the refresh
//! token lives in the system credential store), or a gateway key for scripts and CI
//! (`ANT_GATEWAY_KEY`, with `ANT_GATEWAY_URL` unless the build knows the gateway).

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use ant_core::company;
use ant_core::{ModelClient, OpenAiClient};

/// The gateway this build was made for, and the refresh token in the system credential store.
pub fn setup() {
    company::set_defaults(ant_core::company_defaults!());
    ant_core::use_token_store(Arc::new(ant_core::OsTokenStore));
}

pub async fn login(home: &Path) -> Result<()> {
    let started = company::start_sign_in().await.map_err(|e| anyhow!(e))?;
    let field = |k: &str| started.get(k).and_then(|v| v.as_str()).unwrap_or("").to_owned();
    eprintln!("Open {} and enter the code {}", field("verificationUri"), field("userCode"));
    let link = field("verificationUriComplete");
    if !link.is_empty() {
        eprintln!("(or go straight to {link})");
    }
    eprintln!("Waiting for you to finish signing in…");
    let status = company::finish_sign_in(home).await.map_err(|e| anyhow!(e))?;
    let name = status.pointer("/profile/name").and_then(|v| v.as_str()).unwrap_or("you");
    eprintln!("Signed in as {name}.");
    Ok(())
}

pub async fn logout(home: &Path) {
    company::sign_out_remote(home).await;
    eprintln!("Signed out.");
}

/// The client to use and the model to start with (`wanted` is `--model` or `settings.json`'s).
pub async fn client(home: &Path, wanted: Option<String>) -> Result<(Arc<dyn ModelClient>, String)> {
    if let Some(key) = std::env::var("ANT_GATEWAY_KEY").ok().filter(|k| !k.trim().is_empty()) {
        let url = match std::env::var("ANT_GATEWAY_URL").ok().filter(|u| !u.trim().is_empty()) {
            Some(u) => u,
            None => company::Config::load().map_err(|e| anyhow!(e))?.gateway,
        };
        let model = wanted.context("with ANT_GATEWAY_KEY, name the model: --model, ANT_MODEL or `model` in settings.json")?;
        let client = OpenAiClient::new(key.trim(), url.trim()).context("could not set up the gateway client")?;
        return Ok((Arc::new(client), model));
    }
    let config = company::Config::load().map_err(|e| anyhow!(e))?;
    if company::current(home).is_none() {
        bail!("not signed in to ant-queen; run `ant --login` (or set ANT_GATEWAY_KEY for a script)");
    }
    company::refresh_models(home).await.map_err(|e| anyhow!(e))?;
    let model = match wanted {
        Some(m) => m,
        None => company::models().1.context("ant-queen gives your account no models; ask the gateway admin for an access policy")?,
    };
    Ok((company::client(&config, home), model))
}
