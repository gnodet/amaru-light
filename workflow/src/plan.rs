//! Which steps come next: the engine's transitions, without any IO.
//!
//! The lifecycle driver runs a step, records how it ended and asks
//! [`advance`] what follows. The answer is a set of changes the store
//! applies in one transaction: steps to create, steps to update or cancel,
//! and maybe the end of the run.

use super::{
    model::{EdgeOn, Graph, HumanKind, JoinPolicy, NodeKind, TerminalResult},
    validate::fork_region,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Where a step is in its life.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Ready to run.
    Pending,
    Running,
    /// Waiting for a person, a review or the other branches of a join.
    Waiting,
    Done,
    /// This attempt failed; another attempt may follow.
    Failed,
    Cancelled,
}

impl StepStatus {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Running | Self::Waiting)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(Value::String(s.to_owned())).ok()
    }
}

/// How a step ended, as the engine accepted it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    #[default]
    Completed,
    NeedsInput,
    Blocked,
    Failed,
    Handover,
    /// Only the engine cancels a step.
    Cancelled,
}

impl OutcomeKind {
    pub const fn edge(self) -> Option<EdgeOn> {
        match self {
            Self::Completed => Some(EdgeOn::Completed),
            Self::NeedsInput => Some(EdgeOn::NeedsInput),
            Self::Blocked => Some(EdgeOn::Blocked),
            Self::Failed => Some(EdgeOn::Failed),
            Self::Handover => Some(EdgeOn::Handover),
            Self::Cancelled => None,
        }
    }
}

/// Something a step produced.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Artifact {
    pub kind: String,
    pub path: String,
    pub description: String,
}

/// A question an agent asked; only an essential one stops the run.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Question {
    pub text: String,
    pub essential: bool,
}

/// An agent passing its work to another step.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Handover {
    /// The id of the agent step that takes over.
    pub to: String,
    pub reason: String,
    /// What the next agent needs to know: decisions, state, open points.
    pub context: String,
}

/// The record of how a step ended.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Outcome {
    pub kind: OutcomeKind,
    pub summary: String,
    pub outputs: Map<String, Value>,
    pub artifacts: Vec<Artifact>,
    pub assumptions: Vec<String>,
    pub files: Vec<String>,
    pub questions: Vec<Question>,
    pub handover: Option<Handover>,
    /// Why the engine failed or stopped the step.
    pub error: Option<String>,
}

impl Outcome {
    pub fn of(kind: OutcomeKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            kind: OutcomeKind::Failed,
            error: Some(error.into()),
            ..Self::default()
        }
    }
}

/// One step of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: i64,
    pub node: String,
    /// How many times the run entered the node, this one included.
    pub visit: u32,
    pub attempt: u32,
    pub status: StepStatus,
    pub outcome: Option<Outcome>,
    /// The step this one follows from, for handovers and history.
    pub from_step: Option<i64>,
}

/// A step [`advance`] asks the store to create.
#[derive(Clone, Debug, PartialEq)]
pub struct NewStep {
    pub node: String,
    pub visit: u32,
    pub attempt: u32,
    pub status: StepStatus,
    pub outcome: Option<Outcome>,
    pub from_step: Option<i64>,
}

/// How a run ends.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    /// Waiting for a person; nothing runs until they answer.
    Suspended,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Suspended)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Suspended => "suspended",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(Value::String(s.to_owned())).ok()
    }
}

/// What changes after a step ends.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Advance {
    pub create: Vec<NewStep>,
    /// Existing steps that change: a join that more branches reached.
    pub update: Vec<(i64, StepStatus, Outcome)>,
    pub cancel: Vec<i64>,
    /// The run ends, with a reason when it fails.
    pub finish: Option<(RunStatus, Option<String>)>,
    /// The step that ended waits for a person: no edge takes its outcome
    /// (blocked, failed after its attempts, or an essential question).
    pub suspend: bool,
}

impl Advance {
    /// The step that ended waits for a person, whatever edges it has.
    pub fn suspended() -> Self {
        Self {
            suspend: true,
            ..Self::default()
        }
    }
}

/// A step created by this advance, before the store gives it an id.
const NEW: i64 = 0;

struct Work<'a> {
    graph: &'a Graph,
    steps: Vec<Step>,
    origin: i64,
    adv: Advance,
}

/// The changes that follow step `finished`, which already holds its
/// outcome. `steps` are all the steps of the run. Nothing follows any more once
/// a person answered another step in a way that ends the run ([`eligible`]).
pub fn advance(graph: &Graph, steps: &[Step], finished: &Step) -> Advance {
    let ending = |s: &Step| s.status == StepStatus::Pending && s.outcome.is_some();
    if steps.iter().any(|s| s.id != finished.id && ending(s)) {
        return Advance::default();
    }
    let mut w = Work {
        graph,
        steps: steps.to_vec(),
        origin: finished.id,
        adv: Advance::default(),
    };
    w.settle(finished);
    w.adv
}

/// The first step of a run that starts at `node`. When nothing but instant steps
/// leads to an end step, that one is left pending: the job of the ticket ends
/// the run, together with its ticket.
pub fn start_at(graph: &Graph, node: &str) -> Advance {
    let mut w = Work {
        graph,
        steps: Vec::new(),
        origin: NEW,
        adv: Advance::default(),
    };
    w.enter(node, None);
    if let Some(end) = w.adv.create.last_mut()
        && is_end(graph, &end.node)
    {
        w.adv.finish = None;
        end.status = StepStatus::Pending;
    }
    w.adv
}

fn is_end(graph: &Graph, id: &str) -> bool {
    let node = graph.node(id);
    node.is_some_and(|n| matches!(n.kind, NodeKind::Terminal(_)))
}

impl Advance {
    /// The steps that took no time on the way, without the work they lead to:
    /// all that a run that is over still records.
    pub fn passed(mut self) -> Self {
        self.create.retain(|s| s.status == StepStatus::Done);
        Self {
            create: self.create,
            ..Self::default()
        }
    }

    /// Why a person's rejection ends the run, when that is what ends it.
    pub fn rejection(&self) -> Option<&str> {
        match &self.finish {
            Some((RunStatus::Cancelled, why)) => why.as_deref(),
            _ => None,
        }
    }
}

/// Steps ready to run, oldest first. One that has an outcome already comes
/// before all others: it ends the run. A person answered it, or it is the end
/// step of a run that has nothing to do.
pub fn eligible(steps: &[Step]) -> Vec<&Step> {
    let mut ready: Vec<_> = steps
        .iter()
        .filter(|s| s.status == StepStatus::Pending)
        .collect();
    ready.sort_by_key(|s| (s.outcome.is_none(), s.id));
    ready
}

/// What a condition reads: an output of the latest completed run of a
/// node, or `outcome`, the kind of its end.
pub fn lookup(steps: &[Step], node: &str, field: &str) -> Option<Value> {
    let step = steps
        .iter()
        .filter(|s| s.node == node && s.status == StepStatus::Done)
        .max_by_key(|s| s.id)?;
    let outcome = step.outcome.as_ref()?;
    if field == "outcome" {
        return serde_json::to_value(outcome.kind).ok();
    }
    outcome.outputs.get(field).cloned()
}

/// Whether some condition edge of `graph` is taken when `node` reports
/// `field` as `value`, and only then: a branch for that value, not a default
/// or a condition any value passes. Predicates and CEL expressions are
/// checked as the planner checks them, on a completed step of `node`.
pub fn branches_on(graph: &Graph, node: &str, field: &str, value: &Value) -> bool {
    let reported = |v: &Value| {
        let mut outcome = Outcome::of(OutcomeKind::Completed);
        outcome.outputs.insert(field.to_owned(), v.clone());
        vec![Step {
            id: 1,
            node: node.to_owned(),
            visit: 1,
            attempt: 1,
            status: StepStatus::Done,
            outcome: Some(outcome),
            from_step: None,
        }]
    };
    let (this, other) = (reported(value), reported(&json!({})));
    // A CEL expression that fails to evaluate is not taken by the planner
    // either, so it is no branch for the value.
    let taken = |e: &super::model::Edge, steps: &[Step]| {
        edge_holds(e, &|n, f| lookup(steps, n, f), steps).unwrap_or(false)
    };
    graph
        .edges
        .iter()
        .any(|e| taken(e, &this) && !taken(e, &other))
}

/// Whether an edge's condition holds: a predicate, a CEL expression, or
/// neither (the default branch, handled by the caller). A CEL expression
/// that fails to compile or evaluate returns `Err` with its message: the
/// edge is not taken, and the caller records the error on the step.
fn edge_holds(
    edge: &super::model::Edge,
    read: &impl Fn(&str, &str) -> Option<Value>,
    steps: &[Step],
) -> Result<bool, String> {
    if let Some(w) = &edge.when {
        return Ok(w.holds(read));
    }
    if let Some(expr) = &edge.cel {
        return eval_cel(expr, steps);
    }
    Ok(false)
}

fn is_cel_identifier(id: &str) -> bool {
    let mut chars = id.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Convert a JSON number to a CEL value. `cel::to_value` routes a serde_json
/// integer through `serialize_u64` (serde_json stores every non-negative
/// integer as `u64`), so it always becomes a CEL `uint`; and cel 0.16 has no
/// mixed `uint`/`int` or `uint`/`double` arithmetic, so `output * 100` against
/// an `int` literal fails at run time though it compiles. Choose the type here
/// instead: an integer that fits `i64` is an `int`, a larger non-negative
/// integer a `uint`, anything else a `double`.
fn number_to_cel(n: &serde_json::Number) -> cel::Value {
    if let Some(i) = n.as_i64() {
        cel::Value::Int(i)
    } else if let Some(u) = n.as_u64() {
        cel::Value::UInt(u)
    } else {
        // Every other JSON number is a float; `as_f64` is `Some` for any JSON
        // number without the arbitrary-precision feature, which is off.
        cel::Value::Float(n.as_f64().unwrap_or_default())
    }
}

/// Convert a JSON value to a CEL value, recursing into arrays and objects so
/// nested numbers get [`number_to_cel`]'s typing rather than `cel::to_value`'s
/// uint-only integers.
fn json_to_cel(v: &Value) -> cel::Value {
    use serde_json::Value;
    match v {
        Value::Null => cel::Value::Null,
        Value::Bool(b) => cel::Value::Bool(*b),
        Value::Number(n) => number_to_cel(n),
        Value::String(s) => cel::Value::String(std::sync::Arc::new(s.clone())),
        Value::Array(items) => {
            cel::Value::List(std::sync::Arc::new(items.iter().map(json_to_cel).collect()))
        }
        Value::Object(fields) => fields
            .iter()
            .map(|(k, val)| (k.clone(), json_to_cel(val)))
            .collect::<std::collections::HashMap<String, cel::Value>>()
            .into(),
    }
}

fn step_to_cel_map(outcome: &Outcome) -> std::collections::HashMap<String, cel::Value> {
    let mut map = std::collections::HashMap::<String, cel::Value>::new();
    if let Ok(kind) = serde_json::to_value(outcome.kind)
        && let Ok(v) = cel::to_value(&kind)
    {
        map.insert("outcome".into(), v);
    }
    // Outputs are `serde_json::Value`s read from the agent's result.json;
    // `json_to_cel` converts them, typing numbers so arithmetic works.
    for (k, v) in &outcome.outputs {
        map.insert(k.clone(), json_to_cel(v));
    }
    map
}

/// The comprehension-iteration budget for one CEL evaluation, across all of
/// its comprehensions. Zero would be unlimited; this bounds a condition over
/// an arbitrarily large step output. Generous for real outputs (a few hundred
/// thousand items), small next to what would stall the planner.
const CEL_MAX_ITERATIONS: u64 = 1_000_000;

/// Evaluate a CEL expression against the step outputs. Each completed
/// node's latest outputs are available under a `steps` map
/// (`steps["node-id"].field`) and, when the node id is a valid CEL
/// identifier, also as a direct variable (`node.field`). A compile or
/// evaluation error, or a result that is not a boolean, returns `Err`;
/// the caller treats that as "the branch does not hold".
///
/// The expression is compiled here on every evaluation. Validation already
/// compiled it once at publish time (`validate.rs`), so this is
/// not the only compile; it is a deliberate first implementation, not a
/// stored/reused compiled program. A condition evaluates at most once per
/// visit and compilation is microseconds, so at current expression volumes
/// the cost is negligible. Caching a compiled program against the published
/// workflow version is a later optimisation, best done once dispatch rules
/// share a CEL module (#361), and is intentionally out of scope here.
fn eval_cel(expr: &str, steps: &[Step]) -> Result<bool, String> {
    let program = cel::Program::compile(expr).map_err(|e| e.to_string())?;
    // Agents, not authors, decide how long the lists in step outputs are, and
    // evaluation runs synchronously. Cap the total comprehension iterations so
    // a huge output can't stall the planner; over budget surfaces as a
    // `cel_error` like any other evaluation failure. The limit is generous
    // enough for realistic outputs and only bites pathological ones.
    let mut env = cel::Env::stdlib();
    env.set_options(cel::RuntimeOptions::default().with_max_iterations(CEL_MAX_ITERATIONS));
    let mut ctx = cel::Context::with_env(std::sync::Arc::new(env));
    let mut latest: std::collections::HashMap<&str, &Step> = std::collections::HashMap::new();
    for step in steps.iter().filter(|s| s.status == StepStatus::Done) {
        let entry = latest.entry(&step.node).or_insert(step);
        if step.id > entry.id {
            *entry = step;
        }
    }
    let mut steps_map = std::collections::HashMap::<String, cel::Value>::new();
    for step in latest.into_values() {
        if let Some(outcome) = &step.outcome {
            let map = step_to_cel_map(outcome);
            steps_map.insert(step.node.clone(), map.clone().into());
            if is_cel_identifier(&step.node) {
                ctx.add_variable_from_value(&step.node, map);
            }
        }
    }
    // `steps` names this map; it is added last so it wins, and validation
    // rejects a node with that id (or a CEL keyword) when the workflow uses
    // CEL, so a direct `<node>` variable never clashes with it.
    ctx.add_variable_from_value("steps", steps_map);
    match program.execute(&ctx) {
        Ok(cel::Value::Bool(b)) => Ok(b),
        Ok(_) => Err("the expression did not evaluate to true or false".to_owned()),
        Err(err) => Err(err.to_string()),
    }
}

impl Work<'_> {
    /// Whether a failed step gets another attempt; it is created if so.
    fn retry(&mut self, step: &Step, outcome: &Outcome) -> bool {
        let max_attempts = match self.graph.node(&step.node).map(|n| &n.kind) {
            Some(NodeKind::Agent(a)) => a.max_attempts,
            _ => 1,
        };
        let again = outcome.kind == OutcomeKind::Failed && step.attempt < max_attempts;
        if again {
            let at = (step.visit, step.attempt + 1);
            self.push(&step.node, at, StepStatus::Pending, None);
        }
        again
    }

    fn settle(&mut self, step: &Step) {
        if let Some(NodeKind::Terminal(t)) = self.graph.node(&step.node).map(|n| &n.kind) {
            self.finish(ends_as(t.result), None);
            return;
        }
        let outcome = step.outcome.clone().unwrap_or_default();
        if self.retry(step, &outcome) {
            return;
        }
        let Some(on) = outcome.kind.edge() else {
            return;
        };
        let targets = self.targets(step, on, &outcome);
        if targets.is_empty() {
            match self.rejection(step, &outcome) {
                Some(why) => self.finish(RunStatus::Cancelled, Some(why)),
                // No edge takes the outcome: a person decides, and unblocking
                // tries the step again.
                None => self.adv.suspend = true,
            }
        }
        for to in targets {
            self.enter(&to, Some(&step.node));
        }
    }

    /// What a person's "no" to a human step says. With no `failed` edge to take
    /// it, it ends the run: asking again would not change the answer.
    fn rejection(&self, step: &Step, outcome: &Outcome) -> Option<String> {
        let NodeKind::Human(human) = &self.graph.node(&step.node)?.kind else {
            return None;
        };
        if outcome.kind != OutcomeKind::Failed {
            return None;
        }
        let what = match human.ask {
            HumanKind::Approval => "the approval was rejected",
            HumanKind::Input => "the request was rejected",
        };
        Some(match outcome.summary.trim() {
            "" => what.to_owned(),
            comment => format!("{what}: {comment}"),
        })
    }

    fn targets(&self, step: &Step, on: EdgeOn, outcome: &Outcome) -> Vec<String> {
        let to = outcome.handover.as_ref().map(|h| h.to.as_str());
        self.graph
            .outgoing(&step.node)
            .filter(|e| e.on == on && (on != EdgeOn::Handover || Some(e.to.as_str()) == to))
            .map(|e| e.to.clone())
            .collect()
    }

    /// Create a step at `(visit, attempt)`.
    fn push(&mut self, node: &str, at: (u32, u32), status: StepStatus, outcome: Option<Outcome>) {
        let (visit, attempt) = at;
        let from_step = (self.origin != NEW).then_some(self.origin);
        self.steps.push(Step {
            id: NEW,
            node: node.to_owned(),
            visit,
            attempt,
            status,
            outcome: outcome.clone(),
            from_step,
        });
        self.adv.create.push(NewStep {
            node: node.to_owned(),
            visit,
            attempt,
            status,
            outcome,
            from_step,
        });
    }

    fn next_visit(&self, node: &str) -> u32 {
        let visits = self
            .steps
            .iter()
            .filter(|s| s.node == node)
            .map(|s| s.visit)
            .max();
        visits.unwrap_or(0) + 1
    }

    fn enter(&mut self, id: &str, from: Option<&str>) {
        if self.adv.finish.is_some() {
            return;
        }
        let Some(node) = self.graph.node(id) else {
            self.finish(RunStatus::Failed, Some(format!("no step {id}")));
            return;
        };
        if matches!(node.kind, NodeKind::Join(_)) {
            self.arrive(id, from.unwrap_or_default());
            return;
        }
        let visit = self.next_visit(id);
        if node.kind.max_visits().is_some_and(|max| visit > max) {
            let why = format!("{} ran {} times, its limit", node.name, visit - 1);
            self.finish(RunStatus::Failed, Some(why));
            return;
        }
        match &node.kind {
            NodeKind::Agent(_) | NodeKind::System(_) | NodeKind::Plugin(_) => {
                self.push(id, (visit, 1), StepStatus::Pending, None);
            }
            NodeKind::Human(_) => self.push(id, (visit, 1), StepStatus::Waiting, None),
            NodeKind::Condition => self.branch(id, visit),
            NodeKind::Fork => self.fork(id, visit),
            NodeKind::Terminal(t) => self.end(id, visit, t.result),
            NodeKind::Join(_) => {}
        }
    }

    fn done(&mut self, id: &str, visit: u32, outputs: Map<String, Value>) {
        let outcome = Outcome {
            outputs,
            ..Outcome::default()
        };
        self.push(id, (visit, 1), StepStatus::Done, Some(outcome));
    }

    fn branch(&mut self, id: &str, visit: u32) {
        let steps = &self.steps;
        let read = |n: &str, f: &str| lookup(steps, n, f);
        let edges: Vec<_> = self.graph.outgoing(id).collect();
        let mut cel_error: Option<String> = None;
        let chosen = edges
            .iter()
            .find(|e| match edge_holds(e, &read, steps) {
                Ok(holds) => holds,
                Err(err) => {
                    cel_error.get_or_insert(err);
                    false
                }
            })
            .or_else(|| edges.iter().find(|e| !super::validate::has_condition(e)))
            .map(|e| (e.id.clone(), e.to.clone()));
        let Some((edge, to)) = chosen else {
            self.finish(
                RunStatus::Failed,
                Some(format!("no branch of {id} applies")),
            );
            return;
        };
        let mut outputs = Map::new();
        outputs.insert("edge".into(), json!(edge));
        if let Some(err) = cel_error {
            outputs.insert("cel_error".into(), json!(err));
        }
        self.done(id, visit, outputs);
        self.enter(&to, Some(id));
    }

    fn fork(&mut self, id: &str, visit: u32) {
        self.done(id, visit, Map::new());
        let targets: Vec<String> = self.graph.outgoing(id).map(|e| e.to.clone()).collect();
        for to in targets {
            self.enter(&to, Some(id));
        }
    }

    fn end(&mut self, id: &str, visit: u32, result: TerminalResult) {
        self.done(id, visit, Map::new());
        self.finish(ends_as(result), None);
    }

    /// A branch reached a join: wait for the others, or go on.
    fn arrive(&mut self, id: &str, from: &str) {
        let policy = match self.graph.node(id).map(|n| &n.kind) {
            Some(NodeKind::Join(j)) => j.policy,
            _ => JoinPolicy::All,
        };
        let waiting = self
            .steps
            .iter()
            .position(|s| s.node == id && s.status == StepStatus::Waiting);
        let index = waiting.unwrap_or_else(|| {
            let visit = self.next_visit(id);
            self.push(
                id,
                (visit, 1),
                StepStatus::Waiting,
                Some(Outcome::default()),
            );
            self.steps.len() - 1
        });
        let arrived = self.record_arrival(index, from);
        let needed = self.graph.incoming(id).count();
        if policy == JoinPolicy::Any || arrived >= needed {
            self.complete_join(index, id, policy);
        }
    }

    fn record_arrival(&mut self, index: usize, from: &str) -> usize {
        let Some(step) = self.steps.get_mut(index) else {
            return 0;
        };
        let outcome = step.outcome.get_or_insert_with(Outcome::default);
        let list = outcome
            .outputs
            .entry("arrived")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(items) = list
            && !items.iter().any(|v| v == from)
        {
            items.push(json!(from));
        }
        let count = list.as_array().map_or(0, Vec::len);
        self.sync(index);
        count
    }

    fn complete_join(&mut self, index: usize, id: &str, policy: JoinPolicy) {
        if let Some(step) = self.steps.get_mut(index) {
            step.status = StepStatus::Done;
        }
        self.sync(index);
        if policy == JoinPolicy::Any {
            self.cancel_branches(id);
        }
        let next: Vec<String> = self.graph.outgoing(id).map(|e| e.to.clone()).collect();
        for to in next {
            self.enter(&to, Some(id));
        }
    }

    /// Write a changed step back into the advance.
    fn sync(&mut self, index: usize) {
        let Some(step) = self.steps.get(index) else {
            return;
        };
        let outcome = step.outcome.clone().unwrap_or_default();
        if step.id == NEW {
            let created = self
                .adv
                .create
                .iter_mut()
                .rev()
                .find(|c| c.node == step.node);
            if let Some(c) = created {
                c.status = step.status;
                c.outcome = Some(outcome);
            }
        } else {
            self.adv.update.retain(|(i, _, _)| *i != step.id);
            self.adv.update.push((step.id, step.status, outcome));
        }
    }

    /// The other branches of a join that needs only one.
    fn cancel_branches(&mut self, join: &str) {
        let region: Vec<String> = self
            .graph
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Fork))
            .filter_map(|f| fork_region(self.graph, &f.id))
            .filter(|(_, j)| *j == join)
            .flat_map(|(r, _)| r.into_iter().map(str::to_owned))
            .collect();
        self.cancel_where(|s| region.contains(&s.node));
    }

    fn cancel_where(&mut self, pick: impl Fn(&Step) -> bool) {
        for s in &mut self.steps {
            if s.status.is_active() && pick(s) {
                s.status = StepStatus::Cancelled;
                if s.id != NEW && s.id != self.origin {
                    self.adv.cancel.push(s.id);
                }
            }
        }
        self.adv
            .create
            .retain(|c| !(c.status.is_active() && pick_new(c, &self.steps)));
    }

    fn finish(&mut self, status: RunStatus, why: Option<String>) {
        if self.adv.finish.is_none() {
            self.adv.finish = Some((status, why));
            self.cancel_where(|_| true);
        }
    }
}

const fn ends_as(result: TerminalResult) -> RunStatus {
    match result {
        TerminalResult::Success => RunStatus::Succeeded,
        TerminalResult::Failure => RunStatus::Failed,
        TerminalResult::Cancelled => RunStatus::Cancelled,
    }
}

/// Whether a step this advance creates was cancelled in the meantime.
fn pick_new(c: &NewStep, steps: &[Step]) -> bool {
    steps.iter().any(|s| {
        s.id == NEW && s.node == c.node && s.visit == c.visit && s.status == StepStatus::Cancelled
    })
}

#[cfg(test)]
mod tests;
