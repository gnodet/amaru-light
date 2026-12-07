//! Workflows, versions, runs and interventions as the store keeps them.

use super::{
    model::Graph,
    plan::{Outcome, RunStatus, Step, StepStatus},
    validate::Issue,
};
use crate::agents::MAX_NAME;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What an operator writes about a workflow.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowSpec {
    pub name: String,
    pub description: String,
}

impl WorkflowSpec {
    pub fn clean(mut self) -> Result<Self> {
        self.name = self.name.trim().to_owned();
        self.description = self.description.trim().to_owned();
        if self.name.is_empty() {
            bail!("name the workflow");
        }
        if self.name.chars().count() > MAX_NAME {
            bail!("a workflow name has at most {MAX_NAME} characters");
        }
        if self.description.len() > 4096 {
            bail!("the description is too long");
        }
        Ok(self)
    }
}

/// A workflow with where its versions stand.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Workflow {
    pub id: String,
    /// The project it belongs to; empty when every project may use it.
    pub repo: String,
    pub name: String,
    pub description: String,
    pub builtin: bool,
    pub archived: bool,
    /// The newest published version, which new runs use.
    pub published: Option<i64>,
    /// The version being edited, if any.
    pub draft: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// One version of a workflow's graph.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Version {
    pub workflow_id: String,
    pub version: i64,
    pub graph: Graph,
    /// What keeps it from being published; empty when it can run.
    pub issues: Vec<Issue>,
    pub note: String,
    pub created_at: String,
    pub updated_at: String,
    /// When it was frozen; a draft has none.
    pub published_at: Option<String>,
}

/// Which workflow runs a project's tickets with a label; an empty label
/// is the project's default.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    #[serde(default)]
    pub label: String,
    pub workflow_id: String,
}

/// One run of a workflow on a ticket.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Run {
    pub id: i64,
    pub ticket_id: i64,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub version: i64,
    pub status: RunStatus,
    pub error: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

/// A step of a run as stored.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct StepRun {
    pub id: i64,
    pub run_id: i64,
    pub node: String,
    pub visit: u32,
    pub attempt: u32,
    pub status: StepStatus,
    pub outcome: Option<Outcome>,
    pub from_step: Option<i64>,
    /// The agent that worked on it, for agent steps.
    pub agent: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl StepRun {
    /// The step as the planner sees it.
    pub fn plan(&self) -> Step {
        Step {
            id: self.id,
            node: self.node.clone(),
            visit: self.visit,
            attempt: self.attempt,
            status: self.status,
            outcome: self.outcome.clone(),
            from_step: self.from_step,
        }
    }
}

/// What a person is asked.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InterventionKind {
    /// Approve or reject a human step.
    Approval,
    /// Fill in a human step's form.
    Input,
    /// Answer an agent's essential questions.
    Question,
    /// A step is blocked or failed: unblock it to try again.
    Unblock,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InterventionStatus {
    Open,
    Answered,
    Cancelled,
}

/// A request for a person, and their answer.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Intervention {
    pub id: i64,
    pub run_id: i64,
    pub step_id: i64,
    pub ticket_id: i64,
    pub repo: String,
    pub number: u64,
    pub node: String,
    pub kind: InterventionKind,
    /// The prompt, the form fields or the questions.
    pub request: Value,
    pub status: InterventionStatus,
    pub response: Option<Value>,
    pub responded_by: Option<String>,
    pub created_at: String,
    pub responded_at: Option<String>,
}
