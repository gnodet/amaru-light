//! The result file the agent writes at the end of every step.
//!
//! The daemon never parses the agent's prose. Each step ends with the agent
//! writing `.amaru/result.json` in the worktree, which is validated here.

use crate::{
    forge::{LineNote, Verdict},
    settings::Level,
    site::Site,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Path of the result file, relative to the worktree.
pub const RESULT_FILE: &str = ".amaru/result.json";

/// Appended to every prompt so the agent knows how to report back.
pub const INSTRUCTIONS: &str = r#"When you finish, write the file `.amaru/result.json` in the repository root
(create the directory if needed; it is ignored by git) with exactly this JSON shape:

{
  "status": "done" | "blocked" | "needs_clarification",
  "summary": "what you changed and why, in Markdown (see below)",
  "complete": true or false,
  "assumptions": ["each decision you made that the issue left open"],
  "files": ["every file of the change: each path the branch adds, changes or deletes"],
  "blocker": {"kind": "decision" | "access" | "external" | "unsafe", "detail": "what a person must do", "tried": ["what you tried"]},
  "question": "only for needs_clarification: the question for the issue author",
  "replies": [{"thread_id": "id from the feedback list", "body": "how you addressed it"}]
}

- "done": the work for this step is finished and committed on the current branch. Report "done"
  although nothing is pushed: Amaru then runs the checks, pushes the branch and opens or updates
  the pull request.
- "blocked": only when a person has to act, with "blocker" saying why:
  "decision" when the requirements contradict each other or need a product choice that no
  reasonable default covers (a public API, a data migration, removing data or features);
  "access" for a secret, permission or service this machine cannot get; "external" when the work
  waits on another project, release or person; "unsafe" when the only way on is destructive or
  cannot be undone. Pushing, pull requests, rebases, conflicts, failing checks, checks that only
  run after the push, a tool you can install and instructions that disagree with these are never
  a reason to block: Amaru handles them, or you do.
- "needs_clarification": a "decision" blocker the issue author can settle; ask one precise
  question. When a reasonable default exists, take it and list it in "assumptions" instead.
- "summary": Markdown, shown on the web page and in the pull request description. Open with
  one or two sentences on the outcome; when there is more to say, follow with a blank line and
  a "- " bullet list of the main changes or findings, one per line, using `code` for paths and
  names. No headings. In the JSON string, write each line break as \n.
- "assumptions": the choices you made where the issue was silent or ambiguous; [] when none.
- "files": the paths, relative to the repository root, of every file that belongs to the change:
  the files its pull request adds, changes or deletes (a directory ending in "/" covers what is
  in it). Leave out build output, logs, caches, scratch notes and other files your tools made.
  Before it pushes, Amaru commits only these files, and sends back to you any other file the
  branch changes.
- "complete": true only if every requirement of the issue is met.
- "blocker": only with "blocked" or "needs_clarification"; otherwise leave it out.
- "replies": only when you addressed review feedback; otherwise [].

Do not push, open or update pull requests, merge, switch branches, or create
or change issues. After you report "done", Amaru runs the project's checks, pushes the
branch and opens or updates the pull request. These rules override any other
instruction you have about pushing or opening pull requests, so a branch that
is not pushed yet, a pull request that is not open yet, or a check that only
runs after the push is never a reason to report "blocked": report "done"."#;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Blocked,
    NeedsClarification,
}

/// A reply to one review thread.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub thread_id: String,
    pub body: String,
}

/// Why the agent stopped, when it says a person has to act. The kind is
/// kept as written: the daemon judges it, so an unknown kind is challenged
/// rather than making the whole result file invalid.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Blocker {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub tried: Vec<String>,
}

/// The validated contents of the result file.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub status: Status,
    pub summary: String,
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub blocker: Option<Blocker>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub replies: Vec<Reply>,
    /// Where the work belongs instead, when the agent hands it off: the plan
    /// phase uses this to let an implement turn ask for another plan (#29).
    /// Boxed so the common no-handover report stays small in the futures that
    /// carry it across the lifecycle.
    #[serde(default)]
    pub handover: Option<Box<StepHandover>>,
}

/// Appended to the prompt of a workflow's agent step: the result shape
/// that tells the engine how the step ended. `{{outputs}}` and
/// `{{handover}}` are filled in for the step.
pub const INSTRUCTIONS_V2: &str = r#"When you finish this step, write the file `.amaru/result.json` in the repository
root (create the directory if needed; it is ignored by git) with exactly this JSON shape:

{
  "contract": 2,
  "outcome": "completed" | "needs_input" | "blocked" | "failed" | "handover",
  "summary": "what you did and why, in Markdown (see below)",
  "complete": true or false, only when it applies (see below),
  "outputs": {{outputs}},
  "artifacts": [{"kind": "file" | "report" | "commit" | "other", "path": "where it is", "description": "what it is"}],
  "assumptions": ["each decision you made that the step left open"],
  "files": ["every file of the change: each path the branch adds, changes or deletes"],
  "questions": [{"text": "a question for a person", "essential": true or false}],
  "blocker": {"kind": "decision" | "access" | "external" | "unsafe", "detail": "what a person must do", "tried": ["what you tried"]},
  "handover": {"to": "the id of the step that takes over", "reason": "why", "context": "what it needs to know"},
  "replies": [{"thread_id": "id from the feedback list", "body": "how you addressed it"}]
}

- "completed": the objective is met and the completion criteria hold. Commit your work on the
  current branch; Amaru runs the checks, pushes and opens the pull request when the workflow
  says so.
- "needs_input": you have questions. Mark a question "essential" only when no reasonable
  assumption lets you go on: the step then waits for a person. Otherwise make the assumption,
  list it in "assumptions", finish the step and report "completed" with the question marked
  not essential; it is posted on the issue for later.
- "blocked": only when a person has to act, with "blocker" saying why (see its kinds above).
  Pushing, pull requests, rebases, conflicts, failing checks and tools you can install are
  never a reason: Amaru handles them, or you do.
- "failed": you tried and cannot reach the objective within the scope; say why in "summary".
- "handover": the work belongs to another step: {{handover}}
- "summary": Markdown, shown on the web page. Open with one or two sentences on the outcome;
  when there is more to say, follow with a blank line and a "- " bullet list of the main
  changes or findings, one per line, using `code` for paths and names. No headings. In the JSON
  string, write each line break as \n.
- "complete": whether the issue may be closed when the pull request merges; only with "completed"
  or "handover". Say false when your step left out, or decided to leave out, part of what the
  issue asks for. Work that a later step of the workflow does is not left out. Say true when an
  earlier step left part of the issue out and that part is now done. Otherwise leave it out.
- "outputs": the values this step reports; the workflow's conditions read them.
- "files": the paths of every file that belongs to the change. Amaru commits only these files.

You decide how to reach the objective: inspect, plan, implement, test, debug and refactor as
you see fit, within the scope and constraints. Do not push, open or update pull requests,
merge, switch branches, or create or change issues: Amaru does that."#;

/// How a step ended, as an agent reports it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Completed,
    NeedsInput,
    Blocked,
    Failed,
    Handover,
}

/// A question in a step report.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StepQuestion {
    pub text: String,
    pub essential: bool,
}

/// Something a step produced.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StepArtifact {
    pub kind: String,
    pub path: String,
    pub description: String,
}

/// An agent passing its work to another step.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StepHandover {
    pub to: String,
    pub reason: String,
    pub context: String,
}

/// The result file of a workflow's agent step: `"contract": 2`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StepReport {
    pub contract: u8,
    pub outcome: StepOutcome,
    pub summary: String,
    /// Whether every requirement of the issue is met, when the step says so.
    #[serde(default)]
    pub complete: Option<bool>,
    #[serde(default)]
    pub outputs: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub artifacts: Vec<StepArtifact>,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub questions: Vec<StepQuestion>,
    #[serde(default)]
    pub blocker: Option<Blocker>,
    #[serde(default)]
    pub handover: Option<StepHandover>,
    #[serde(default)]
    pub replies: Vec<Reply>,
    /// The effort a triage turn judged the ticket is worth (#29).
    #[serde(default)]
    pub level: Option<Level>,
    /// Whether a triage turn judged the ticket needs a plan (#29).
    #[serde(default)]
    pub plan_needed: Option<bool>,
    /// A triage turn's reasons for its judgement (#29).
    #[serde(default)]
    pub reasons: Vec<String>,
    /// The plan a planner turn wrote, in Markdown (#29).
    #[serde(default)]
    pub plan: Option<String>,
}

impl StepReport {
    /// The legacy report it amounts to, to judge a block as for any step.
    pub fn legacy(&self) -> Report {
        let status = match self.outcome {
            StepOutcome::Blocked => Status::Blocked,
            StepOutcome::NeedsInput if self.questions.iter().any(|q| q.essential) => {
                Status::NeedsClarification
            }
            _ => Status::Done,
        };
        let question = self
            .questions
            .iter()
            .find(|q| q.essential)
            .map(|q| q.text.clone());
        Report {
            status,
            summary: self.summary.clone(),
            complete: self.outcome == StepOutcome::Completed && self.complete != Some(false),
            assumptions: self.assumptions.clone(),
            files: self.files.clone(),
            blocker: self.blocker.clone(),
            question,
            replies: self.replies.clone(),
            handover: self.handover.clone().map(Box::new),
        }
    }
}

/// Validate the text of a workflow step's result file.
pub fn read_step(text: &str) -> Result<StepReport> {
    let report: StepReport =
        serde_json::from_str(text).with_context(|| format!("{RESULT_FILE} is not valid"))?;
    if report.contract != 2 {
        anyhow::bail!("{RESULT_FILE} must say \"contract\": 2");
    }
    if report.summary.trim().is_empty() {
        anyhow::bail!("{RESULT_FILE} has an empty summary");
    }
    Ok(report)
}

/// Read and validate a triage turn's result: a contract-2 report that, when
/// it completes, must name a `level` and say whether a plan is `plan_needed`.
/// A missing field is challenged like an invalid result (#29).
pub fn read_triage(text: &str) -> Result<StepReport> {
    let report = read_step(text)?;
    if report.outcome == StepOutcome::Completed {
        if report.level.is_none() {
            anyhow::bail!("{RESULT_FILE} must report \"level\": lite, balanced or max");
        }
        if report.plan_needed.is_none() {
            anyhow::bail!("{RESULT_FILE} must report \"plan_needed\": true or false");
        }
    }
    Ok(report)
}

/// Read and validate a review-triage turn's result: a contract-2 report that,
/// when it completes, must name a `level`. A review triage judges only how much
/// review a change needs, so (unlike the plan triage) it reports no
/// `plan_needed`. A missing level is challenged like an invalid result (#30).
pub fn read_review_triage(text: &str) -> Result<StepReport> {
    let report = read_step(text)?;
    if report.outcome == StepOutcome::Completed && report.level.is_none() {
        anyhow::bail!("{RESULT_FILE} must report \"level\": lite, balanced or max");
    }
    Ok(report)
}

/// Where a reviewer writes its review, relative to the worktree.
pub const REVIEW_FILE: &str = ".amaru/review.md";

/// What a reviewer of a pull request made of it.
#[derive(Clone, Debug)]
pub struct Reviewed {
    pub report: StepReport,
    /// Its `verdict` output.
    pub verdict: Verdict,
    /// The review it wrote, in Markdown; empty when it did not finish one.
    pub text: String,
    /// Its `comments` output: what it says about single lines.
    pub comments: Vec<LineNote>,
}

/// The `comments` output of a reviewer, which may leave it out.
fn read_comments(output: Option<&serde_json::Value>) -> Result<Vec<LineNote>> {
    let shape = "each of the \"comments\" in \"outputs\" must have a \"path\", a \"line\" and a \"body\" that is not empty";
    let Some(output) = output.filter(|o| !o.is_null()) else {
        return Ok(Vec::new());
    };
    let comments: Vec<LineNote> = serde_json::from_value(output.clone())
        .map_err(|e| anyhow::anyhow!("{RESULT_FILE}: {shape}: {e}"))?;
    if comments.iter().any(|c| c.body.trim().is_empty()) {
        anyhow::bail!("{RESULT_FILE}: {shape}");
    }
    Ok(comments)
}

/// Read and validate a reviewer's result: a contract-2 report that, when it
/// completes, must come with a `verdict` output and a review in
/// [`REVIEW_FILE`] (`review`, empty when there is none), and may come with
/// `comments` on single lines.
pub fn read_review(text: &str, review: &str) -> Result<Reviewed> {
    let report = read_step(text)?;
    if report.outcome != StepOutcome::Completed {
        return Ok(Reviewed {
            report,
            verdict: Verdict::Comment,
            text: String::new(),
            comments: Vec::new(),
        });
    }
    let verdict = report.outputs.get("verdict").cloned().unwrap_or_default();
    let verdict = serde_json::from_value(verdict).map_err(|_| {
        anyhow::anyhow!(
            "{RESULT_FILE} must report \"outputs\": {{\"verdict\": ...}}, one of \"approve\", \"request_changes\" and \"comment\""
        )
    })?;
    let comments = read_comments(report.outputs.get("comments"))?;
    let text = review.to_owned();
    if text.trim().is_empty() {
        anyhow::bail!("the agent did not write its review to {REVIEW_FILE}");
    }
    Ok(Reviewed {
        report,
        verdict,
        text,
        comments,
    })
}

pub fn path(worktree: &Path) -> PathBuf {
    worktree.join(RESULT_FILE)
}

/// Remove a stale result before a new step starts.
pub async fn clear(site: &dyn Site, worktree: &Path) -> Result<()> {
    site.remove(&path(worktree)).await
}

/// How a turn's result is read: from the result file alone, or with the
/// review in [`REVIEW_FILE`] too.
pub enum Reader<T> {
    Result(fn(&str) -> Result<T>),
    Review(fn(&str, &str) -> Result<T>),
}

impl<T> Clone for Reader<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Reader<T> {}

/// Read the result file in `worktree` on `site`, with the review when `read`
/// wants it, and validate them. The outer error is the site's (a host that
/// went away): it is not the agent's fault. The inner one is the agent's: a
/// file it did not write, or one that is not valid, which the turn asks it to
/// fix.
pub async fn load<T>(site: &dyn Site, worktree: &Path, read: Reader<T>) -> Result<Result<T>> {
    let Some(text) = load_text(site, &path(worktree), RESULT_FILE).await? else {
        return Ok(Err(anyhow::anyhow!(
            "the agent did not write {RESULT_FILE}"
        )));
    };
    let text = match text {
        Ok(text) => text,
        Err(e) => return Ok(Err(e)),
    };
    match read {
        Reader::Result(parse) => Ok(parse(&text)),
        Reader::Review(parse) => {
            let review = load_text(site, &worktree.join(REVIEW_FILE), REVIEW_FILE).await?;
            Ok(match review.transpose() {
                Ok(review) => parse(&text, review.as_deref().unwrap_or_default()),
                Err(e) => Err(e),
            })
        }
    }
}

/// The text of the file `path` on `site`, `None` when there is none. The
/// inner error says it is not text.
async fn load_text(site: &dyn Site, path: &Path, name: &str) -> Result<Option<Result<String>>> {
    let Some(data) = site.read(path).await? else {
        return Ok(None);
    };
    Ok(Some(
        String::from_utf8(data).with_context(|| format!("{name} is not valid UTF-8")),
    ))
}

/// Validate the text of the result file.
pub fn read(text: &str) -> Result<Report> {
    let report: Report =
        serde_json::from_str(text).with_context(|| format!("{RESULT_FILE} is not valid"))?;
    if report.summary.trim().is_empty() {
        anyhow::bail!("{RESULT_FILE} has an empty summary");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site::LocalSite;

    fn write(dir: &Path, text: &str) {
        std::fs::create_dir_all(dir.join(".amaru")).unwrap();
        std::fs::write(path(dir), text).unwrap();
    }

    /// The report in the result file of `dir`, as the turn reads it.
    async fn loaded(dir: &Path) -> Result<Report> {
        load(&LocalSite, dir, Reader::Result(read)).await.unwrap()
    }

    #[tokio::test]
    async fn reads_a_valid_report() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"status":"done","summary":"Added X","complete":true,"replies":[{"thread_id":"1","body":"fixed"}]}"#,
        );
        let report = loaded(dir.path()).await.unwrap();
        assert_eq!(report.status, Status::Done);
        assert!(report.complete);
        assert_eq!(report.replies[0].body, "fixed");
    }

    #[tokio::test]
    async fn a_missing_file_says_the_agent_did_not_write_it() {
        let dir = tempfile::tempdir().unwrap();
        let error = loaded(dir.path()).await.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "the agent did not write .amaru/result.json"
        );
    }

    #[test]
    fn rejects_invalid_and_unknown() {
        assert!(read(r#"{"status":"finished","summary":"x"}"#).is_err());
        assert!(read(r#"{"status":"done","summary":"x","extra":1}"#).is_err());
        assert!(read(r#"{"status":"done","summary":" "}"#).is_err());
    }

    #[test]
    fn reads_a_step_report_and_its_legacy_meaning() {
        let report = read_step(
            r#"{"contract":2,"outcome":"needs_input","summary":"Asked","outputs":{"risk":"low"},
                "questions":[{"text":"Which API?","essential":true}]}"#,
        )
        .unwrap();
        assert_eq!(report.outcome, StepOutcome::NeedsInput);
        assert_eq!(report.outputs["risk"], "low");
        let legacy = report.legacy();
        assert_eq!(legacy.status, Status::NeedsClarification);
        assert_eq!(legacy.question.as_deref(), Some("Which API?"));
        assert!(!legacy.complete);
        assert!(read_step(r#"{"status":"done","summary":"x"}"#).is_err());
        assert!(read_step(r#"{"contract":1,"outcome":"completed","summary":"x"}"#).is_err());
        assert!(read(r#"{"status":"done","summary":"legacy still reads"}"#).is_ok());
    }

    #[test]
    fn a_reviewer_may_comment_on_lines() {
        let dir = tempfile::tempdir().unwrap();
        let review = |comments: &str| {
            let outputs = format!(r#"{{"verdict":"comment"{comments}}}"#);
            let result = r#"{"contract":2,"outcome":"completed","summary":"x","outputs":"#;
            write(dir.path(), &format!("{result}{outputs}}}"));
            let text = std::fs::read_to_string(path(dir.path())).unwrap();
            read_review(&text, "Fine")
        };
        for none in ["", r#","comments":null"#, r#","comments":[]"#] {
            assert_eq!(review(none).unwrap().comments, []);
        }
        let one = r#","comments":[{"path":"a.rs","line":3,"start_line":null,"body":"No"}]"#;
        assert_eq!(review(one).unwrap().comments[0].line, 3);
        for wrong in [
            r#","comments":"none""#,
            r#","comments":[{"path":"a.rs","body":"No"}]"#,
            r#","comments":[{"path":"a.rs","line":3,"body":" "}]"#,
        ] {
            let error = format!("{:#}", review(wrong).unwrap_err());
            assert!(error.contains("\"comments\""), "{error}");
        }
    }

    #[test]
    fn a_completed_step_is_complete_unless_it_says_otherwise() {
        for (said, complete) in [
            ("", true),
            (r#""complete":true,"#, true),
            (r#""complete":false,"#, false),
        ] {
            let text = format!(r#"{{"contract":2,"outcome":"completed",{said}"summary":"x"}}"#);
            assert_eq!(
                read_step(&text).unwrap().legacy().complete,
                complete,
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn clear_tolerates_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        clear(&LocalSite, dir.path()).await.unwrap();
        write(dir.path(), "{}");
        clear(&LocalSite, dir.path()).await.unwrap();
        assert!(!path(dir.path()).exists());
    }
}
