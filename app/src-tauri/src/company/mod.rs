//! Company sign-in: the way into ant-queen, the only model backend. The person signs in with the company's identity
//! provider; every model request (through the Codex bridge) carries their access token, and ant-queen maps their
//! groups to an access policy (models, rate, budget) and accounts usage per person.

mod account;
mod catalog;
pub mod commands;
mod connectors;
mod settings;
mod token;
mod workers;

use std::sync::Mutex;

pub use account::{cancel_sign_in, current, finish_sign_in, refresh_status, sign_out_remote, start_sign_in, status};
pub use catalog::{ClientConfig, ClientTools, ModelInfo, client_config, model_info, models, refresh_models};
pub use connectors::{MCP_SERVER, connectors, disconnect_connector};
pub use settings::{Config, Defaults, discover, set_defaults};
pub use token::{OsTokenStore, access_token, use_token_store};
pub use workers::drivable_workers;
#[cfg(test)]
pub use token::MemoryTokenStore;

/// A lock that a panic in another holder does not poison for good.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
