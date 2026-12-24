#![recursion_limit = "256"]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)
)]
//! Amaru Light: a personal daemon that turns GitHub issues into pull requests
//! by driving agent CLIs, then follows up on reviews.

pub use amaru_forge as forge;
pub use amaru_support::process;

pub mod access;
pub mod actions;
pub mod agent;
pub mod agents;
pub mod app;
pub mod checks;
pub mod cleanup;
pub mod configure;
pub mod contract;
pub mod cron;
pub mod db;
pub mod diagnostics;
pub mod guard;
pub mod host;
pub mod init;
pub mod install;
pub mod lifecycle;
pub mod live;
pub mod login;
pub mod mcp;
pub mod prompts;
pub mod scheduler;
pub mod settings;
pub mod setup;
pub mod site;
#[cfg(test)]
mod testing;
pub mod ticket;
pub mod wanaku;
pub mod web;
pub mod workflow;
pub mod worktree;
