use super::*;
use crate::{
    testing::{plugin_file, plugin_manifest, plugin_step},
    workflow::{builtin::default_graph, model::NodeKind, records::WorkflowSpec},
};
use serde_json::json;

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
    (dir, store)
}

fn add(store: &Store, version: &str) -> Plugin {
    let file = plugin_file(version);
    store
        .add_plugin(&Manifest::read(&file).unwrap(), &file, "")
        .unwrap()
}

fn approval() -> Approval {
    serde_json::from_value(json!({
        "hosts": {"api": "https://api.example.com"}, "secrets": {"TOKEN": "CHAT_TOKEN"}
    }))
    .unwrap()
}

fn is_in_use(e: &anyhow::Error) -> bool {
    e.downcast_ref::<InUse>().is_some()
}

#[test]
fn keeps_a_version_as_it_was_installed() {
    let (_dir, store) = store();
    let plugin = add(&store, "1.0.0");
    assert!(plugin.enabled);
    let v = &plugin.versions[0];
    assert_eq!(v.approval, None);
    let file = store.plugin_file("say", &v.digest).unwrap();
    assert_eq!((v.size, &file), (file.len() as u64, &plugin_file("1.0.0")));
    // The same file again is no other plugin, and another one is no 1.0.0.
    assert_eq!(add(&store, "1.0.0").versions.len(), 1);
    let manifest = Manifest::read(&file).unwrap();
    let error = store.add_plugin(&manifest, b"other", "").unwrap_err();
    assert!(is_in_use(&error), "{error:#}");
    store
        .with(|c| Ok(c.execute("UPDATE plugin_versions SET file = x'00'", [])?))
        .unwrap();
    assert!(store.plugin_file("say", &v.digest).is_err());
}

#[test]
fn a_new_version_that_asks_for_the_same_needs_no_new_approval() {
    let (_dir, store) = store();
    add(&store, "1.0.0");
    store.approve_plugin("say", "1.0.0", &approval()).unwrap();
    let next = add(&store, "1.1.0");
    assert_eq!(next.versions[0].version, "1.1.0");
    assert_eq!(next.versions[0].approval, Some(approval()));
    let mut more = plugin_manifest("2.0.0");
    more["hosts"] = json!([{"name": "api"}, {"name": "other"}]);
    let more = serde_json::from_value(more).unwrap();
    let plugin = store.add_plugin(&more, b"file", "").unwrap();
    assert_eq!(plugin.versions[0].approval, None);
    let mut nothing = plugin_manifest("3.0.0");
    nothing["hosts"] = json!([]);
    nothing["secrets"] = json!([]);
    let nothing = serde_json::from_value(nothing).unwrap();
    let plugin = store.add_plugin(&nothing, b"file", "").unwrap();
    assert_eq!(plugin.versions[0].approval, Some(Approval::default()));
}

/// Publish a workflow whose second step is version 1.0.0 of the plugin.
fn use_it(store: &Store) -> String {
    let mut graph = default_graph();
    graph.nodes[1].kind = NodeKind::Plugin(Box::new(plugin_step("sha256:1")));
    let spec = WorkflowSpec {
        name: "Tell".into(),
        description: String::new(),
    };
    let flow = store.create_workflow("", &spec, &graph).unwrap();
    store.publish(&flow.id, 1).unwrap();
    flow.id
}

#[test]
fn removes_only_what_no_workflow_runs() {
    let (_dir, store) = store();
    add(&store, "1.0.0");
    add(&store, "1.1.0");
    let flow = use_it(&store);
    assert_eq!(store.plugin_users("say", None).unwrap(), ["Tell"]);
    assert!(is_in_use(&store.remove_plugin("say").unwrap_err()));
    assert!(is_in_use(
        &store.remove_plugin_version("say", "1.0.0").unwrap_err()
    ));
    store.remove_plugin_version("say", "1.1.0").unwrap();
    store.archive_workflow(&flow).unwrap();
    store.remove_plugin_version("say", "1.0.0").unwrap();
    // The last version was the plugin.
    assert_eq!(store.plugins().unwrap(), []);
    add(&store, "1.0.0");
    store.remove_plugin("say").unwrap();
    assert!(store.remove_plugin("say").is_err());
}

#[test]
fn turns_a_plugin_off() {
    let (_dir, store) = store();
    add(&store, "1.0.0");
    store.enable_plugin("say", false).unwrap();
    assert!(!store.plugin("say").unwrap().unwrap().enabled);
    // Another version does not turn it on again.
    assert!(!add(&store, "1.1.0").enabled);
    assert!(store.enable_plugin("other", true).is_err());
}

#[test]
fn a_database_of_an_older_build_gets_the_tables() {
    let (dir, store) = store();
    let back = "ALTER TABLE projects DROP COLUMN promote; DROP INDEX events_moves; DROP TABLE marketplaces; DROP TABLE plugin_versions; DROP TABLE plugins; PRAGMA user_version = 21;";
    store.with(|c| Ok(c.execute_batch(back)?)).unwrap();
    drop(store);
    let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
    assert_eq!(add(&store, "1.0.0").versions.len(), 1);
}

#[test]
fn an_approval_is_not_for_a_file_from_elsewhere() {
    let (_dir, store) = store();
    let from = |version: &str, source: &str| {
        let file = plugin_file(version);
        let manifest = Manifest::read(&file).unwrap();
        let plugin = store.add_plugin(&manifest, &file, source).unwrap();
        plugin.versions[0].approval.clone()
    };
    from("1.0.0", "acme/plugins");
    store.approve_plugin("say", "1.0.0", &approval()).unwrap();
    assert_eq!(from("1.1.0", "mallory/plugins"), None);
    assert_eq!(from("1.2.0", ""), None);
    assert_eq!(from("1.3.0", "Acme/plugins"), Some(approval()));
}

#[test]
fn a_plugin_of_an_older_build_came_from_a_file() {
    let (dir, store) = store();
    add(&store, "1.0.0");
    let back = "ALTER TABLE projects DROP COLUMN promote; DROP INDEX events_moves; DROP TABLE marketplaces;
                ALTER TABLE plugin_versions DROP COLUMN source;
                PRAGMA user_version = 22;";
    store.with(|c| Ok(c.execute_batch(back)?)).unwrap();
    drop(store);
    let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
    assert_eq!(store.plugins().unwrap()[0].versions[0].source, "");
    assert_eq!(store.marketplaces().unwrap().len(), 1);
}
