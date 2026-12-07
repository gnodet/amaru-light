use super::*;
use crate::settings::{DriverKind, Span};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    (dir, store)
}

fn project(repo: &str) -> ProjectSettings {
    serde_yaml::from_str(&format!(
        "repo: {repo}\nagent: claude\nintake: {{labels: [amaru]}}\n"
    ))
    .unwrap()
}

#[test]
fn keeps_runtimes_and_projects() {
    let (_dir, store) = store();
    let mut codex = AgentSettings::bare(DriverKind::Codex, "codex");
    store.save_runtime("codex", &codex).unwrap();
    codex.args = vec!["--full-auto".into()];
    store.save_runtime("codex", &codex).unwrap();
    store.save_project(&project("me/app")).unwrap();
    let mut renamed = project("Me/App");
    renamed.base_branch = "dev".into();
    store.save_project(&renamed).unwrap();
    let stored = store.stored().unwrap();
    assert_eq!(stored.runtimes["codex"], codex);
    assert_eq!(stored.projects.len(), 1);
    assert_eq!(stored.projects[0].repo, "Me/App");
    assert_eq!(stored.projects[0].base_branch, "dev");
    assert!(store.delete_project("ME/APP").unwrap());
    assert!(!store.delete_project("me/app").unwrap());
    assert!(store.delete_runtime("codex").unwrap());
    assert!(store.stored().unwrap().runtimes.is_empty());
}

#[test]
fn keeps_the_policy_and_the_setup_state() {
    let (_dir, store) = store();
    assert_eq!(store.policy().unwrap(), Policy::default());
    let policy = Policy {
        poll_interval: Some(Span::secs(120)),
        ..Policy::default()
    };
    store.save_policy(&policy).unwrap();
    assert_eq!(store.policy().unwrap(), policy);
    assert!(store.setup_state().unwrap().completed_at.is_none());
    let done = store.complete_setup("skipped").unwrap();
    assert_eq!(done.how.as_deref(), Some("skipped"));
    // A second completion keeps the first.
    assert_eq!(store.complete_setup("finished").unwrap(), done);
}

#[test]
fn lists_secrets_without_their_values() {
    let (_dir, store) = store();
    store.set_secret("GH_TOKEN", "one").unwrap();
    store.set_secret("GH_TOKEN", "two").unwrap();
    store.set_secret("JIRA_TOKEN", "three").unwrap();
    let names: Vec<String> = store
        .secrets()
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["GH_TOKEN", "JIRA_TOKEN"]);
    assert_eq!(store.secret_values().unwrap()["GH_TOKEN"], "two");
    assert!(store.delete_secret("GH_TOKEN").unwrap());
    assert_eq!(store.secrets().unwrap().len(), 1);
}

#[test]
fn the_database_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, _store) = store();
    let mode = std::fs::metadata(dir.path().join("state/amaru.db"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);
}
