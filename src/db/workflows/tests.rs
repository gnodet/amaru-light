use super::*;
use crate::{
    ticket::{Goal, Origin},
    workflow::{
        plan::{self, OutcomeKind},
        validate::{Known, validate},
    },
};
use serde_json::json;

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    (dir, store)
}

fn spec(name: &str) -> WorkflowSpec {
    WorkflowSpec {
        name: name.into(),
        description: String::new(),
    }
}

#[test]
fn seeds_the_builtin_workflows_once() {
    let (dir, store) = store();
    let all = store.workflows(None).unwrap();
    assert_eq!(all.len(), 10);
    assert!(all.iter().all(|w| w.builtin));
    let builtins = [
        builtin::DEFAULT_ID,
        builtin::ADOPT_ID,
        builtin::ANALYSIS_ID,
        builtin::REVIEW_ID,
        builtin::BACKPORT_ID,
        builtin::DISCUSS_ID,
        builtin::CONTRIBUTOR_ID,
    ];
    for id in builtins {
        let found = all.iter().find(|w| w.id == id).unwrap();
        assert_eq!((found.published, found.draft), (Some(1), None), "{id}");
    }
    drop(store);
    let again = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    assert_eq!(again.workflows(None).unwrap().len(), 10);
    for id in builtins {
        assert!(again.archive_workflow(id).is_err(), "{id}");
    }
}

/// A build that adds a built-in workflow leaves alone one a person made that
/// already has its id.
#[test]
fn a_persons_workflow_is_never_taken_over() {
    let (dir, store) = store();
    let mine = store.create_workflow("me/app", &spec("Analysis"), &builtin::default_graph());
    assert_ne!(mine.unwrap().id, builtin::ANALYSIS_ID);
    let mine = store.create_workflow("me/app", &spec("Discuss"), &builtin::default_graph());
    assert_ne!(mine.unwrap().id, builtin::DISCUSS_ID);
    let old = as_an_older_build_left_it(&store, builtin::ADOPT_ID);
    let theirs = "UPDATE workflows SET builtin = 0 WHERE id = ?1";
    store
        .with(|c| Ok(c.execute(theirs, [builtin::ADOPT_ID])?))
        .unwrap();
    drop(store);
    let again = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    let kept = again.workflow(builtin::ADOPT_ID).unwrap().unwrap();
    assert_eq!(kept.published, Some(1));
    let version = again.version(builtin::ADOPT_ID, 1).unwrap().unwrap();
    assert_eq!(version.graph, old);
}

/// A database made before the Contributor workflow existed gets it the next
/// time it opens, and keeps its other workflows as they were.
#[test]
fn seeds_a_builtin_workflow_added_later_into_an_existing_database() {
    let (dir, store) = store();
    store
        .with(|c| {
            c.execute(
                "DELETE FROM workflow_versions WHERE workflow_id = ?1",
                [builtin::CONTRIBUTOR_ID],
            )?;
            c.execute(
                "DELETE FROM workflows WHERE id = ?1",
                [builtin::CONTRIBUTOR_ID],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.workflows(None).unwrap().len(), 9);
    drop(store);
    let again = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    let contributor = again.workflow(builtin::CONTRIBUTOR_ID).unwrap().unwrap();
    assert_eq!(contributor.published, Some(1));
    let graph = again
        .version(builtin::CONTRIBUTOR_ID, 1)
        .unwrap()
        .unwrap()
        .graph;
    assert_eq!(graph, builtin::contributor_graph());
}

#[test]
fn migrates_a_database_made_before_workflows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(super::super::SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
             VALUES ('me/a', 1, 'QUEUED', '{}', 'x', 'x')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (ticket_id, at, kind, payload) VALUES (1, 'x', 'CLAIMED', '{}')",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let version: usize = store
        .with(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(version, super::super::migrate::latest());
    let events = store.events(1, 0).unwrap();
    assert_eq!(events[0].run_id, None);
}

#[test]
fn a_published_version_is_frozen_and_edits_go_to_a_new_draft() {
    let (_dir, store) = store();
    let graph = builtin::default_graph();
    let flow = store
        .create_workflow("me/app", &spec("Ship it"), &graph)
        .unwrap();
    assert_eq!(
        (flow.id.as_str(), flow.draft, flow.published),
        ("ship-it", Some(1), None)
    );
    let issues = vec![Issue {
        node: None,
        edge: None,
        message: "broken".into(),
    }];
    store.save_draft(&flow.id, &graph, &issues, "").unwrap();
    assert!(store.publish(&flow.id, 1).is_err());
    store.save_draft(&flow.id, &graph, &[], "first").unwrap();
    let v1 = store.publish(&flow.id, 1).unwrap();
    assert!(v1.published_at.is_some());
    assert!(store.publish(&flow.id, 1).unwrap_err().is::<InUse>());
    let mut changed = graph.clone();
    changed.nodes[0].name = "Build".into();
    let v2 = store.save_draft(&flow.id, &changed, &[], "rename").unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(store.version(&flow.id, 1).unwrap().unwrap().graph, graph);
    let flow = store.workflow(&flow.id).unwrap().unwrap();
    assert_eq!((flow.published, flow.draft), (Some(1), Some(2)));
    assert_eq!(store.versions(&flow.id).unwrap().len(), 2);
}

#[test]
fn lists_a_projects_own_and_shared_workflows() {
    let (_dir, store) = store();
    let graph = builtin::default_graph();
    store
        .create_workflow("me/app", &spec("Mine"), &graph)
        .unwrap();
    store
        .create_workflow("me/other", &spec("Theirs"), &graph)
        .unwrap();
    let names: Vec<_> = store
        .workflows(Some("ME/app"))
        .unwrap()
        .into_iter()
        .map(|w| w.name)
        .collect();
    let builds = ["Fix build", "Report and fix build", "Report build"];
    let (shared, own) = names.split_at(10);
    let first = [
        "Adopt",
        "Analysis",
        "Backport",
        "Contributor",
        "Default",
        "Discuss",
    ];
    assert_eq!(shared[..6], first);
    assert_eq!(shared[6..9], builds);
    assert_eq!(
        (shared[9].as_str(), own),
        ("Review", &["Mine".to_owned()][..])
    );
}

/// A broken build goes by the name of its CI workflow, and runs only a workflow
/// that is for builds.
#[test]
fn assigns_broken_builds_by_the_name_of_their_ci_workflow() {
    let (_dir, store) = store();
    let project = project("");
    let nightly = row(Item::BrokenBuild, "Nightly", builtin::REPORT_BUILD_ID);
    store.assign(&project, &[nightly]).unwrap();
    let runs = |name: &str| {
        let item = (Item::BrokenBuild, &[name.to_owned()][..]);
        let found = store.workflow_for(&project, item, Goal::Implement).unwrap();
        found.map(|(id, _)| id)
    };
    assert_eq!(runs("nightly").as_deref(), Some(builtin::REPORT_BUILD_ID));
    assert_eq!(runs("CI"), None, "the built-in one");
    let refused = |rows: &[Mapping]| format!("{:#}", store.assign(&project, rows).unwrap_err());
    let issue = row(Item::Issue, "", builtin::FIX_BUILD_ID);
    assert!(refused(&[issue]).contains("does not run on an issue"));
    let build = row(Item::BrokenBuild, "", builtin::DEFAULT_ID);
    assert!(refused(&[build]).contains("does not retry or report a build"));
}

fn project(intake: &str) -> ProjectSettings {
    serde_yaml::from_str(&format!("repo: me/app\nagent: claude\n{intake}")).unwrap()
}

fn row(item: Item, label: &str, workflow: &str) -> Mapping {
    Mapping {
        item,
        label: label.into(),
        workflow_id: workflow.into(),
    }
}

/// Publish `graph` as a workflow named `name`.
fn published(store: &Store, name: &str, graph: &Graph) -> String {
    let flow = store.create_workflow("me/app", &spec(name), graph).unwrap();
    store.publish(&flow.id, 1).unwrap();
    flow.id
}

fn picked(store: &Store, project: &ProjectSettings, labels: &[&str], goal: Goal) -> String {
    let item = match goal {
        Goal::Review => Item::PullRequest,
        _ => Item::Issue,
    };
    let labels: Vec<String> = labels.iter().map(|&l| l.to_owned()).collect();
    let found = store.workflow_for(project, (item, &labels), goal).unwrap();
    found.map_or_else(|| "built in".into(), |(id, _)| id)
}

#[test]
fn the_first_row_that_takes_an_item_assigns_its_workflow() {
    let (_dir, store) = store();
    let docs = published(&store, "Docs", &builtin::default_graph());
    let mine = published(&store, "Mine", &builtin::review_graph());
    let rows = [
        // The row for any other label is tried last wherever it stands.
        row(Item::Issue, "", builtin::DEFAULT_ID),
        row(Item::Issue, "docs", &docs),
        row(Item::Issue, "bug", builtin::ANALYSIS_ID),
        row(Item::PullRequest, "docs", &mine),
    ];
    store.set_mappings("me/app", &rows).unwrap();
    let pick = |labels: &[&str], goal| picked(&store, &project(""), labels, goal);
    // The order of the rows decides, not that of the item's labels.
    assert_eq!(pick(&["bug", "Docs"], Goal::Implement), docs);
    assert_eq!(pick(&["bug"], Goal::Implement), builtin::ANALYSIS_ID);
    assert_eq!(pick(&["other"], Goal::Implement), builtin::DEFAULT_ID);
    assert_eq!(pick(&["docs"], Goal::Review), mine);
    assert_eq!(pick(&["bug"], Goal::Review), "built in");
    // A person asked for an analysis, whatever the labels say.
    assert_eq!(pick(&["docs"], Goal::Analyze), "built in");
    assert!(store.archive_workflow(&docs).unwrap_err().is::<InUse>());
}

#[test]
fn refuses_a_row_that_could_not_run() {
    let (_dir, store) = store();
    let graph = builtin::default_graph();
    let draft = store.create_workflow("me/app", &spec("Draft"), &graph);
    let draft = draft.unwrap().id;
    let default = builtin::DEFAULT_ID;
    let refused = |rows: &[Mapping]| {
        let error = store.set_mappings("me/app", rows).unwrap_err();
        error.to_string()
    };
    assert!(refused(&[row(Item::Issue, "a", &draft)]).contains("no published version"));
    assert!(refused(&[row(Item::PullRequest, "a", default)]).contains("does not only review"));
    let review = row(Item::Issue, "a", builtin::REVIEW_ID);
    assert!(refused(&[review]).contains("does not run on an issue"));
    let backport = row(Item::Issue, "a", builtin::BACKPORT_ID);
    assert!(refused(&[backport]).contains("does not run on an issue"));
    assert!(refused(&[row(Item::Backport, "a", default)]).contains("no cherry-pick step"));
    let adopt = row(Item::Issue, "a", builtin::ADOPT_ID);
    assert!(refused(&[adopt]).contains("is not assigned"));
    // Only discussions get the messages a workflow that waits for one needs.
    let discuss = row(Item::Issue, "a", builtin::DISCUSS_ID);
    assert!(refused(&[discuss]).contains("is not assigned"));
    let talks = published(&store, "Talks", &builtin::discuss_graph());
    assert_eq!(store.workflow(&talks).unwrap().unwrap().item, None);
    assert!(refused(&[row(Item::Issue, "a", &talks)]).contains("is not assigned"));
    let twice = [
        row(Item::Issue, "a", default),
        row(Item::Issue, " A ", default),
    ];
    assert!(refused(&twice).contains("two rows are for issues labelled A"));
    assert_eq!(store.mappings(&project("")).unwrap(), []);
}

/// What the intake takes for analysis has a row, until the project saves one.
#[test]
fn the_analysis_label_is_a_row_that_can_change() {
    let (_dir, store) = store();
    let project = project("intake: {analyze_label: look}");
    let bug = row(Item::Issue, "bug", builtin::DEFAULT_ID);
    store
        .set_mappings("me/app", std::slice::from_ref(&bug))
        .unwrap();
    let look = row(Item::Issue, "look", builtin::ANALYSIS_ID);
    assert_eq!(store.mappings(&project).unwrap(), [look, bug.clone()]);
    let labels = ["bug", "look"];
    let analysis = builtin::ANALYSIS_ID;
    assert_eq!(picked(&store, &project, &labels, Goal::Implement), analysis);
    // Saving it unchanged does not keep it once the settings drop the label.
    let shown = store.mappings(&project).unwrap();
    store.assign(&project, &shown).unwrap();
    assert_eq!(store.mappings(&project).unwrap(), shown);
    assert_eq!(store.mappings(&self::project("")).unwrap().len(), 1);
    let own = published(&store, "Own", &builtin::analysis_graph());
    let rows = [bug, row(Item::Issue, "Look", &own)];
    store.set_mappings("me/app", &rows).unwrap();
    assert_eq!(store.mappings(&project).unwrap(), rows);
    assert_eq!(picked(&store, &project, &["look"], Goal::Implement), own);
}

/// A version that could not run on what the workflow is assigned to would
/// leave those items to another one without a word.
#[test]
fn a_new_version_still_suits_the_rows_of_its_workflow() {
    let (_dir, store) = store();
    let mine = published(&store, "Mine", &builtin::review_graph());
    let item = || store.workflow(&mine).unwrap().unwrap().item;
    assert_eq!(item(), Some(Item::PullRequest));
    let rows = [row(Item::PullRequest, "", &mine)];
    store.set_mappings("me/app", &rows).unwrap();
    store
        .save_draft(&mine, &builtin::default_graph(), &[], "")
        .unwrap();
    let refused = store.publish(&mine, 2).unwrap_err();
    assert!(refused.is::<InUse>(), "{refused}");
    assert!(refused.to_string().contains("me/app"), "{refused}");
    store.set_mappings("me/app", &[]).unwrap();
    store.publish(&mine, 2).unwrap();
    assert_eq!(item(), Some(Item::Issue));
    // A version that waits for messages would leave its issues waiting forever.
    store
        .set_mappings("me/app", &[row(Item::Issue, "", &mine)])
        .unwrap();
    store
        .save_draft(&mine, &builtin::discuss_graph(), &[], "")
        .unwrap();
    let refused = store.publish(&mine, 3).unwrap_err();
    assert!(refused.is::<InUse>(), "{refused}");
    assert!(
        refused.to_string().contains("waits for messages"),
        "{refused}"
    );
}

fn running(store: &Store) -> (i64, Run) {
    let ticket = store
        .claim("me/app", 3, "Fix", Origin::Manual)
        .unwrap()
        .unwrap();
    let graph = builtin::default_graph();
    assert!(validate(&graph, &Known::agents(&|_| true)).is_empty());
    let run = store
        .start_run(
            ticket.id,
            builtin::DEFAULT_ID,
            1,
            &plan::start_at(&graph, &graph.start),
        )
        .unwrap();
    (ticket.id, run)
}

#[test]
fn a_ticket_has_one_active_run() {
    let (_dir, store) = store();
    let (ticket, run) = running(&store);
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!((run.title.as_str(), run.number), ("Fix", 3));
    let again = store.start_run(ticket, builtin::DEFAULT_ID, 1, &Advance::default());
    assert!(again.unwrap_err().is::<InUse>());
    assert_eq!(store.active_run(ticket).unwrap().unwrap().id, run.id);
    let steps = store.steps(run.id).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(
        (steps[0].node.as_str(), steps[0].status),
        ("plan", StepStatus::Pending)
    );
}

#[test]
fn a_step_settles_once() {
    let (_dir, store) = store();
    let (_, run) = running(&store);
    let first = store.steps(run.id).unwrap().remove(0);
    assert!(store.begin_step(first.id, Some("claude")).unwrap());
    assert!(!store.begin_step(first.id, None).unwrap());
    let outcome = Outcome::of(OutcomeKind::Completed);
    let mut ended = first.plan();
    ended.status = StepStatus::Done;
    ended.outcome = Some(outcome.clone());
    let graph = builtin::default_graph();
    let next = plan::advance(&graph, &[ended.clone()], &ended);
    let finish = Finish {
        step: first.id,
        expected: StepStatus::Running,
        status: StepStatus::Done,
        outcome: &outcome,
    };
    assert!(store.finish_step(run.id, &finish, &next).unwrap());
    assert!(!store.finish_step(run.id, &finish, &next).unwrap());
    let steps = store.steps(run.id).unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].agent.as_deref(), Some("claude"));
    assert_eq!(steps[1].from_step, Some(first.id));
}

#[test]
fn cancelling_a_run_closes_its_steps_and_interventions() {
    let (_dir, store) = store();
    let (ticket, run) = running(&store);
    let step = store.steps(run.id).unwrap()[0].id;
    let asked = store
        .open_intervention(
            run.id,
            step,
            InterventionKind::Question,
            &json!({"questions": ["Which API?"]}),
        )
        .unwrap();
    let open = store.interventions(Some("me/app"), None, true).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].ticket_id, ticket);
    store.cancel_run(run.id, "the operator cancelled").unwrap();
    let run = store.run(run.id).unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);
    assert!(run.finished_at.is_some());
    assert_eq!(
        store.steps(run.id).unwrap()[0].status,
        StepStatus::Cancelled
    );
    let i = store.intervention(asked).unwrap().unwrap();
    assert_eq!(i.status, InterventionStatus::Cancelled);
    assert!(
        !store
            .answer_intervention(asked, &json!("REST"), "web")
            .unwrap()
    );
    assert!(store.active_run(ticket).unwrap().is_none());
}

#[test]
fn answers_an_intervention_once_and_requeues_running_steps() {
    let (_dir, store) = store();
    let (_, run) = running(&store);
    let step = store.steps(run.id).unwrap()[0].id;
    let asked = store
        .open_intervention(
            run.id,
            step,
            InterventionKind::Approval,
            &json!({"prompt": "Ship?"}),
        )
        .unwrap();
    assert!(
        store
            .answer_intervention(asked, &json!({"approved": true}), "web")
            .unwrap()
    );
    assert!(
        !store
            .answer_intervention(asked, &json!({"approved": false}), "web")
            .unwrap()
    );
    store.begin_step(step, None).unwrap();
    assert_eq!(store.requeue_running(run.id).unwrap(), vec![step]);
    assert_eq!(
        store.step(step).unwrap().unwrap().status,
        StepStatus::Pending
    );
}

#[test]
fn keeps_run_events_and_lists_runs() {
    let (_dir, store) = store();
    let (ticket, run) = running(&store);
    let step = store.steps(run.id).unwrap()[0].id;
    store
        .run_event(ticket, (run.id, Some(step)), "STEP_STARTED", &json!({}))
        .unwrap();
    let events = store.events_where(ticket, 0, Some(run.id)).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].step_id, Some(step));
    let (runs, total) = store
        .runs(&RunQuery {
            repo: Some("me/app".into()),
            active: Some(true),
            limit: 10,
            ..RunQuery::default()
        })
        .unwrap();
    assert_eq!((runs.len(), total), (1, 1));
}

/// Put a built-in workflow back to what an older build seeded.
fn as_an_older_build_left_it(store: &Store, id: &str) -> Graph {
    let mut old = store.version(id, 1).unwrap().unwrap().graph;
    old.nodes[0].name = "Older".into();
    store
        .with(|c| {
            c.execute(
                "UPDATE workflow_versions SET graph = ?2 WHERE workflow_id = ?1 AND version = 1",
                params![id, json(&old)?],
            )?;
            Ok(())
        })
        .unwrap();
    old
}

#[test]
fn a_new_build_publishes_a_new_version_of_a_changed_builtin_workflow() {
    let (dir, store) = store();
    let old = as_an_older_build_left_it(&store, builtin::DEFAULT_ID);
    let copy = store
        .create_workflow("me/app", &spec("Copy"), &old)
        .unwrap();
    drop(store);
    let path = dir.path().join("state/amaru.db");
    // The second start finds its own version and adds nothing.
    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        let all = store.workflows(None).unwrap();
        let default = all.iter().find(|w| w.id == builtin::DEFAULT_ID).unwrap();
        assert_eq!((default.published, default.draft), (Some(2), None));
        let adopt = all.iter().find(|w| w.id == builtin::ADOPT_ID).unwrap();
        assert_eq!(adopt.published, Some(1));
        let graph = |id: &str, v| store.version(id, v).unwrap().unwrap().graph;
        assert_eq!(graph(builtin::DEFAULT_ID, 2), builtin::default_graph());
        // A run on version 1 and a copy of it keep the old graph.
        assert_eq!(graph(builtin::DEFAULT_ID, 1), old);
        assert_eq!(graph(&copy.id, 1), old);
    }
}

/// The draft is not what runs: a published graph that is up to date needs no
/// new version, and one that is not gets it above the draft.
#[test]
fn a_draft_of_a_builtin_workflow_does_not_decide_its_next_version() {
    let (dir, store) = store();
    let id = builtin::DEFAULT_ID;
    let mut edited = builtin::default_graph();
    edited.nodes[0].name = "Edited".into();
    store.save_draft(id, &edited, &[], "").unwrap();
    drop(store);
    let path = dir.path().join("state/amaru.db");
    let store = Store::open(&path).unwrap();
    assert_eq!(store.versions(id).unwrap().len(), 2, "nothing to publish");
    as_an_older_build_left_it(&store, id);
    drop(store);
    let store = Store::open(&path).unwrap();
    let newest = store.versions(id).unwrap().remove(0);
    assert_eq!(newest.version, 3);
    assert!(newest.published_at.is_some());
    assert_eq!(newest.graph, builtin::default_graph());
}
