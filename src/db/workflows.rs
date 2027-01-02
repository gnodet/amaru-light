//! Workflows, their versions, project assignments, runs, steps and
//! interventions: see `crate::workflow`.

use super::{Store, now};
use crate::{
    agents::{InUse, slug},
    settings::ProjectSettings,
    ticket::Goal,
    workflow::{
        builtin,
        model::Graph,
        plan::{Advance, NewStep, Outcome, RunStatus, StepStatus},
        records::{
            Intervention, InterventionKind, InterventionStatus, Item, Mapping, Run, StepRun,
            Version, Workflow, WorkflowSpec,
        },
        validate::Issue,
    },
};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

fn json<T: Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

fn parse<T: DeserializeOwned>(text: &str, what: &str) -> Result<T> {
    serde_json::from_str(text).with_context(|| format!("corrupt {what}"))
}

pub(super) fn name<T: Serialize>(value: T) -> Result<String> {
    match serde_json::to_value(value)? {
        Value::String(s) => Ok(s),
        other => Err(anyhow!("not a name: {other}")),
    }
}

pub(super) fn from_name<T: DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_value(Value::String(text.to_owned()))
        .with_context(|| format!("corrupt value {text}"))
}

/// `base`, or `base-2`, `base-3`... whichever workflow id is free.
fn free_id(c: &Connection, base: &str) -> Result<String> {
    for n in 1..1000 {
        let id = if n == 1 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        };
        let taken: Option<i64> = c
            .query_row("SELECT 1 FROM workflows WHERE id = ?1", [&id], |r| r.get(0))
            .optional()?;
        if taken.is_none() {
            return Ok(id);
        }
    }
    bail!("no free id for {base}")
}

const WORKFLOW: &str = "SELECT w.id, w.repo, w.name, w.description, w.builtin, w.archived,
       (SELECT MAX(version) FROM workflow_versions v
         WHERE v.workflow_id = w.id AND v.published_at IS NOT NULL),
       (SELECT MAX(version) FROM workflow_versions v
         WHERE v.workflow_id = w.id AND v.published_at IS NULL),
       (SELECT graph FROM workflow_versions v
         WHERE v.workflow_id = w.id AND v.published_at IS NOT NULL
         ORDER BY version DESC LIMIT 1),
       w.created_at, w.updated_at
  FROM workflows w";

fn workflow_row(r: &Row<'_>) -> rusqlite::Result<Workflow> {
    let graph: Option<String> = r.get(8)?;
    // A graph this build cannot read is another build's: nothing runs it here.
    let graph = graph.and_then(|g| serde_json::from_str::<Graph>(&g).ok());
    let id: String = r.get(0)?;
    // It works on a branch that exists already, which an issue has none of.
    let adopts = id == builtin::ADOPT_ID && r.get(4)?;
    // One that waits for messages runs on discussions, which are not assigned.
    let graph = graph.filter(|g| !g.discusses());
    Ok(Workflow {
        id,
        repo: r.get(1)?,
        name: r.get(2)?,
        description: r.get(3)?,
        builtin: r.get(4)?,
        archived: r.get(5)?,
        published: r.get(6)?,
        item: graph.as_ref().filter(|_| !adopts).map(Item::run_by),
        draft: r.get(7)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

const VERSION: &str = "SELECT workflow_id, version, graph, issues, note, created_at, updated_at,
       published_at FROM workflow_versions";

type VersionRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
);

fn version_row(r: &Row<'_>) -> rusqlite::Result<VersionRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
    ))
}

fn version_of(row: VersionRow) -> Result<Version> {
    let (workflow_id, version, graph, issues, note, created_at, updated_at, published_at) = row;
    Ok(Version {
        workflow_id,
        version,
        graph: parse(&graph, "workflow graph")?,
        issues: parse(&issues, "workflow issues")?,
        note,
        created_at,
        updated_at,
        published_at,
    })
}

struct Seed {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    graph: Graph,
}

/// Add a built-in workflow, or publish a new version of it when this build's
/// graph differs from the newest published one. Runs keep the version they
/// started with. A workflow a person made that already has the id stays theirs.
fn seed_one(c: &Connection, s: &Seed, at: &str) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO workflows (id, repo, name, description, builtin,
         created_at, updated_at) VALUES (?1, '', ?2, ?3, 1, ?4, ?4)",
        params![s.id, s.name, s.description, at],
    )?;
    let (ours, published): (bool, Option<String>) = c.query_row(
        "SELECT w.builtin, (SELECT graph FROM workflow_versions
             WHERE workflow_id = w.id AND published_at IS NOT NULL
             ORDER BY version DESC LIMIT 1)
         FROM workflows w WHERE w.id = ?1",
        [s.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // A graph this build cannot read is another build's: it needs its own.
    let current = |graph: &str| serde_json::from_str::<Graph>(graph).is_ok_and(|g| g == s.graph);
    if !ours || published.as_deref().is_some_and(current) {
        return Ok(());
    }
    // Above a draft too, so that this version is the one that runs.
    c.execute(
        "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
         created_at, updated_at, published_at)
         VALUES (?1, (SELECT COALESCE(MAX(version), 0) + 1 FROM workflow_versions
                 WHERE workflow_id = ?1), ?2, '[]', 'Built in', ?3, ?3, ?3)",
        params![s.id, json(&s.graph)?, at],
    )?;
    Ok(())
}

const fn seed(
    (id, name, description): (&'static str, &'static str, &'static str),
    graph: Graph,
) -> Seed {
    Seed {
        id,
        name,
        description,
        graph,
    }
}

/// The built-in workflows of this build.
fn seeds() -> [Seed; 10] {
    use builtin::{
        ADOPT, ANALYSIS, BACKPORT, CONTRIBUTOR, DEFAULT, DISCUSS, FIX_BUILD, REPORT_AND_FIX_BUILD,
        REPORT_BUILD, REVIEW,
    };
    [
        seed(DEFAULT, builtin::default_graph()),
        seed(ADOPT, builtin::adopt_graph()),
        seed(ANALYSIS, builtin::analysis_graph()),
        seed(REVIEW, builtin::review_graph()),
        seed(BACKPORT, builtin::backport_graph()),
        seed(FIX_BUILD, builtin::fix_build_graph()),
        seed(REPORT_BUILD, builtin::report_build_graph()),
        seed(REPORT_AND_FIX_BUILD, builtin::report_and_fix_build_graph()),
        seed(DISCUSS, builtin::discuss_graph()),
        seed(CONTRIBUTOR, builtin::contributor_graph()),
    ]
}

// Definitions and versions.
impl Store {
    /// Add the built-in workflows, and bring those of an older build up to date.
    pub(super) fn seed_workflows(&self) -> Result<()> {
        self.with(|c| {
            let at = now();
            for s in &seeds() {
                seed_one(c, s, &at)?;
            }
            Ok(())
        })
    }

    /// Workflows a project may use, its own and the shared ones; every
    /// workflow when `repo` is `None`.
    pub fn workflows(&self, repo: Option<&str>) -> Result<Vec<Workflow>> {
        self.with(|c| {
            let sql = format!(
                "{WORKFLOW} WHERE ?1 IS NULL OR w.repo = '' OR w.repo = ?1 COLLATE NOCASE
                 ORDER BY w.builtin DESC, w.name"
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([repo], workflow_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn workflow(&self, id: &str) -> Result<Option<Workflow>> {
        self.with(|c| {
            let sql = format!("{WORKFLOW} WHERE w.id = ?1");
            Ok(c.query_row(&sql, [id], workflow_row).optional()?)
        })
    }

    /// A new workflow for a project, with a first draft.
    pub fn create_workflow(
        &self,
        repo: &str,
        spec: &WorkflowSpec,
        graph: &Graph,
    ) -> Result<Workflow> {
        let id = self.write(|tx| {
            let id = free_id(tx, &slug(&spec.name))?;
            let at = now();
            tx.execute(
                "INSERT INTO workflows (id, repo, name, description, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![id, repo, spec.name, spec.description, at],
            )?;
            tx.execute(
                "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
                 created_at, updated_at) VALUES (?1, 1, ?2, '[]', '', ?3, ?3)",
                params![id, json(graph)?, at],
            )?;
            Ok(id)
        })?;
        self.workflow(&id)?.context("the workflow was not saved")
    }

    pub fn update_workflow(&self, id: &str, spec: &WorkflowSpec) -> Result<Workflow> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE workflows SET name = ?2, description = ?3, updated_at = ?4 WHERE id = ?1",
                params![id, spec.name, spec.description, now()],
            )?;
            if changed == 0 {
                bail!("no workflow {id}");
            }
            Ok(())
        })?;
        self.workflow(id)?.context("the workflow was not saved")
    }

    /// Archive a workflow no project assigns; its runs stay.
    pub fn archive_workflow(&self, id: &str) -> Result<()> {
        let flow = self
            .workflow(id)?
            .with_context(|| format!("no workflow {id}"))?;
        if flow.builtin {
            bail!(InUse(format!("{} is built in: copy it instead", flow.name)));
        }
        self.with(|c| {
            let users: Vec<String> = {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT repo FROM project_workflows WHERE workflow_id = ?1",
                )?;
                let rows = stmt.query_map([id], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            if !users.is_empty() {
                bail!(InUse(format!(
                    "projects use this workflow: {}",
                    users.join(", ")
                )));
            }
            c.execute(
                "UPDATE workflows SET archived = 1, updated_at = ?2 WHERE id = ?1",
                params![id, now()],
            )?;
            Ok(())
        })
    }

    pub fn versions(&self, id: &str) -> Result<Vec<Version>> {
        let rows = self.with(|c| {
            let sql = format!("{VERSION} WHERE workflow_id = ?1 ORDER BY version DESC");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([id], version_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        rows.into_iter().map(version_of).collect()
    }

    pub fn version(&self, id: &str, version: i64) -> Result<Option<Version>> {
        let row = self.with(|c| {
            let sql = format!("{VERSION} WHERE workflow_id = ?1 AND version = ?2");
            Ok(c.query_row(&sql, params![id, version], version_row)
                .optional()?)
        })?;
        row.map(version_of).transpose()
    }

    /// Save the graph as the workflow's draft, starting a new version when
    /// every version is published.
    pub fn save_draft(
        &self,
        id: &str,
        graph: &Graph,
        issues: &[Issue],
        note: &str,
    ) -> Result<Version> {
        let draft = Draft {
            graph,
            issues,
            note,
        };
        let version = self.write(|tx| {
            let version = match draft_version(tx, id)? {
                Some(v) => update_draft(tx, id, v, &draft)?,
                None => new_version(tx, id, &draft)?,
            };
            tx.execute(
                "UPDATE workflows SET updated_at = ?2 WHERE id = ?1",
                params![id, now()],
            )?;
            Ok(version)
        })?;
        self.version(id, version)?
            .context("the draft was not saved")
    }

    /// Freeze a draft so runs can use it.
    pub fn publish(&self, id: &str, version: i64) -> Result<Version> {
        let draft = self
            .version(id, version)?
            .with_context(|| format!("no version {version} of {id}"))?;
        if draft.published_at.is_some() {
            bail!(InUse(format!("version {version} is already published")));
        }
        if !draft.issues.is_empty() {
            bail!("fix the problems of version {version} before publishing it");
        }
        self.keeps_its_items(id, &draft.graph)?;
        self.with(|c| {
            c.execute(
                "UPDATE workflow_versions SET published_at = ?3
                 WHERE workflow_id = ?1 AND version = ?2 AND published_at IS NULL",
                params![id, version, now()],
            )?;
            Ok(())
        })?;
        self.version(id, version)?
            .context("the version was not saved")
    }
}

/// What a draft holds.
struct Draft<'a> {
    graph: &'a Graph,
    issues: &'a [Issue],
    note: &'a str,
}

fn draft_version(c: &Connection, id: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT version FROM workflow_versions WHERE workflow_id = ?1 AND published_at IS NULL",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}

fn update_draft(c: &Connection, id: &str, version: i64, d: &Draft<'_>) -> Result<i64> {
    c.execute(
        "UPDATE workflow_versions SET graph = ?3, issues = ?4, note = ?5, updated_at = ?6
         WHERE workflow_id = ?1 AND version = ?2 AND published_at IS NULL",
        params![id, version, json(d.graph)?, json(&d.issues)?, d.note, now()],
    )?;
    Ok(version)
}

fn new_version(c: &Connection, id: &str, d: &Draft<'_>) -> Result<i64> {
    let last: Option<i64> = c.query_row(
        "SELECT MAX(version) FROM workflow_versions WHERE workflow_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    let Some(last) = last else {
        bail!("no workflow {id}");
    };
    let at = now();
    c.execute(
        "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
         created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, last + 1, json(d.graph)?, json(&d.issues)?, d.note, at],
    )?;
    Ok(last + 1)
}

// Which workflow runs what: a project's assignment.
impl Store {
    /// The rows a project saved, in the order they are tried in, each with
    /// whether it comes from a label mapping of an older build.
    fn saved_rows(&self, repo: &str) -> Result<Vec<(Mapping, bool)>> {
        let rows = self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT item, label, workflow_id, converted FROM project_workflows
                 WHERE repo = ?1 ORDER BY label = '', position",
            )?;
            let rows =
                stmt.query_map([repo], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String, String, bool)>>>()?)
        })?;
        let mapping = |(item, label, workflow_id, converted): (String, String, String, bool)| {
            let row = Mapping {
                item: from_name(&item)?,
                label,
                workflow_id,
            };
            Ok((row, converted))
        };
        rows.into_iter().map(mapping).collect()
    }

    /// The project's assignment: the rows it saved, after the one that its
    /// `intake.analyze_label` stands for unless it saved that one too. An item
    /// that no row takes runs the built-in workflow of its goal.
    pub fn mappings(&self, project: &ProjectSettings) -> Result<Vec<Mapping>> {
        let analysis = analysis_row(project);
        let mut rows = Vec::new();
        for (row, converted) in self.saved_rows(&project.repo)? {
            let asks = analysis
                .as_ref()
                .is_some_and(|a| row.is_for(a.item, &a.label));
            // An older build passed over a mapping of this label to a workflow
            // that does more, and analyzed: it writes no code until a person
            // saves that row.
            if asks && converted && !self.only_analyzes(&row.workflow_id)? {
                continue;
            }
            rows.push(row);
        }
        if let Some(a) = analysis
            && !rows.iter().any(|m| m.is_for(a.item, &a.label))
        {
            rows.insert(0, a);
        }
        Ok(rows)
    }

    fn only_analyzes(&self, workflow: &str) -> Result<bool> {
        let graph = self.published_graph(workflow)?;
        Ok(graph.is_some_and(|g| g.only_analyzes()))
    }

    /// Make these rows the project's assignment. The one that its settings stand
    /// for is not kept where it would be anyway, so that it goes when they change.
    pub fn assign(&self, project: &ProjectSettings, rows: &[Mapping]) -> Result<()> {
        let first = rows.iter().position(|m| m.item == Item::Issue);
        let implied = first.filter(|&i| rows.get(i) == analysis_row(project).as_ref());
        let kept = rows.iter().enumerate().filter(|(i, _)| Some(*i) != implied);
        let kept: Vec<Mapping> = kept.map(|(_, m)| m.clone()).collect();
        self.set_mappings(&project.repo, &kept)
    }

    /// Make exactly these rows the ones the project saved.
    pub fn set_mappings(&self, repo: &str, mappings: &[Mapping]) -> Result<()> {
        let mut rows: Vec<Mapping> = Vec::new();
        for m in mappings {
            let row = Mapping {
                label: m.label.trim().to_owned(),
                ..m.clone()
            };
            if rows.iter().any(|r| r.is_for(row.item, &row.label)) {
                bail!("two rows are for {}", taken_by(&row));
            }
            self.can_run(&row)?;
            rows.push(row);
        }
        self.write(|tx| {
            tx.execute("DELETE FROM project_workflows WHERE repo = ?1", [repo])?;
            for (position, m) in rows.iter().enumerate() {
                tx.execute(
                    "INSERT INTO project_workflows (repo, item, label, position, workflow_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![repo, name(m.item)?, m.label, position, m.workflow_id],
                )?;
            }
            Ok(())
        })
    }

    /// Refuse a row whose workflow cannot run on its items.
    fn can_run(&self, row: &Mapping) -> Result<()> {
        let flow = self
            .workflow(&row.workflow_id)?
            .with_context(|| format!("no workflow {}", row.workflow_id))?;
        if flow.published.is_none() || flow.archived {
            bail!("{} has no published version", flow.name);
        }
        match flow.item {
            Some(item) if item == row.item => Ok(()),
            Some(_) => bail!("{} {}", flow.name, row.item.unsuited()),
            None => bail!(
                "{} runs only on the pull requests that Amaru adopts or on discussions, and is not assigned",
                flow.name
            ),
        }
    }

    /// Refuse a graph that could not run on the items that projects assign to
    /// workflow `id`.
    fn keeps_its_items(&self, id: &str, graph: &Graph) -> Result<()> {
        let rows = self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT item, repo FROM project_workflows WHERE workflow_id = ?1",
            )?;
            let rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })?;
        for (item, repo) in rows {
            let item: Item = from_name(&item)?;
            if graph.discusses() {
                bail!(InUse(format!(
                    "{repo} assigns this workflow, and this version waits for messages, \
                     which only discussions get: assign another one first"
                )));
            }
            if item != Item::run_by(graph) {
                bail!(InUse(format!(
                    "{repo} assigns this workflow, and this version {}: assign another one first",
                    item.unsuited()
                )));
            }
        }
        Ok(())
    }

    /// The workflow that the project assigns to an `item` with these labels, with
    /// its newest published graph: that of the first row that takes it. A ticket
    /// claimed for analysis passes over those that do more than analyze. `None`
    /// means the built-in one for that goal.
    pub fn workflow_for(
        &self,
        project: &ProjectSettings,
        (item, labels): (Item, &[String]),
        goal: Goal,
    ) -> Result<Option<(String, Graph)>> {
        for row in self.mappings(project)? {
            if row.matches(item, labels)
                && let Some(graph) = self.published_graph(&row.workflow_id)?
                && Item::run_by(&graph) == item
                && fits(goal, &graph)
            {
                return Ok(Some((row.workflow_id, graph)));
            }
        }
        Ok(None)
    }

    fn published_graph(&self, id: &str) -> Result<Option<Graph>> {
        let Some(version) = self.workflow(id)?.and_then(|w| w.published) else {
            return Ok(None);
        };
        Ok(self.version(id, version)?.map(|v| v.graph))
    }
}

/// The row that the project's `intake.analyze_label` stands for.
fn analysis_row(project: &ProjectSettings) -> Option<Mapping> {
    let label = project.intake.analyze_label.as_deref()?.trim();
    (!label.is_empty()).then(|| Mapping {
        item: Item::Issue,
        label: label.to_owned(),
        workflow_id: builtin::ANALYSIS_ID.to_owned(),
    })
}

/// What a row is for, as a message says it.
fn taken_by(row: &Mapping) -> String {
    let items = match row.item {
        Item::Issue => "issues",
        Item::PullRequest => "pull requests",
        Item::Backport => "backports",
        Item::BrokenBuild if row.label.is_empty() => return "any other broken build".into(),
        Item::BrokenBuild => return format!("broken builds of {}", row.label),
    };
    if row.label.is_empty() {
        format!("{items} with any other label")
    } else {
        format!("{items} labelled {}", row.label)
    }
}

/// Whether a ticket with this goal may run the workflow that suits its item. An issue that is not
/// claimed for analysis may still take one that only analyzes, which makes it an
/// analysis ticket.
fn fits(goal: Goal, graph: &Graph) -> bool {
    match goal {
        Goal::Implement => true,
        Goal::Analyze => graph.only_analyzes(),
        Goal::Review => graph.only_reviews(),
        Goal::Backport => graph.backports(),
    }
}

const RUN: &str = "SELECT r.id, r.ticket_id, t.repo, t.number, json_extract(t.data, '$.title'),
       r.workflow_id, w.name, r.version, r.status, r.error, r.started_at, r.updated_at,
       r.finished_at,
       (SELECT s.node_id FROM step_runs s WHERE s.run_id = r.id ORDER BY s.id DESC LIMIT 1),
       EXISTS (SELECT 1 FROM interventions i WHERE i.run_id = r.id AND i.status = 'open'),
       json_extract(t.data, '$.kind'), json_extract(t.data, '$.key'),
       json_extract(t.data, '$.data.build.issue')
  FROM workflow_runs r JOIN tickets t ON t.id = r.ticket_id JOIN workflows w ON w.id = r.workflow_id";

type RunRow = (Run, String, super::page::ItemRow);

fn run_row(r: &Row<'_>) -> rusqlite::Result<RunRow> {
    Ok((
        Run {
            id: r.get(0)?,
            ticket_id: r.get(1)?,
            repo: r.get(2)?,
            number: r.get(3)?,
            reference: String::new(),
            title: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            workflow_id: r.get(5)?,
            workflow_name: r.get(6)?,
            version: r.get(7)?,
            status: RunStatus::Running,
            error: r.get(9)?,
            started_at: r.get(10)?,
            updated_at: r.get(11)?,
            finished_at: r.get(12)?,
            current: r.get(13)?,
            waiting: r.get(14)?,
        },
        r.get(8)?,
        (r.get(15)?, r.get(16)?, r.get(17)?),
    ))
}

fn run_of((mut run, status, item): RunRow) -> Result<Run> {
    run.status = from_name(&status)?;
    run.reference = super::page::reference(&run.repo, run.number, item);
    Ok(run)
}

/// Which runs to list.
#[derive(Clone, Debug, Default)]
pub struct RunQuery {
    pub repo: Option<String>,
    pub workflow: Option<String>,
    pub ticket: Option<i64>,
    pub active: Option<bool>,
    /// Only runs with an open request for a person.
    pub waiting: bool,
    pub limit: i64,
    pub offset: i64,
}

/// A run to start, and the version the ticket's row must still be at.
struct NewRun<'a> {
    ticket: i64,
    at_version: Option<i64>,
    workflow: &'a str,
    version: i64,
}

/// Refuse a run for a ticket that has an active one, or whose row moved
/// past `at_version`.
fn can_start_run(tx: &Connection, new: &NewRun<'_>) -> Result<()> {
    let active: Option<i64> = tx
        .query_row(
            "SELECT id FROM workflow_runs WHERE ticket_id = ?1
             AND status IN ('running', 'suspended')",
            [new.ticket],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(active) = active {
        bail!(InUse(format!("the ticket is already in run {active}")));
    }
    let Some(expected) = new.at_version else {
        return Ok(());
    };
    let stored: Option<i64> = tx
        .query_row(
            "SELECT version FROM tickets WHERE id = ?1",
            [new.ticket],
            |r| r.get(0),
        )
        .optional()?;
    if stored != Some(expected) {
        return Err(super::Conflict { id: new.ticket }.into());
    }
    Ok(())
}

// Runs.
impl Store {
    /// Start a run of a published version on a ticket, with its first
    /// steps. Fails when the ticket already has an active run.
    pub fn start_run(
        &self,
        ticket: i64,
        workflow: &str,
        version: i64,
        first: &Advance,
    ) -> Result<Run> {
        let new = NewRun {
            ticket,
            at_version: None,
            workflow,
            version,
        };
        self.insert_run(&new, first)
    }

    /// Start a run as [`Store::start_run`] does, only while the ticket's row
    /// is still at the version `ticket` was read at: a ticket someone saved
    /// since (the page switched where it works) fails with
    /// [`super::Conflict`] before any run exists, so its job gives way and
    /// the next one starts the workflow the saved ticket calls for.
    pub fn start_run_at(
        &self,
        ticket: &crate::ticket::Ticket,
        workflow: &str,
        version: i64,
        first: &Advance,
    ) -> Result<Run> {
        let new = NewRun {
            ticket: ticket.id,
            at_version: Some(ticket.version),
            workflow,
            version,
        };
        self.insert_run(&new, first)
    }

    fn insert_run(&self, new: &NewRun<'_>, first: &Advance) -> Result<Run> {
        let id = self.write(|tx| {
            can_start_run(tx, new)?;
            tx.execute(
                "INSERT INTO workflow_runs (ticket_id, workflow_id, version, status, started_at,
                 updated_at) VALUES (?1, ?2, ?3, 'running', ?4, ?4)",
                params![new.ticket, new.workflow, new.version, now()],
            )?;
            let id = tx.last_insert_rowid();
            apply(tx, id, first)?;
            Ok(id)
        })?;
        self.run(id)?.context("the run was not saved")
    }

    pub fn run(&self, id: i64) -> Result<Option<Run>> {
        let row = self.with(|c| {
            let sql = format!("{RUN} WHERE r.id = ?1");
            Ok(c.query_row(&sql, [id], run_row).optional()?)
        })?;
        row.map(run_of).transpose()
    }

    /// The ticket's run that is not finished.
    pub fn active_run(&self, ticket: i64) -> Result<Option<Run>> {
        let row = self.with(|c| {
            let sql =
                format!("{RUN} WHERE r.ticket_id = ?1 AND r.status IN ('running', 'suspended')");
            Ok(c.query_row(&sql, [ticket], run_row).optional()?)
        })?;
        row.map(run_of).transpose()
    }

    /// Runs, newest first, and how many match.
    pub fn runs(&self, q: &RunQuery) -> Result<(Vec<Run>, i64)> {
        let filter = "(?1 IS NULL OR t.repo = ?1 COLLATE NOCASE)
            AND (?2 IS NULL OR r.workflow_id = ?2) AND (?3 IS NULL OR r.ticket_id = ?3)
            AND (?4 IS NULL OR (r.status IN ('running', 'suspended')) = ?4)
            AND (?5 = 0 OR EXISTS (SELECT 1 FROM interventions i
                 WHERE i.run_id = r.id AND i.status = 'open'))";
        let (rows, total) = self.with(|c| {
            let p = params![
                q.repo, q.workflow, q.ticket, q.active, q.waiting, q.limit, q.offset
            ];
            let sql = format!("{RUN} WHERE {filter} ORDER BY r.id DESC LIMIT ?6 OFFSET ?7");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt
                .query_map(p, run_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let count = format!(
                "SELECT COUNT(*) FROM workflow_runs r JOIN tickets t ON t.id = r.ticket_id
                 WHERE {filter}"
            );
            let total = c.query_row(
                &count,
                params![q.repo, q.workflow, q.ticket, q.active, q.waiting],
                |r| r.get(0),
            )?;
            Ok((rows, total))
        })?;
        let runs = rows.into_iter().map(run_of).collect::<Result<_>>()?;
        Ok((runs, total))
    }

    /// Set a run's status; a finished run gets its end time.
    pub fn set_run_status(&self, id: i64, status: RunStatus, error: Option<&str>) -> Result<()> {
        self.with(|c| set_status(c, id, status, error))
    }
}

fn set_status(c: &Connection, id: i64, status: RunStatus, error: Option<&str>) -> Result<()> {
    let at = now();
    let finished = (!status.is_active()).then_some(at.as_str());
    c.execute(
        "UPDATE workflow_runs SET status = ?2, error = COALESCE(?3, error), updated_at = ?4,
         finished_at = COALESCE(?5, finished_at) WHERE id = ?1",
        params![id, name(status)?, error, at, finished],
    )?;
    Ok(())
}

fn insert_step(c: &Connection, run: i64, s: &NewStep) -> Result<i64> {
    let outcome = s.outcome.as_ref().map(json).transpose()?;
    let at = now();
    let finished = (!s.status.is_active()).then_some(at.as_str());
    c.execute(
        "INSERT OR IGNORE INTO step_runs (run_id, node_id, visit, attempt, status, outcome,
         from_step, created_at, finished_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            run,
            s.node,
            s.visit,
            s.attempt,
            name(s.status)?,
            outcome,
            s.from_step,
            at,
            finished
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// Apply a planner's changes inside a transaction.
fn apply(c: &Connection, run: i64, adv: &Advance) -> Result<()> {
    for s in &adv.create {
        insert_step(c, run, s)?;
    }
    for (id, status, outcome) in &adv.update {
        write_step(c, *id, *status, outcome)?;
    }
    for id in &adv.cancel {
        cancel_step(c, *id)?;
    }
    let status = match &adv.finish {
        Some((status, _)) => *status,
        None if adv.suspend => RunStatus::Suspended,
        None => RunStatus::Running,
    };
    let why = adv.finish.as_ref().and_then(|(_, w)| w.as_deref());
    if status.is_active() {
        set_status(c, run, status, why)
    } else {
        end(c, run, status, why)
    }
}

/// End a run: its active steps are cancelled and its open interventions closed.
fn end(c: &Connection, run: i64, status: RunStatus, why: Option<&str>) -> Result<()> {
    c.execute(
        "UPDATE step_runs SET status = 'cancelled', finished_at = ?2
         WHERE run_id = ?1 AND status IN ('pending', 'running', 'waiting')",
        params![run, now()],
    )?;
    c.execute(
        "UPDATE interventions SET status = 'cancelled' WHERE run_id = ?1 AND status = 'open'",
        [run],
    )?;
    set_status(c, run, status, why)
}

fn write_step(c: &Connection, id: i64, status: StepStatus, outcome: &Outcome) -> Result<()> {
    let finished = (!status.is_active()).then(now);
    c.execute(
        "UPDATE step_runs SET status = ?2, outcome = ?3, finished_at = COALESCE(?4, finished_at)
         WHERE id = ?1",
        params![id, name(status)?, json(outcome)?, finished],
    )?;
    Ok(())
}

fn cancel_step(c: &Connection, id: i64) -> Result<()> {
    c.execute(
        "UPDATE step_runs SET status = 'cancelled', finished_at = ?2
         WHERE id = ?1 AND status IN ('pending', 'running', 'waiting')",
        params![id, now()],
    )?;
    Ok(())
}

const STEP: &str = "SELECT id, run_id, node_id, visit, attempt, status, outcome, from_step, agent,
       created_at, started_at, finished_at FROM step_runs";

type StepRow = (StepRun, String, Option<String>);

fn step_row(r: &Row<'_>) -> rusqlite::Result<StepRow> {
    Ok((
        StepRun {
            id: r.get(0)?,
            run_id: r.get(1)?,
            node: r.get(2)?,
            visit: r.get(3)?,
            attempt: r.get(4)?,
            status: StepStatus::Pending,
            outcome: None,
            from_step: r.get(7)?,
            agent: r.get(8)?,
            created_at: r.get(9)?,
            started_at: r.get(10)?,
            finished_at: r.get(11)?,
        },
        r.get(5)?,
        r.get(6)?,
    ))
}

fn step_of((mut step, status, outcome): StepRow) -> Result<StepRun> {
    step.status = from_name(&status)?;
    step.outcome = outcome
        .as_deref()
        .map(|o| parse(o, "step outcome"))
        .transpose()?;
    Ok(step)
}

/// How a step ended, as the driver reports it.
#[derive(Clone, Debug)]
pub struct Finish<'a> {
    pub step: i64,
    /// The status the step must still have, or nothing changes.
    pub expected: StepStatus,
    pub status: StepStatus,
    pub outcome: &'a Outcome,
}

// Steps.
impl Store {
    pub fn steps(&self, run: i64) -> Result<Vec<StepRun>> {
        let rows = self.with(|c| {
            let sql = format!("{STEP} WHERE run_id = ?1 ORDER BY id");
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([run], step_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        rows.into_iter().map(step_of).collect()
    }

    pub fn step(&self, id: i64) -> Result<Option<StepRun>> {
        let row = self.with(|c| {
            let sql = format!("{STEP} WHERE id = ?1");
            Ok(c.query_row(&sql, [id], step_row).optional()?)
        })?;
        row.map(step_of).transpose()
    }

    /// Leave a waiting step to the job that runs its ticket, with the outcome a
    /// person gave it: that ends the run, and the ticket stops in the same save.
    pub fn leave_to_job(&self, step: i64, outcome: &Outcome) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE step_runs SET status = 'pending', outcome = ?2
                 WHERE id = ?1 AND status = 'waiting'",
                params![step, json(outcome)?],
            )?;
            Ok(())
        })
    }

    /// Mark a pending step running; false when it is no longer pending.
    pub fn begin_step(&self, id: i64, agent: Option<&str>) -> Result<bool> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE step_runs SET status = 'running', started_at = ?2, agent = ?3
                 WHERE id = ?1 AND status = 'pending'",
                params![id, now(), agent],
            )?;
            Ok(changed == 1)
        })
    }

    /// Record how a step ended and apply what follows, in one transaction.
    /// False, changing nothing, when the step no longer has the expected
    /// status: another job or an earlier delivery already settled it.
    pub fn finish_step(&self, run: i64, finish: &Finish<'_>, next: &Advance) -> Result<bool> {
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE step_runs SET status = ?3, outcome = ?4, finished_at = ?5
                 WHERE id = ?1 AND status = ?2",
                params![
                    finish.step,
                    name(finish.expected)?,
                    name(finish.status)?,
                    json(finish.outcome)?,
                    (!finish.status.is_active()).then(now),
                ],
            )?;
            if changed != 1 {
                return Ok(false);
            }
            apply(tx, run, next)?;
            Ok(true)
        })
    }

    /// Move a step from one status to another, nothing else; false when it
    /// no longer had the `from` status.
    pub fn move_step(&self, id: i64, from: StepStatus, to: StepStatus) -> Result<bool> {
        self.with(|c| {
            let changed = c.execute(
                "UPDATE step_runs SET status = ?3 WHERE id = ?1 AND status = ?2",
                params![id, name(from)?, name(to)?],
            )?;
            Ok(changed == 1)
        })
    }

    /// Put steps a stopped job left running back in the queue.
    pub fn requeue_running(&self, run: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut stmt =
                c.prepare("SELECT id FROM step_runs WHERE run_id = ?1 AND status = 'running'")?;
            let ids: Vec<i64> = stmt
                .query_map([run], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            c.execute(
                "UPDATE step_runs SET status = 'pending' WHERE run_id = ?1 AND status = 'running'",
                [run],
            )?;
            Ok(ids)
        })
    }

    /// Cancel a run, its active steps and open interventions.
    pub fn cancel_run(&self, run: i64, why: &str) -> Result<()> {
        self.end_run(run, RunStatus::Cancelled, Some(why))
    }

    /// End a run with `status`: its active steps are cancelled and its open
    /// interventions closed.
    pub fn end_run(&self, run: i64, status: RunStatus, why: Option<&str>) -> Result<()> {
        self.write(|tx| end(tx, run, status, why))
    }

    /// Add an event of a ticket that belongs to a run and maybe a step.
    pub fn run_event(
        &self,
        ticket: i64,
        (run, step): (i64, Option<i64>),
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        let run = Some((run, step));
        self.write(|c| super::record_event(c, ticket, &super::Note { run, kind, payload }))
    }
}

const INTERVENTION: &str = "SELECT i.id, i.run_id, i.step_id, r.ticket_id, t.repo, t.number,
       s.node_id, i.kind, i.request, i.status, i.response, i.responded_by, i.created_at,
       i.responded_at
  FROM interventions i JOIN workflow_runs r ON r.id = i.run_id
  JOIN tickets t ON t.id = r.ticket_id JOIN step_runs s ON s.id = i.step_id";

type InterventionRow = (Intervention, String, String, String, Option<String>);

fn intervention_row(r: &Row<'_>) -> rusqlite::Result<InterventionRow> {
    Ok((
        Intervention {
            id: r.get(0)?,
            run_id: r.get(1)?,
            step_id: r.get(2)?,
            ticket_id: r.get(3)?,
            repo: r.get(4)?,
            number: r.get(5)?,
            node: r.get(6)?,
            kind: InterventionKind::Approval,
            request: Value::Null,
            status: InterventionStatus::Open,
            response: None,
            responded_by: r.get(11)?,
            created_at: r.get(12)?,
            responded_at: r.get(13)?,
        },
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
    ))
}

fn intervention_of(
    (mut i, kind, request, status, response): InterventionRow,
) -> Result<Intervention> {
    i.kind = from_name(&kind)?;
    i.request = parse(&request, "intervention request")?;
    i.status = from_name(&status)?;
    i.response = response
        .as_deref()
        .map(|r| parse(r, "intervention response"))
        .transpose()?;
    Ok(i)
}

/// The open requests of a ticket, newest first.
pub(super) fn open_requests(c: &Connection, ticket: i64) -> Result<Vec<Intervention>> {
    let sql =
        format!("{INTERVENTION} WHERE r.ticket_id = ?1 AND i.status = 'open' ORDER BY i.id DESC");
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map([ticket], intervention_row)?;
    rows.map(|row| intervention_of(row?)).collect()
}

// Interventions.
impl Store {
    /// Ask a person; the step waits for them.
    pub fn open_intervention(
        &self,
        run: i64,
        step: i64,
        kind: InterventionKind,
        request: &Value,
    ) -> Result<i64> {
        self.write(|c| {
            c.execute(
                "INSERT INTO interventions (run_id, step_id, kind, request, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'open', ?5)",
                params![run, step, name(kind)?, json(request)?, now()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    pub fn intervention(&self, id: i64) -> Result<Option<Intervention>> {
        let row = self.with(|c| {
            let sql = format!("{INTERVENTION} WHERE i.id = ?1");
            Ok(c.query_row(&sql, [id], intervention_row).optional()?)
        })?;
        row.map(intervention_of).transpose()
    }

    /// Interventions of a run, a project or every project, newest first.
    pub fn interventions(
        &self,
        repo: Option<&str>,
        run: Option<i64>,
        open: bool,
    ) -> Result<Vec<Intervention>> {
        let rows = self.with(|c| {
            let sql = format!(
                "{INTERVENTION} WHERE (?1 IS NULL OR t.repo = ?1 COLLATE NOCASE)
                 AND (?2 IS NULL OR i.run_id = ?2) AND (?3 = 0 OR i.status = 'open')
                 ORDER BY i.id DESC LIMIT 200"
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![repo, run, open], intervention_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        rows.into_iter().map(intervention_of).collect()
    }

    /// Record an answer; false when the intervention is not open anymore.
    pub fn answer_intervention(&self, id: i64, response: &Value, by: &str) -> Result<bool> {
        self.write(|c| {
            let changed = c.execute(
                "UPDATE interventions SET status = 'answered', response = ?2, responded_by = ?3,
                 responded_at = ?4 WHERE id = ?1 AND status = 'open'",
                params![id, json(response)?, by, now()],
            )?;
            Ok(changed == 1)
        })
    }
}

#[cfg(test)]
mod tests;
