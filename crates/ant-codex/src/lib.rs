//! Codex is the only engine. This crate holds what both ant-drones and ant-worker need to drive it: the
//! app-server process and its JSON-RPC ([`AppServer`]), the requests that wait on a person ([`requests`]), and the
//! company's policy as Codex applies it ([`policy`]).

mod app_server;
pub mod policy;
pub mod requests;

pub use app_server::{AppServer, Launch, Unasked};
