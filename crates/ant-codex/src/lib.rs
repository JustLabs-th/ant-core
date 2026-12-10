//! Codex is the only engine. This crate holds what both ant-drones and ant-worker need to drive it: the
//! app-server process and its JSON-RPC ([`AppServer`]), the requests that wait on a person ([`requests`]), and the
//! company's policy as Codex applies it ([`policy`]), and queen as Codex's model provider ([`provider`]) with the
//! catalog of the company's models ([`catalog`]).

mod app_server;
pub mod catalog;
pub mod policy;
pub mod provider;
pub mod requests;

pub use app_server::{AppServer, Launch, Unasked};
