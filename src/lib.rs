#![recursion_limit = "256"]
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)
)]
//! Amaru Light: a personal daemon that turns GitHub issues into pull requests
//! by driving agent CLIs, then follows up on reviews.

use std::sync::LazyLock;

pub use amaru_forge as forge;
pub use amaru_support::process;

/// The commit this binary was built from, when the build says so
/// (`AMARU_REVISION`): every early-access build has the same version.
pub const REVISION: Option<&str> = match option_env!("AMARU_REVISION") {
    Some(revision) if !revision.is_empty() => Some(revision),
    _ => None,
};

/// What `amaru --version` prints: `0.2.0 (729c68d)`, or only the version.
pub static VERSION: LazyLock<String> =
    LazyLock::new(|| describe(env!("CARGO_PKG_VERSION"), REVISION));

fn describe(version: &str, revision: Option<&str>) -> String {
    match revision {
        Some(r) => format!("{version} ({})", r.get(..7).unwrap_or(r)),
        None => version.to_owned(),
    }
}

pub mod access;
pub mod actions;
pub mod agent;
pub mod agents;
pub mod app;
pub mod changes;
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
pub mod insights;
pub mod install;
pub mod lifecycle;
pub mod live;
pub mod login;
pub mod mcp;
pub mod notify;
pub mod plugins;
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

#[cfg(test)]
mod tests {
    #[test]
    fn a_version_names_its_commit_when_known() {
        let sha = "729c68d0123456789abcdef0123456789abcdef0";
        assert_eq!(super::describe("0.2.0", Some(sha)), "0.2.0 (729c68d)");
        assert_eq!(super::describe("0.2.0", None), "0.2.0");
    }
}
