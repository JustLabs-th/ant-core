//! Codex is the only engine. This crate holds what both ant-drones and ant-worker need to drive it: the
//! app-server process and its JSON-RPC ([`AppServer`]), and the requests that wait on a person ([`requests`]).

mod app_server;
pub mod requests;

pub use app_server::{AppServer, Launch, Unasked};
