//! CEL (Common Expression Language) engine for dispatch rule conditions.
//!
//! Wraps `cel-interpreter` to compile expressions at config load time and
//! evaluate them against signal context at dispatch time.  Expressions are
//! validated at compile time by running them against a sample context, so
//! typos like `pr.lables` or a PR rule reading `issue.*` are caught early.

use crate::scheduler::cache::{IssueState, PrState};
use crate::signal::{Signal, SignalContext};
use anyhow::{Context as _, Result, bail};
use cel_interpreter::{Context, Program, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// Which context an expression will be evaluated against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExprScope {
    Pr,
    Issue,
    /// A workflow graph edge: the variables are the completed steps'
    /// outputs, keyed by node id. Those ids are only known at run time, so
    /// an edge expression is validated by parsing it, not by running it
    /// against a sample context.
    Workflow,
}

/// A parsed CEL expression plus its source. Cloneable (the program is
/// shared behind an `Arc`) so it can live inside cloneable config such as
/// [`crate::dispatch::DispatchRule`] and workflow `Edge`s; two compiled
/// expressions are equal when their sources are.
#[derive(Clone)]
pub struct CompiledExpr {
    source: String,
    program: Arc<Program>,
}

impl PartialEq for CompiledExpr {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for CompiledExpr {}

impl std::fmt::Debug for CompiledExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledExpr")
            .field("source", &self.source)
            .finish()
    }
}

/// Parse, then validate the expression against a sample context of the
/// given scope.  Field typos and undeclared references fail here rather
/// than at every dispatch-time evaluation.
pub fn compile(expression: &str, scope: ExprScope) -> Result<CompiledExpr> {
    let program = Program::compile(expression)
        .map_err(|e| anyhow::anyhow!("CEL parse error in {expression:?}: {e}"))?;

    // Signal and ticket scopes have a fixed set of variables, so run the
    // expression against a sample context to catch field typos and
    // cross-scope access. A workflow edge's variables are the node ids of
    // the graph, known only at run time, so parsing is the only check.
    let sample = match scope {
        ExprScope::Pr => {
            let mut ctx = Context::default();
            add_signal_var(&mut ctx, "VALIDATE");
            add_pr_vars(&mut ctx, &sample_pr());
            Some(ctx)
        }
        ExprScope::Issue => {
            let mut ctx = Context::default();
            add_signal_var(&mut ctx, "VALIDATE");
            add_issue_vars(&mut ctx, &sample_issue());
            Some(ctx)
        }
        ExprScope::Workflow => None,
    };
    if let Some(ctx) = sample {
        program
            .execute(&ctx)
            .map_err(|e| anyhow::anyhow!("CEL validation error in {expression:?}: {e}"))?;
    }

    Ok(CompiledExpr {
        source: expression.to_owned(),
        program: Arc::new(program),
    })
}

pub fn evaluate(expr: &CompiledExpr, signal: &Signal, ctx: &SignalContext) -> Result<bool> {
    let mut context = Context::default();
    let signal_name = signal_to_name(signal);
    add_signal_var(&mut context, &signal_name);
    match ctx {
        SignalContext::Pr(pr) => add_pr_vars(&mut context, pr),
        SignalContext::Issue(issue) => add_issue_vars(&mut context, issue),
    }
    let result = expr
        .program
        .execute(&context)
        .with_context(|| format!("CEL execution error in {:?}", expr.source))?;
    match result {
        Value::Bool(b) => Ok(b),
        other => bail!(
            "CEL expression {:?} returned {other:?}, expected bool",
            expr.source
        ),
    }
}

/// Evaluate a workflow edge's condition against the completed steps'
/// outputs, keyed by node id. An expression like
/// `wait_for_signal.signal == "MERGED"` reads the `signal` output of the
/// `wait_for_signal` node. A reference to a node that has not produced an
/// output yet makes the expression error, which the caller treats as
/// "not taken".
pub fn evaluate_edge(
    expr: &CompiledExpr,
    outputs: &HashMap<String, serde_json::Value>,
) -> Result<bool> {
    let mut context = Context::default();
    // Each node's outputs are bound both by node id (so `agent.verdict` works
    // for an id that is a valid CEL identifier) and under a `steps` map (so an
    // id CEL cannot name directly reads as `steps["agent-2"].verdict`).
    let mut steps = serde_json::Map::new();
    for (node, value) in outputs {
        let v = cel_interpreter::to_value(value)
            .map_err(|e| anyhow::anyhow!("CEL cannot represent outputs of {node:?}: {e}"))?;
        context.add_variable_from_value(node.clone(), v);
        steps.insert(node.clone(), value.clone());
    }
    let steps = cel_interpreter::to_value(serde_json::Value::Object(steps))
        .map_err(|e| anyhow::anyhow!("CEL cannot represent step outputs: {e}"))?;
    context.add_variable_from_value("steps", steps);
    let result = expr
        .program
        .execute(&context)
        .with_context(|| format!("CEL execution error in {:?}", expr.source))?;
    match result {
        Value::Bool(b) => Ok(b),
        other => bail!(
            "CEL edge expression {:?} returned {other:?}, expected bool",
            expr.source
        ),
    }
}

fn signal_to_name(signal: &Signal) -> String {
    serde_json::to_value(signal)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

fn add_signal_var(context: &mut Context<'_>, name: &str) {
    let map: HashMap<String, Value> =
        HashMap::from([("name".into(), Value::String(Arc::new(name.to_owned())))]);
    context.add_variable_from_value("signal", map);
}

fn str_val(s: &str) -> Value {
    Value::String(Arc::new(s.to_owned()))
}

fn str_list(items: &[String]) -> Value {
    Value::List(Arc::new(items.iter().map(|s| str_val(s)).collect()))
}

fn add_pr_vars(context: &mut Context<'_>, pr: &PrState) {
    let map = pr_to_cel_map(pr);
    context.add_variable_from_value("pr", map);
}

fn pr_to_cel_map(pr: &PrState) -> HashMap<String, Value> {
    let mergeable_state = match pr.mergeable {
        Some(true) => "clean",
        Some(false) => "conflicting",
        None => "unknown",
    };
    HashMap::from([
        ("number".into(), Value::Int(pr.number.cast_signed())),
        ("title".into(), str_val(&pr.title)),
        ("author".into(), str_val(&pr.author)),
        ("labels".into(), str_list(&pr.labels)),
        ("draft".into(), Value::Bool(pr.draft)),
        ("ci_status".into(), str_val(&pr.ci_status)),
        ("failed_checks".into(), str_list(&pr.failed_checks)),
        ("approvals".into(), Value::Int(i64::from(pr.approvals))),
        ("review_state".into(), str_val(&pr.review_state)),
        (
            "mergeable".into(),
            Value::Bool(pr.mergeable.unwrap_or(false)),
        ),
        ("mergeable_state".into(), str_val(mergeable_state)),
        ("head_sha".into(), str_val(&pr.head_sha)),
        ("base_branch".into(), str_val(&pr.base_branch)),
        ("additions".into(), Value::Int(pr.additions.cast_signed())),
        ("deletions".into(), Value::Int(pr.deletions.cast_signed())),
        ("age_hours".into(), Value::Int(age_hours(&pr.created_at))),
    ])
}

fn add_issue_vars(context: &mut Context<'_>, issue: &IssueState) {
    let map = issue_to_cel_map(issue);
    context.add_variable_from_value("issue", map);
}

fn issue_to_cel_map(issue: &IssueState) -> HashMap<String, Value> {
    HashMap::from([
        ("number".into(), Value::Int(issue.number.cast_signed())),
        ("title".into(), str_val(&issue.title)),
        ("author".into(), str_val(&issue.author)),
        ("labels".into(), str_list(&issue.labels)),
        (
            "assignee".into(),
            str_val(issue.assignee.as_deref().unwrap_or("")),
        ),
        (
            "milestone".into(),
            str_val(issue.milestone.as_deref().unwrap_or("")),
        ),
        ("age_hours".into(), Value::Int(age_hours(&issue.created_at))),
    ])
}

fn sample_pr() -> PrState {
    PrState {
        number: 1,
        title: "sample".into(),
        author: "sample".into(),
        labels: vec!["sample".into()],
        ci_status: "pending".into(),
        review_state: "pending".into(),
        head_sha: "0000000".into(),
        base_branch: "main".into(),
        created_at: "2000-01-01T00:00:00Z".into(),
        ..PrState::default()
    }
}

fn sample_issue() -> IssueState {
    IssueState {
        number: 1,
        title: "sample".into(),
        author: "sample".into(),
        labels: vec!["sample".into()],
        assignee: Some("sample".into()),
        milestone: Some("sample".into()),
        created_at: "2000-01-01T00:00:00Z".into(),
    }
}

fn age_hours(created_at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(created_at).map_or(0, |dt| {
        chrono::Utc::now().signed_duration_since(dt).num_hours()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pr() -> PrState {
        PrState {
            number: 42,
            title: "Add new feature".into(),
            author: "alice".into(),
            labels: vec!["amaru".into(), "enhancement".into()],
            draft: false,
            head_sha: "abc123".into(),
            base_branch: "main".into(),
            ci_status: "green".into(),
            failed_checks: vec![],
            approvals: 2,
            review_state: "approved".into(),
            mergeable: Some(true),
            additions: 100,
            deletions: 20,
            created_at: "2020-01-01T00:00:00Z".into(),
            updated_at: "2020-01-02T00:00:00Z".into(),
        }
    }

    fn test_issue() -> IssueState {
        IssueState {
            number: 10,
            title: "Fix bug".into(),
            author: "bob".into(),
            labels: vec!["amaru".into(), "bug".into()],
            assignee: Some("carol".into()),
            milestone: Some("v1.0".into()),
            created_at: "2020-01-01T00:00:00Z".into(),
        }
    }

    fn eval_pr(expression: &str, pr: &PrState) -> bool {
        let expr = compile(expression, ExprScope::Pr).unwrap();
        evaluate(&expr, &Signal::Opened, &SignalContext::Pr(pr.clone())).unwrap()
    }

    fn eval_issue(expression: &str, issue: &IssueState) -> bool {
        let expr = compile(expression, ExprScope::Issue).unwrap();
        evaluate(
            &expr,
            &Signal::IssueOpened,
            &SignalContext::Issue(issue.clone()),
        )
        .unwrap()
    }

    // -- compile-time validation tests --

    #[test]
    fn compile_invalid_expression_fails() {
        let result = compile("((( invalid", ExprScope::Pr);
        assert!(result.is_err());
    }

    #[test]
    fn compile_valid_expression_succeeds() {
        let result = compile("1 + 1 == 2", ExprScope::Pr);
        assert!(result.is_ok());
    }

    #[test]
    fn compile_rejects_typo_in_field_name() {
        let result = compile("pr.lables.size() > 0", ExprScope::Pr);
        assert!(result.is_err());
        let msg = format!("{:#}", result.unwrap_err());
        assert!(
            msg.contains("lables"),
            "error should name the bad field: {msg}"
        );
    }

    #[test]
    fn compile_rejects_unknown_pr_field() {
        let result = compile("pr.nope == true", ExprScope::Pr);
        assert!(result.is_err());
    }

    #[test]
    fn compile_rejects_pr_rule_reading_issue() {
        let result = compile(r#"issue.labels.size() > 0"#, ExprScope::Pr);
        assert!(result.is_err());
        let msg = format!("{:#}", result.unwrap_err());
        assert!(msg.contains("issue"), "error should mention 'issue': {msg}");
    }

    #[test]
    fn compile_rejects_issue_rule_reading_pr() {
        let result = compile("pr.draft == false", ExprScope::Issue);
        assert!(result.is_err());
    }

    #[test]
    fn compile_type_mismatch_does_not_fail_at_compile() {
        // CEL is dynamically typed: `pr.approvals == "2"` parses and
        // evaluates to false (int != string), so it compiles without
        // error.  This is correct CEL behaviour.
        let result = compile(r#"pr.approvals == "2""#, ExprScope::Pr);
        assert!(result.is_ok());
        let expr = result.unwrap();
        let val = evaluate(&expr, &Signal::Opened, &SignalContext::Pr(test_pr())).unwrap();
        assert!(!val);
    }

    // -- example expressions from #93 --

    #[test]
    fn issue_labels_exists() {
        let expr =
            r#"issue.labels.exists(l, l == "amaru") && !issue.labels.exists(l, l == "amaru:hold")"#;
        assert!(eval_issue(expr, &test_issue()));
    }

    #[test]
    fn issue_labels_exists_with_hold() {
        let expr =
            r#"issue.labels.exists(l, l == "amaru") && !issue.labels.exists(l, l == "amaru:hold")"#;
        let mut issue = test_issue();
        issue.labels.push("amaru:hold".into());
        assert!(!eval_issue(expr, &issue));
    }

    #[test]
    fn pr_not_draft_no_wip_label() {
        let expr = r#"pr.draft == false && !pr.labels.exists(l, l == "wip")"#;
        assert!(eval_pr(expr, &test_pr()));
    }

    #[test]
    fn pr_draft_blocks() {
        let expr = r#"pr.draft == false && !pr.labels.exists(l, l == "wip")"#;
        let mut pr = test_pr();
        pr.draft = true;
        assert!(!eval_pr(expr, &pr));
    }

    #[test]
    fn pr_wip_label_blocks() {
        let expr = r#"pr.draft == false && !pr.labels.exists(l, l == "wip")"#;
        let mut pr = test_pr();
        pr.labels.push("wip".into());
        assert!(!eval_pr(expr, &pr));
    }

    #[test]
    fn pr_auto_fix_with_few_failed_checks() {
        let expr = r#"pr.labels.exists(l, l == "auto-fix") && pr.failed_checks.size() <= 3"#;
        let mut pr = test_pr();
        pr.labels.push("auto-fix".into());
        pr.failed_checks = vec!["lint".into(), "test".into()];
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_auto_fix_too_many_failed_checks() {
        let expr = r#"pr.labels.exists(l, l == "auto-fix") && pr.failed_checks.size() <= 3"#;
        let mut pr = test_pr();
        pr.labels.push("auto-fix".into());
        pr.failed_checks = vec![
            "lint".into(),
            "test".into(),
            "build".into(),
            "coverage".into(),
        ];
        assert!(!eval_pr(expr, &pr));
    }

    #[test]
    fn pr_author_in_bot_list() {
        let expr = r#"pr.author in ["dependabot[bot]", "renovate[bot]"]"#;
        let mut pr = test_pr();
        pr.author = "dependabot[bot]".into();
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_author_not_in_bot_list() {
        let expr = r#"pr.author in ["dependabot[bot]", "renovate[bot]"]"#;
        assert!(!eval_pr(expr, &test_pr()));
    }

    #[test]
    fn pr_approvals_ci_and_backport_label() {
        let expr = r#"pr.approvals >= 2 && pr.ci_status == "green" && pr.labels.exists(l, l.startsWith("backport/"))"#;
        let mut pr = test_pr();
        pr.labels.push("backport/3.x".into());
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_approvals_ci_and_backport_label_missing_approvals() {
        let expr = r#"pr.approvals >= 2 && pr.ci_status == "green" && pr.labels.exists(l, l.startsWith("backport/"))"#;
        let mut pr = test_pr();
        pr.labels.push("backport/3.x".into());
        pr.approvals = 1;
        assert!(!eval_pr(expr, &pr));
    }

    // -- edge cases --

    #[test]
    fn empty_labels() {
        let expr = r#"issue.labels.exists(l, l == "amaru")"#;
        let mut issue = test_issue();
        issue.labels.clear();
        assert!(!eval_issue(expr, &issue));
    }

    #[test]
    fn missing_optional_assignee_is_empty_string() {
        let expr = r#"issue.assignee == """#;
        let mut issue = test_issue();
        issue.assignee = None;
        assert!(eval_issue(expr, &issue));
    }

    #[test]
    fn missing_optional_milestone_is_empty_string() {
        let expr = r#"issue.milestone == """#;
        let mut issue = test_issue();
        issue.milestone = None;
        assert!(eval_issue(expr, &issue));
    }

    #[test]
    fn pr_mergeable_default_false_when_none() {
        let expr = "pr.mergeable == false";
        let mut pr = test_pr();
        pr.mergeable = None;
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_mergeable_state_unknown_when_none() {
        let expr = r#"pr.mergeable_state == "unknown""#;
        let mut pr = test_pr();
        pr.mergeable = None;
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_mergeable_state_clean() {
        let expr = r#"pr.mergeable_state == "clean""#;
        let pr = test_pr();
        assert!(eval_pr(expr, &pr));
    }

    #[test]
    fn pr_mergeable_state_conflicting() {
        let expr = r#"pr.mergeable_state == "conflicting""#;
        let mut pr = test_pr();
        pr.mergeable = Some(false);
        assert!(eval_pr(expr, &pr));
    }

    // -- signal and field access --

    #[test]
    fn signal_name_is_available() {
        let expr = r#"signal.name == "OPENED""#;
        let e = compile(expr, ExprScope::Pr).unwrap();
        let result = evaluate(&e, &Signal::Opened, &SignalContext::Pr(test_pr())).unwrap();
        assert!(result);
    }

    #[test]
    fn signal_name_issue_opened() {
        let expr = r#"signal.name == "ISSUE_OPENED""#;
        let e = compile(expr, ExprScope::Issue).unwrap();
        let result = evaluate(
            &e,
            &Signal::IssueOpened,
            &SignalContext::Issue(test_issue()),
        )
        .unwrap();
        assert!(result);
    }

    #[test]
    fn non_bool_result_is_error() {
        let expr = compile("1 + 1", ExprScope::Pr).unwrap();
        let result = evaluate(&expr, &Signal::Opened, &SignalContext::Pr(test_pr()));
        assert!(result.is_err());
    }

    #[test]
    fn pr_number_accessible() {
        assert!(eval_pr("pr.number == 42", &test_pr()));
    }

    #[test]
    fn pr_title_accessible() {
        assert!(eval_pr(r#"pr.title == "Add new feature""#, &test_pr()));
    }

    #[test]
    fn pr_head_sha_accessible() {
        assert!(eval_pr(r#"pr.head_sha == "abc123""#, &test_pr()));
    }

    #[test]
    fn pr_base_branch_accessible() {
        assert!(eval_pr(r#"pr.base_branch == "main""#, &test_pr()));
    }

    #[test]
    fn pr_additions_deletions() {
        assert!(eval_pr(
            "pr.additions == 100 && pr.deletions == 20",
            &test_pr()
        ));
    }

    #[test]
    fn pr_age_hours_positive() {
        assert!(eval_pr("pr.age_hours > 0", &test_pr()));
    }

    #[test]
    fn issue_number_accessible() {
        assert!(eval_issue("issue.number == 10", &test_issue()));
    }

    #[test]
    fn issue_title_accessible() {
        assert!(eval_issue(r#"issue.title == "Fix bug""#, &test_issue()));
    }

    #[test]
    fn issue_author_accessible() {
        assert!(eval_issue(r#"issue.author == "bob""#, &test_issue()));
    }

    #[test]
    fn issue_assignee_accessible() {
        assert!(eval_issue(r#"issue.assignee == "carol""#, &test_issue()));
    }

    #[test]
    fn issue_milestone_accessible() {
        assert!(eval_issue(r#"issue.milestone == "v1.0""#, &test_issue()));
    }

    #[test]
    fn issue_age_hours_positive() {
        assert!(eval_issue("issue.age_hours > 0", &test_issue()));
    }

    #[test]
    fn pr_review_state_accessible() {
        assert!(eval_pr(r#"pr.review_state == "approved""#, &test_pr()));
    }

    #[test]
    fn pr_ci_status_accessible() {
        assert!(eval_pr(r#"pr.ci_status == "green""#, &test_pr()));
    }

    #[test]
    fn labels_contains_check() {
        assert!(eval_pr(
            r#"pr.labels.exists(l, l.contains("ance"))"#,
            &test_pr()
        ));
    }

    #[test]
    fn labels_size_check() {
        assert!(eval_pr("pr.labels.size() == 2", &test_pr()));
    }

    #[test]
    fn failed_checks_empty() {
        assert!(eval_pr("pr.failed_checks.size() == 0", &test_pr()));
    }

    #[test]
    fn complex_expression_combining_pr_and_signal() {
        let expr = r#"signal.name == "CI_GREEN" && pr.ci_status == "green" && pr.approvals >= 1"#;
        let e = compile(expr, ExprScope::Pr).unwrap();
        let result = evaluate(&e, &Signal::CiGreen, &SignalContext::Pr(test_pr())).unwrap();
        assert!(result);
    }

    #[test]
    fn age_hours_returns_zero_for_invalid_timestamp() {
        assert_eq!(age_hours("not-a-date"), 0);
    }

    #[test]
    fn age_hours_returns_zero_for_empty_string() {
        assert_eq!(age_hours(""), 0);
    }
}
