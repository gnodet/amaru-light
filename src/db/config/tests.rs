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
    // A project needs its runtime.
    assert!(store.save_project(&project("me/app")).is_err());
    let claude = AgentSettings::bare(DriverKind::Claude, "claude");
    store.save_runtime("claude", &claude).unwrap();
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
    assert!(!store.stored().unwrap().runtimes.contains_key("codex"));
}

/// A runtime with every setting but `instructions`, which needs a resource.
const FULL_RUNTIME: &str = "{driver: opencode, command: oc, args: [-v], env: {A: b}, login: [in], \
    login_with_key: [key], login_status: [st], logout: [], setup: [[a, b]], \
    install: [i], uninstall: [u], endpoint: {url: 'http://llm/v1', models: [m]}}";

const FULL_PROJECT: &str = "repo: me/app
agent: claude
base_branch: dev
fork: bot/app
branch_prefix: bot
delete_merged_branches: false
jira: {url: 'https://jira.example.com', project: APP}
intake: {labels: [a], assignee: me}
step_timeout: 10m
idle_timeout: 5m
own_accounts_only: true
checks: [{name: check, run: make check}]
max_fix_rounds: 7
review: {self: 'off', reviewer_agent: claude, reviewers: [me], reaction: eyes}
workspace: {keep_blocked: 3d}
plan: 'on'
effort: {default: max, agents: {plan: {max: claude}}}
pr_review: {agents: [claude]}
attribution: {author: octocat, co_authors: [{name: Ann, email: ann@example.com}]}
";

/// Every setting has its column: none is lost or changed on the way.
#[test]
fn a_project_and_a_runtime_come_back_as_saved() {
    let (_dir, store) = store();
    let runtime: AgentSettings = serde_yaml::from_str(FULL_RUNTIME).unwrap();
    store.save_runtime("claude", &runtime).unwrap();
    assert_eq!(store.runtimes().unwrap()["claude"], runtime);
    let project: ProjectSettings = serde_yaml::from_str(FULL_PROJECT).unwrap();
    let saved = store.save_project(&project).unwrap();
    assert_eq!(saved.agent, "profile:claude");
    let reviewer = saved.review.reviewer_agent.as_deref();
    assert_eq!(reviewer, Some("profile:claude"));
    let json = |p: &ProjectSettings| serde_json::to_value(p).unwrap();
    let back = store.project("me/app").unwrap().unwrap();
    assert_eq!(json(&back), json(&saved));
    let mut expected = project;
    expected.agent.clone_from(&saved.agent);
    expected.review.reviewer_agent = saved.review.reviewer_agent;
    assert_eq!(json(&back), json(&expected));
}

/// The store itself keeps what is in use, whoever asks.
#[test]
fn a_used_runtime_and_a_used_profile_stay() {
    let (_dir, store) = store();
    let claude = AgentSettings::bare(DriverKind::Claude, "claude");
    store.save_runtime("claude", &claude).unwrap();
    let mut second = project("me/web");
    second.review.reviewer_agent = Some("claude".into());
    second.review.self_review = crate::settings::SelfReview::OtherAgent;
    second.agent = store.save_project(&project("me/app")).unwrap().agent;
    store.save_project(&second).unwrap();
    let error = store.delete_runtime("claude").unwrap_err();
    assert!(error.is::<InUse>());
    let text = error.to_string();
    assert!(text.contains("used by 2 projects and 2 profiles"), "{text}");
    // The foreign key refuses it too.
    let deleted = store.with(|c| Ok(c.execute("DELETE FROM runtimes", [])?));
    assert!(deleted.is_err());
    assert!(store.delete_profile("claude").unwrap_err().is::<InUse>());
    assert!(
        store
            .with(|c| Ok(c.execute("DELETE FROM profiles", [])?))
            .is_err()
    );
}

/// An account limited to a project stays limited when the project goes.
#[test]
fn an_accounts_limit_outlives_its_project_and_runtime() {
    let (_dir, store) = store();
    let claude = AgentSettings::bare(DriverKind::Claude, "claude");
    store.save_runtime("claude", &claude).unwrap();
    store.save_project(&project("me/app")).unwrap();
    let id = "default:claude";
    let limits = ["me/app".to_owned()];
    assert!(store.set_account_projects(id, &["me/x".into()]).is_err());
    store.set_account_projects(id, &limits).unwrap();
    assert!(store.delete_project("me/app").unwrap());
    assert!(store.projects().unwrap().is_empty());
    assert_eq!(store.account_projects(id).unwrap(), limits);
    store.delete_profile("claude").unwrap();
    assert!(store.delete_runtime("claude").unwrap());
    assert!(!store.delete_runtime("claude").unwrap());
    assert!(store.runtimes().unwrap().is_empty());
    assert_eq!(store.account_projects(id).unwrap(), limits);
    store.save_runtime("claude", &claude).unwrap();
    store.save_project(&project("me/app")).unwrap();
    assert_eq!(store.account_projects(id).unwrap(), limits);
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

#[test]
fn the_installation_keeps_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state/amaru.db");
    let id = Store::open(&path).unwrap().installation_id().unwrap();
    assert_eq!(id.len(), 32);
    // The same after a restart, and another for another installation.
    assert_eq!(Store::open(&path).unwrap().installation_id().unwrap(), id);
    let (_other, store) = store();
    assert_ne!(store.installation_id().unwrap(), id);
}
