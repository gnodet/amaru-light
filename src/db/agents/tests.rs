use super::*;
use crate::agents::{InUse, ResourceKind};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
    (dir, store)
}

fn resource(store: &Store, name: &str, kind: ResourceKind) -> Resource {
    store
        .create_resource(&ResourceSpec {
            kind: Some(kind),
            name: name.into(),
            content: format!("{name} v1"),
            ..ResourceSpec::default()
        })
        .unwrap()
}

fn is_in_use(e: &anyhow::Error) -> bool {
    e.downcast_ref::<InUse>().is_some()
}

#[test]
fn seeds_the_built_in_roles_once() {
    let (dir, store) = store();
    let roles = store.roles().unwrap();
    assert_eq!(roles.len(), 8);
    assert!(roles.iter().all(|r| r.builtin));
    assert!(roles.iter().any(|r| r.id == "code-reviewer"));
    assert!(roles.iter().any(|r| r.id == "triage"));
    drop(store);
    let again = Store::open(&dir.path().join("db.sqlite")).unwrap();
    assert_eq!(again.roles().unwrap().len(), 8);
}

#[test]
fn creates_edits_and_deletes_custom_roles() {
    let (_dir, store) = store();
    let spec = RoleSpec {
        name: "Code Reviewer".into(),
        responsibilities: vec!["Review".into()],
        ..RoleSpec::default()
    };
    let role = store.create_role(&spec).unwrap();
    assert_eq!(role.id, "code-reviewer-2");
    assert!(!role.builtin);
    let edited = RoleSpec {
        instructions: "Be terse".into(),
        ..spec
    };
    let role = store.update_role(&role.id, &edited).unwrap();
    assert_eq!(role.spec.instructions, "Be terse");
    store.delete_role(&role.id).unwrap();
    assert!(store.role(&role.id).unwrap().is_none());
    assert!(store.update_role("nope", &edited).is_err());
}

#[test]
fn built_in_roles_cannot_be_deleted() {
    let (_dir, store) = store();
    let err = store.delete_role("qa-engineer").unwrap_err();
    assert!(is_in_use(&err));
    assert!(store.delete_role("nope").is_err());
}

#[test]
fn resources_are_versioned_and_shared_between_roles() {
    let (_dir, store) = store();
    let skill = resource(&store, "Code Review", ResourceKind::Skill);
    assert_eq!(skill.version, 1);
    let mut spec = ResourceSpec {
        name: "Code Review".into(),
        description: "How to review".into(),
        content: "Code Review v1".into(),
        ..ResourceSpec::default()
    };
    // Only the description changed: no new version.
    assert_eq!(store.update_resource(&skill.id, &spec).unwrap().version, 1);
    spec.content = "v2".into();
    spec.note = Some("tighter".into());
    let saved = store.update_resource(&skill.id, &spec).unwrap();
    assert_eq!((saved.version, saved.content.as_str()), (2, "v2"));
    let versions = store.resource_versions(&skill.id).unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].note.as_deref(), Some("tighter"));
    assert_eq!(versions[1].content, "Code Review v1");
    for role in ["code-reviewer", "security-engineer"] {
        let r = store
            .set_role_resources(role, std::slice::from_ref(&skill.id))
            .unwrap();
        assert_eq!(r.resources, std::slice::from_ref(&skill.id));
    }
    assert_eq!(store.resource_users(&skill.id).unwrap().len(), 2);
    assert!(is_in_use(&store.delete_resource(&skill.id).unwrap_err()));
    store.set_role_resources("code-reviewer", &[]).unwrap();
    store.set_role_resources("security-engineer", &[]).unwrap();
    store.delete_resource(&skill.id).unwrap();
    assert!(store.resource(&skill.id).unwrap().is_none());
}

#[test]
fn a_resource_keeps_its_kind_and_links_must_exist() {
    let (_dir, store) = store();
    let kb = resource(&store, "ADRs", ResourceKind::Knowledge);
    let spec = ResourceSpec {
        kind: Some(ResourceKind::Skill),
        name: "ADRs".into(),
        ..ResourceSpec::default()
    };
    assert!(store.update_resource(&kb.id, &spec).is_err());
    assert!(
        store
            .set_role_resources("qa-engineer", &["nope".into()])
            .is_err()
    );
    let kinds = store.resources(Some(ResourceKind::Knowledge)).unwrap();
    assert_eq!(kinds.len(), 1);
    assert!(
        store
            .resources(Some(ResourceKind::Skill))
            .unwrap()
            .is_empty()
    );
}

/// A profile spec with an account and a project-only knowledge base.
fn profile_spec(store: &Store) -> (ProfileSpec, Account, Resource) {
    let kb = resource(store, "Standards", ResourceKind::Knowledge);
    let account = store
        .create_account(&AccountSpec {
            name: "Claude Work".into(),
            driver: DriverKind::Claude,
            method: SignInMethod::Browser,
        })
        .unwrap();
    let spec = ProfileSpec {
        name: "Reviewer A".into(),
        role: "code-reviewer".into(),
        runtime: "claude".into(),
        model: Some("opus".into()),
        reasoning_effort: None,
        account: Some(account.id.clone()),
        resources: vec![ProfileResource {
            resource: kb.id.clone(),
            project: Some("me/app".into()),
            active: true,
        }],
        mcp_servers: vec![],
    };
    (spec, account, kb)
}

#[test]
fn a_profile_round_trips_its_reasoning_effort() {
    use crate::settings::ReasoningEffort;
    let (_dir, store) = store();
    let (spec, _account, _kb) = profile_spec(&store);
    // Saved with an effort, it reads back with it.
    let with = store
        .create_profile(&ProfileSpec {
            reasoning_effort: Some(ReasoningEffort::Xhigh),
            ..spec.clone()
        })
        .unwrap();
    assert_eq!(
        store.profile(&with.id).unwrap().unwrap().reasoning_effort,
        Some(ReasoningEffort::Xhigh)
    );
    // Saved without one — as a profile from before the migration reads, its
    // column being NULL — it is none.
    let without = store
        .create_profile(&ProfileSpec {
            name: "No Effort".into(),
            ..spec
        })
        .unwrap();
    assert_eq!(
        store
            .profile(&without.id)
            .unwrap()
            .unwrap()
            .reasoning_effort,
        None
    );
}

#[test]
fn profiles_link_a_role_an_account_and_resources() {
    let (_dir, store) = store();
    let (spec, account, kb) = profile_spec(&store);
    let a = store.create_profile(&spec).unwrap();
    let b = store
        .create_profile(&ProfileSpec {
            name: "Reviewer B".into(),
            ..spec.clone()
        })
        .unwrap();
    assert_eq!(a.key, "profile:reviewer-a");
    assert_eq!(a.resources[0].project.as_deref(), Some("me/app"));
    assert_eq!(b.role, a.role);
    assert!(is_in_use(&store.delete_role("code-reviewer").unwrap_err()));
    assert!(is_in_use(&store.delete_account(&account.id).unwrap_err()));
    assert!(is_in_use(&store.delete_resource(&kb.id).unwrap_err()));
    store.delete_profile(&a.id).unwrap();
    store.delete_profile(&b.id).unwrap();
    store.delete_account(&account.id).unwrap();
}

#[test]
fn profiles_need_a_known_role() {
    let (_dir, store) = store();
    let (spec, _, _) = profile_spec(&store);
    let bad = ProfileSpec {
        role: "nope".into(),
        ..spec
    };
    assert!(store.create_profile(&bad).is_err());
}

#[test]
fn accounts_hold_no_secret() {
    let (_dir, store) = store();
    let spec = AccountSpec {
        name: "OpenAI API".into(),
        driver: DriverKind::Codex,
        method: SignInMethod::ApiKey,
    };
    let account = store.create_account(&spec).unwrap();
    let again = store.create_account(&spec).unwrap();
    assert_eq!(
        (account.id.as_str(), again.id.as_str()),
        ("openai-api", "openai-api-2")
    );
    assert_eq!(account.method, SignInMethod::ApiKey);
    let renamed = store.rename_account(&again.id, "OpenAI Work").unwrap();
    assert_eq!(renamed.name, "OpenAI Work");
    let listed = serde_json::to_value(store.accounts().unwrap()).unwrap();
    let mut fields: Vec<&String> = listed[0].as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["created_at", "driver", "id", "method", "name"]);
}
