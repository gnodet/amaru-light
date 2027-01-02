//! Reviewing a pull request that someone else opened: each reviewer reads it in
//! a session of its own, and what they wrote is posted as one review. The
//! branch stays its author's: nothing is committed or pushed.
//!
//! A round is one or more review steps and the post that follows them. The
//! events of the workflow run hold what it did (`REVIEW_WRITTEN` for each
//! reviewer, `REVIEW_READY` for each step, `REVIEW_POSTED` for the round), so
//! that a step that starts again repeats neither a reviewer's turn nor the post.

use super::{
    Job, Services, blocked,
    context::{SINCE_FILE, ensure_dir},
    guide::{BETWEEN, directed, directions},
    quiet::{Held, Item},
    turn::as_refs,
};
use crate::{
    contract::{REVIEW_FILE, StepOutcome},
    db::Event,
    forge::{Feedback, FeedbackKind, LineNote, NewReview, Pull, PullRequest, Refused, Verdict},
    settings::{GuardInput, ProjectSettings, ReviewFooters},
    ticket::{Goal, Kind, PrRef, State, Ticket},
    workflow::{model::SystemAction, plan::StepStatus, records::StepRun},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

mod lines;
mod round;

use round::{Ready, Round, Visit, Written};

/// A reviewer finished: the payload is [`Written`].
const WRITTEN: &str = "REVIEW_WRITTEN";
/// What a reviewer wrote holds a secret: the payload names it.
const HELD_BACK: &str = "REVIEW_HELD_BACK";
/// Someone gave directions: the payload has them. They are for every reviewer
/// of the step and of those after it, so what the step wrote before does not
/// count.
const DIRECTED: &str = "REVIEW_DIRECTED";
/// A review step starts on a commit: the payload names it.
const STARTED: &str = "REVIEW_STARTED";
/// A round starts, before anyone is asked about it: for which commit and which
/// request. No commit when its reviewers had nothing to read.
pub(super) const ROUND: &str = "ROUND_REQUESTED";
/// Every reviewer of a review step is done: the payload is [`Ready`].
const READY: &str = "REVIEW_READY";
/// The review is about to go out: the payload names its marker, and says
/// whether it goes as a comment on the conversation.
const POSTING: &str = "REVIEW_POSTING";
/// The review is on the pull request: the payload is [`Posted`].
const POSTED: &str = "REVIEW_POSTED";

/// Where a reviewer finds what it wrote before its step started over.
const EARLIER_FILE: &str = "your-earlier-review.md";

/// The longest review GitHub takes is 65,536 characters. What Amaru adds
/// around the reviewers' texts fits in the rest.
const MAX_REVIEW: usize = 64_000;

/// A round's review, as it was posted.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Posted {
    round: u32,
    /// The commit the reviewers read.
    head: String,
    verdict: Verdict,
    /// The review's web page, when the forge said. None before it was kept,
    /// and for a review that went out as a comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// How many of its comments are next to their lines. None before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lines: Option<usize>,
}

/// A round a review ticket posted, as the web page shows it.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct PostedRound {
    pub round: u32,
    /// The commit the reviewers read.
    pub head: String,
    pub verdict: Verdict,
    /// The review's web page, when it is known.
    pub url: Option<String>,
    /// How many of its comments are next to their lines; None before it was kept.
    pub lines: Option<usize>,
    pub at: String,
}

/// The rounds `ticket` posted, oldest first.
pub fn posted_rounds(svc: &Services, ticket: &Ticket) -> Result<Vec<PostedRound>> {
    let mut rounds = Vec::new();
    for event in svc.store.events_of_kind(ticket.id, POSTED)? {
        let posted: Posted =
            serde_json::from_value(event.payload).context("cannot read REVIEW_POSTED")?;
        rounds.push(PostedRound {
            round: posted.round,
            head: posted.head,
            verdict: posted.verdict,
            url: posted.url,
            lines: posted.lines,
            at: event.at,
        });
    }
    Ok(rounds)
}

/// What went out for a round: its verdict, the review's web page and how many
/// comments are next to their lines.
struct Sent {
    verdict: Verdict,
    url: Option<String>,
    lines: usize,
}

impl Sent {
    /// A review that went out without a page the daemon knows, or as a comment.
    const fn only(verdict: Verdict) -> Self {
        Self {
            verdict,
            url: None,
            lines: 0,
        }
    }
}

/// How the post step ended.
pub(super) struct PostEnd {
    pub verdict: Verdict,
    pub round: u32,
    /// Whether the run waits for the next push instead of ending.
    pub more: bool,
}

/// What a poll of a review that waits for the author of its pull request does.
#[derive(Debug, PartialEq)]
pub(super) enum Next {
    /// Nothing new, or a wait that nothing moved.
    Nothing,
    /// Start a round, with this payload of `ROUND_REQUESTED`.
    Round(Value),
    /// Something new moved the wait for the author, which
    /// `ticket.review_quiet.wait` keeps: save it with this payload of
    /// `ROUND_WAITS`.
    Waits(Value),
}

/// Why the ticket waiting for a review of `pr` starts another round: a
/// request, commits that no round was for yet, or answers of the pull
/// request's author in the threads of the review that no round read
/// (`replies`). Nothing while the round waits for the author to finish
/// (`pr_review.quiet_period`), which `ticket.review_quiet.wait` keeps: the
/// caller saves the ticket.
pub(super) async fn next_round(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    pr: &PullRequest,
    now: DateTime<Utc>,
) -> Result<Next> {
    let head = pr.head_sha.as_str();
    let (at, again) = request(svc, ticket, &pr.requested_reviewers).await?;
    let last = last_round(svc, ticket)?;
    let commits = last.is_none_or(|e| e.payload["head"] != head);
    let replies = unread_replies(svc, ticket, pr).await?;
    let because = match (again, commits, replies.is_empty()) {
        (true, ..) => "request",
        (false, true, _) => "commits",
        (false, false, false) => "replies",
        (false, false, true) => {
            ticket.review_quiet.wait = None;
            return Ok(Next::Nothing);
        }
    };
    // A review requested from the bot is how the author says they are done.
    if !again {
        let new = (replies.as_slice(), commits.then_some(head));
        if let Some(waits) = waits_for_more(project, ticket, new, now) {
            return Ok(waits.map_or(Next::Nothing, Next::Waits));
        }
    }
    ticket.review_quiet.wait = None;
    let ids: Vec<String> = replies.into_iter().map(|(id, _)| id).collect();
    // What the round is for does not start another one after a restart, or
    // when a person declines it.
    offer_replies(ticket, &ids);
    // The request is part of it also when the commits are why: one answer is
    // then for both.
    let round = json!({ "head": head, "requested": at, "because": because, "replies": ids });
    Ok(Next::Round(round))
}

/// Whether the round on `replies`, each with when it was written, and the
/// commits up to `head`, if new, waits for the author to finish, as
/// `ticket.review_quiet.wait` keeps: `None` when it starts now, else the
/// payload of `ROUND_WAITS` when something new moved the wait.
fn waits_for_more(
    project: &ProjectSettings,
    ticket: &mut Ticket,
    (replies, head): (&[Item], Option<&str>),
    now: DateTime<Utc>,
) -> Option<Option<Value>> {
    let mut pending = replies.to_vec();
    if let Some(head) = head {
        // New commits keep the wait they started, whatever the head is now,
        // and each new head moves its end when the daemon first sees it: the
        // date of a commit says nothing about when it was pushed.
        pending.push(("commits".to_owned(), now));
        pending.push((format!("head:{head}"), now));
    }
    let period = author_quiet_period(project);
    let wait = ticket.review_quiet.wait.take();
    let Held::Wait { wait, until, new } = super::quiet::hold(wait, &pending, period, now) else {
        return None;
    };
    ticket.review_quiet.wait = Some(wait);
    let moved = !new.is_empty();
    Some(moved.then(|| json!({ "feedback": new, "until": until, "author": true })))
}

/// `pr_review.quiet_period`, at most [`super::quiet::QUIET_LIMIT`]: the
/// settings refuse a longer one.
fn author_quiet_period(project: &ProjectSettings) -> chrono::Duration {
    let limit = super::quiet::QUIET_LIMIT;
    chrono::Duration::from_std(project.pr_review.quiet_period.0).map_or(limit, |p| p.min(limit))
}

/// When the next round of `ticket`, a review that waits for the author of the
/// pull request to stop answering and pushing, starts at the latest.
pub(super) fn waits_for_author(
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Option<DateTime<Utc>> {
    let wait = ticket.review_quiet.wait.as_ref()?;
    let period = author_quiet_period(project);
    Some(super::quiet::until(wait.since, wait.last, period))
}

/// Remember that a round is for, or read, `replies`.
fn offer_replies(ticket: &mut Ticket, replies: &[String]) {
    for id in replies {
        if !ticket.review_quiet.offered.contains(id) {
            ticket.review_quiet.offered.push(id.clone());
        }
    }
}

/// The answers of the author of `pr` in the threads of the review of `ticket`
/// that no round read yet, each with when it was written. No call while the
/// pull request has no comment on a line; else one GraphQL query, none while
/// the pull request did not change, and one call for the login when
/// `bot_login` is not set.
async fn unread_replies(svc: &Services, ticket: &Ticket, pr: &PullRequest) -> Result<Vec<Item>> {
    if pr.review_comments == 0 {
        return Ok(Vec::new());
    }
    let Some(me) = known_login(svc, ticket).await else {
        return Ok(Vec::new());
    };
    let repo = &ticket.pr().context("the review has no pull request")?.repo;
    let lines = svc.forge.line_threads(repo, pr).await?;
    let now = Utc::now();
    let unread = replies_of(&lines, &pr.author, &me).into_iter();
    let unread = unread.filter(|f| !ticket.review_quiet.offered.contains(&f.id));
    Ok(unread.map(|f| (f.id.clone(), written_at(f, now))).collect())
}

/// When `reply` was written, as GitHub says; `now` when it does not say.
fn written_at(reply: &Feedback, now: DateTime<Utc>) -> DateTime<Utc> {
    let at = reply.written_at.as_deref();
    let at = at.and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    at.map_or(now, |at| at.with_timezone(&Utc))
}

/// What `author` wrote in the threads that `me` started on lines of the diff:
/// answers to the review. A comment on the conversation, a reply of someone
/// else, a failed check and what `me` wrote do not count.
fn replies_of<'a>(feedback: &'a [Feedback], author: &str, me: &str) -> Vec<&'a Feedback> {
    if me.is_empty() {
        // Nobody known posted the review, so no thread is its.
        return Vec::new();
    }
    let is = |login: &str, who: &str| login.eq_ignore_ascii_case(who);
    let ours = |root: u64| {
        let id = format!("line-{root}");
        feedback.iter().any(|f| f.id == id && is(&f.author, me))
    };
    feedback
        .iter()
        .filter(|f| f.kind == FeedbackKind::LineComment && is(&f.author, author))
        .filter(|f| {
            f.thread_root
                .is_some_and(|root| f.id != format!("line-{root}") && ours(root))
        })
        .collect()
}

/// Whether the daemon said already that it cannot tell the answers to reviews.
static NO_LOGIN_TOLD: AtomicBool = AtomicBool::new(false);

/// The login the reviews are posted with: the reviewing account's, read once,
/// else the bot's as `bot_login` names it, which saves a call on each poll, else
/// as the forge says. `None` when it is unknown: without it no answer can be
/// told from another comment, which starts no round, and the reviews go on with
/// the pushes and requests. That is logged once, not on each poll of each
/// review.
async fn known_login(svc: &Services, ticket: &Ticket) -> Option<String> {
    if let (false, Some(login)) = (svc.reviews_apart(), &svc.settings.daemon.bot_login) {
        return Some(login.clone());
    }
    match svc.reviewing_login().await {
        Ok(login) => Some(login),
        Err(e) => {
            if !NO_LOGIN_TOLD.swap(true, Ordering::Relaxed) {
                let what = "cannot tell the answers to reviews: set bot_login";
                crate::scheduler::log(&format!("{}: {what}: {e:#}", ticket.reference()));
            }
            None
        }
    }
}

/// What the reviewers of the last round that `ticket` posted wrote, each
/// reviewer's latest, and that round's review: from its events.
fn last_written(svc: &Services, ticket: &Ticket) -> Result<Option<(Event, Vec<Written>)>> {
    let posts = svc.store.events_of_kind(ticket.id, POSTED)?;
    let Some(posted) = posts.last() else {
        return Ok(None);
    };
    let after = posts.iter().rev().nth(1).map_or(0, |e| e.id);
    let mut written: Vec<Written> = Vec::new();
    for event in svc.store.events_of_kind(ticket.id, WRITTEN)? {
        if event.id <= after || event.id >= posted.id || event.run_id != posted.run_id {
            continue;
        }
        let new: Written = serde_json::from_value(event.payload)?;
        written.retain(|w| w.agent != new.agent);
        written.push(new);
    }
    Ok(Some((posted.clone(), written)))
}

/// What the last round that `ticket` posted on `pr` found, as the forge has it:
/// its review, or the comment it went out as, and its comments on lines. None
/// when that round approved without a comment on a line, or none was posted.
/// Amaru does not keep which findings of earlier rounds are still open: whoever
/// takes these over checks each against the code. One call for the feedback,
/// and one for the login when `bot_login` is not set.
pub async fn last_findings(
    svc: &Services,
    ticket: &Ticket,
    pr: &PullRequest,
) -> Result<Vec<Feedback>> {
    let Some((posted, written)) = last_written(svc, ticket)? else {
        return Ok(Vec::new());
    };
    let round: Posted =
        serde_json::from_value(posted.payload).context("cannot read REVIEW_POSTED")?;
    let notes = lines::of_round(&written);
    if round.verdict == Verdict::Approve && notes.is_empty() {
        return Ok(Vec::new());
    }
    let run = posted.run_id.context("the posted review has no run")?;
    let marker = format!("<!-- amaru review {}-{run}-{} -->", ticket.id, round.round);
    let me = svc.reviewing_login().await?;
    let repo = &ticket.pr().context("the review has no pull request")?.repo;
    let all = svc.forge.feedback(repo, pr).await?.feedback;
    let found = all
        .into_iter()
        .filter(|f| f.author.eq_ignore_ascii_case(&me) && of_round(f, &marker, &notes));
    Ok(found.collect())
}

/// Whether `f`, from the reviewing account, is what a round posted: its review
/// (with `marker`), or the first comment of a thread on one of its `notes`.
fn of_round(f: &Feedback, marker: &str, notes: &[LineNote]) -> bool {
    let same =
        |n: &LineNote| f.path.as_deref() == Some(n.path.as_str()) && f.body.trim() == n.body.trim();
    match f.kind {
        FeedbackKind::Review | FeedbackKind::Comment => f.body.contains(marker),
        FeedbackKind::LineComment => {
            let root = f.thread_root.is_none_or(|r| f.id == format!("line-{r}"));
            root && notes.iter().any(same)
        }
        FeedbackKind::FailedCheck | FeedbackKind::Conflict => false,
    }
}

/// What the last round of `ticket` was for. One counts also when its reviewer was
/// blocked, when its workflow did not post the review, or when a person declined
/// it.
fn last_round(svc: &Services, ticket: &Ticket) -> Result<Option<Event>> {
    let store = &svc.store;
    let started = match store.last_event(ticket.id, STARTED)? {
        // An older build does not record it.
        None => store.last_event(ticket.id, READY)?,
        started => started,
    };
    let requested = store.last_event(ticket.id, ROUND)?;
    Ok(started.into_iter().chain(requested).max_by_key(|e| e.id))
}

/// When the review that the pull request of `ticket` waits for from the bot's
/// account was asked for, and whether nothing answered that yet.
async fn request(
    svc: &Services,
    ticket: &Ticket,
    asked: &[String],
) -> Result<(Option<String>, bool)> {
    let at = requested_at(svc, ticket, asked).await?;
    let again = match &at {
        Some(at) => !answered_after(svc, ticket, at)?,
        None => false,
    };
    Ok((at, again))
}

/// Whether someone asked the bot's account for another review of the pull
/// request of `ticket` that nothing answered yet (`answered_after`). `asked` are the
/// logins that the pull request still waits for: GitHub takes one off when it
/// submits a review. A request can stay after that all the same (the review
/// went out as a comment, or a person decided against it), so its time decides,
/// which takes a call that GitHub answers from its cache.
pub async fn asked_again(svc: &Services, ticket: &Ticket, asked: &[String]) -> Result<bool> {
    Ok(request(svc, ticket, asked).await?.1)
}

/// When the review that the pull request of `ticket` still waits for from the
/// bot's account was last asked for.
async fn requested_at(svc: &Services, ticket: &Ticket, asked: &[String]) -> Result<Option<String>> {
    if asked.is_empty() {
        return Ok(None);
    }
    let me = match &svc.settings.daemon.bot_login {
        Some(login) if !svc.reviews_apart() => login.clone(),
        _ => svc
            .reviewing_login()
            .await
            .context("cannot tell whether the bot was asked for a review: set bot_login")?,
    };
    if !asked.iter().any(|l| l.eq_ignore_ascii_case(&me)) {
        return Ok(None);
    }
    let pr = ticket.pr().context("the review has no pull request")?;
    svc.forge
        .review_requested_at(&pr.repo, pr.number, &me)
        .await
}

/// Whether `ticket` was claimed, reviewed or ended after `at`, a time as GitHub
/// writes it: without fractions of a second, or had a round for the request made
/// then. A ticket can end without a review: the operator cancels it, or its
/// workflow asks a person first, who declines. That answers what was asked until
/// then. The end after a posted review does not: it was about that review.
fn answered_after(svc: &Services, ticket: &Ticket, at: &str) -> Result<bool> {
    let seconds = |at: &str| {
        let read = chrono::DateTime::parse_from_rfc3339(at);
        let read = read.with_context(|| format!("cannot read the time '{at}'"))?;
        anyhow::Ok(read.timestamp())
    };
    let at = seconds(at)?;
    let round = svc.store.last_event(ticket.id, ROUND)?;
    let requested = round.as_ref().and_then(|e| e.payload["requested"].as_str());
    if requested.map(seconds).transpose()? == Some(at) {
        return Ok(true);
    }
    let posted = svc.store.last_event(ticket.id, POSTED)?;
    let posted = posted.is_some_and(|p| round.is_none_or(|r| p.id > r.id));
    // Of a ticket that goes on, a new state does not answer a request.
    let ended = (ticket.state.is_terminal() && !posted).then_some("STATE");
    let kinds = ["CLAIMED", ROUND, STARTED, POSTED, "CANCELLED"];
    for kind in kinds.into_iter().chain(ended) {
        let last = svc.store.last_event(ticket.id, kind)?;
        let last = last.map(|e| seconds(&e.at)).transpose()?;
        if last.is_some_and(|last| last > at) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One verdict for all the reviewers: whoever asks for changes decides, and an
/// approval takes everyone.
fn combined(written: &[Written]) -> Verdict {
    let any = |v| written.iter().any(|w| w.verdict == v);
    if any(Verdict::RequestChanges) {
        Verdict::RequestChanges
    } else if any(Verdict::Comment) || written.is_empty() {
        Verdict::Comment
    } else {
        Verdict::Approve
    }
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// What closes the code block that `text` ends in; empty when it ends in none.
fn closing_fence(text: &str) -> String {
    // The indent and the marks of the open block.
    let mut open: Option<(usize, &str)> = None;
    for line in text.lines() {
        // A block can start right after the marker of a list item.
        let code = line.trim_start_matches(|c| " \t-+*.)0123456789".contains(c));
        let Some(mark) = code.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let info = code.trim_start_matches(mark);
        let marks = code.strip_suffix(info).unwrap_or(code);
        match open {
            Some((_, by)) => {
                let closes = marks.starts_with(by) && info.trim().is_empty();
                if closes && line.trim_start() == code {
                    open = None;
                }
            }
            None if marks.len() >= 3 && !(mark == '`' && info.contains(mark)) => {
                open = Some((line.len() - code.len(), marks));
            }
            None => {}
        }
    }
    open.map_or_else(String::new, |(indent, marks)| {
        format!("\n{}{marks}", " ".repeat(indent))
    })
}

/// The start of `text`, at most `limit` characters of it. What follows it does
/// not become part of a code block that the cut leaves open.
fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => {
            let text = text.get(..end).unwrap_or(text);
            format!(
                "{text}{}\n\n_The review is longer than a comment can be; the rest is on Amaru's page._",
                closing_fence(text)
            )
        }
        None => text.to_owned(),
    }
}

/// What a reviewer has to know about a review of its own that was not posted.
fn not_posted(before: &Written) -> String {
    format!(
        "\nYou reviewed commit `{}` before, and that review was not posted, so the author of the pull request has not seen it. It is in `.amaru/context/{EARLIER_FILE}`; directions at the end of this prompt may be about it. Write the whole review again: keep what still holds, and change what the directions ask for.\n",
        before.head
    )
}

/// Remove `file`, which may not be there.
fn remove(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", file.display()))
        }
        _ => Ok(()),
    }
}

/// A round's review before it is posted.
struct Draft<'a> {
    written: &'a [Written],
    round: u32,
    /// The commit the reviewers read.
    head: &'a str,
    /// The pull request has newer commits than that.
    moved: bool,
    marker: &'a str,
    footers: &'a ReviewFooters,
    /// The login that opened the pull request.
    author: &'a str,
}

impl Draft<'_> {
    /// The review with `verdict`. What the reviewers say about single lines
    /// goes next to these lines when `inline`, else in the text.
    fn review(&self, verdict: Verdict, inline: bool) -> NewReview {
        let comments = if inline {
            lines::of_round(self.written)
        } else {
            Vec::new()
        };
        NewReview {
            body: self.body(self.footers.text(verdict, self.author).as_deref(), inline),
            verdict,
            commit: self.head.to_owned(),
            comments,
        }
    }

    /// The text of the review. The project's `footer` comes after all the
    /// reviewers wrote, also when that had to be cut.
    fn body(&self, footer: Option<&str>, inline: bool) -> String {
        let mut out = format!("Amaru's review of `{}`", short(self.head));
        if self.round > 1 {
            out.push_str(&format!(", round {}", self.round));
        }
        if self.moved {
            out.push_str(". Newer commits came while it was written, and it does not cover them");
        }
        out.push_str(".\n\n");
        let text = |w: &Written| {
            if inline {
                w.text.trim().to_owned()
            } else {
                w.whole()
            }
        };
        let texts: Vec<String> = match self.written {
            [only] => vec![text(only)],
            all => all
                .iter()
                .map(|w| format!("## {}\n\n{}", w.name, text(w)))
                .collect(),
        };
        let footer = footer.map_or_else(String::new, |f| format!("\n\n---\n\n{f}"));
        let room = MAX_REVIEW.saturating_sub(footer.chars().count());
        out.push_str(&cut(&texts.join("\n\n"), room));
        out.push_str(&footer);
        out.push_str(&format!("\n\n{}", self.marker));
        out
    }
}

/// Whether the forge refused the verdict, rather than the review: GitHub takes
/// neither from the pull request's author, nor an approval from an account the
/// repository does not let approve.
fn refuses_verdict(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>()
        .is_some_and(|r| matches!(r.status, 403 | 422))
}

/// Whether the forge will not take the request however often it is sent.
fn refuses_request(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>().is_some_and(|r| r.status == 422)
}

impl Job<'_> {
    /// The pull request this ticket reviews: a review ticket records it when
    /// it is claimed.
    fn reviewed(&self) -> Result<PrRef> {
        self.ticket.pr().context("the review has no pull request")
    }

    /// Read the pull request and start the workflow its labels pick for a
    /// review, or the built-in one. Nothing is announced: the review itself is
    /// what its author hears.
    pub(super) async fn prepare_review(&mut self) -> Result<State> {
        let pull = self.read_pull().await?;
        if !pull.open {
            return Ok(State::Cancelled);
        }
        let name = format!("{}review-{}", self.project.branch_prefix, pull.number);
        // It names the worktree; there is no such branch.
        self.ticket.branch = Some(name);
        self.ticket.reason = None;
        if self.svc.store.active_run(self.ticket.id)?.is_none() {
            // A person who declines this round decides on this commit only.
            let round = json!({ "head": pull.head_sha, "because": "claim" });
            self.svc.store.together(|| {
                self.start_new(&pull.labels)?;
                self.event(ROUND, &round)
            })?;
        }
        Ok(State::Preparing)
    }

    /// The pull request as it is now; the ticket takes its text and base.
    async fn read_pull(&mut self) -> Result<Pull> {
        let PrRef { repo, number } = self.reviewed()?;
        let pull = self.svc.forge.pull(&repo, number).await?;
        self.ticket.title.clone_from(&pull.title);
        self.ticket.body.clone_from(&pull.body);
        self.ticket.base = Some(pull.base_ref.clone());
        Ok(pull)
    }

    /// Put the worktree on the commit this step reviews, and say which: the one
    /// the steps before it in this round reviewed, else the newest.
    async fn read_round_head(&mut self, round: &Round, me: &Visit) -> Result<String> {
        match round.head_before(me) {
            Some(head) => {
                self.read_commit(head).await?;
                Ok(head.to_owned())
            }
            None => self.read_pull_head().await,
        }
    }

    /// Put the worktree on the pull request's newest commit, and say which.
    pub(super) async fn read_pull_head(&mut self) -> Result<String> {
        let (target, number) = (self.target(), self.reviewed()?.number);
        self.log(&format!("fetching pull request #{number}"));
        let head = self.svc.workspace.fetch_pull(&target, number).await?;
        self.read_commit(&head).await?;
        Ok(head)
    }

    /// Put the worktree on `head`, without what an earlier turn left there.
    async fn read_commit(&mut self, head: &str) -> Result<()> {
        let name = self.ticket.branch.clone().context("ticket has no branch")?;
        let (target, base) = (self.target(), self.base_ref()?);
        let workspace = &self.svc.workspace;
        let path = workspace.detached(&target, &name, head, &base).await?;
        self.ticket.worktree = Some(path);
        Ok(())
    }

    /// The review step: each reviewer in turn, or only the one the step names,
    /// reads the pull request as it is now. What they found, in a line each.
    pub(super) async fn review_pull(&mut self, named: Option<&str>) -> Result<String> {
        self.reviews_a_pull()?;
        let pull = self.read_pull().await?;
        self.save()?;
        if !pull.open {
            // The post step sees it too, and the wait after it ends the ticket,
            // or starts another round when the pull request was opened again.
            self.event(ROUND, &json!({ "head": null, "because": "closed" }))?;
            return Ok("The pull request is not open any more.".into());
        }
        self.take_directions()?;
        let me = self.visit()?;
        let mut round = self.round()?;
        round.go_back_to(&me);
        let head = self.read_round_head(&round, &me).await?;
        self.save()?;
        self.event(STARTED, &json!({ "head": head }))?;
        Box::pin(self.write_pull_context(&pull)).await?;
        let agents = self.svc.step_reviewers(self.project, &self.ticket, named)?;
        let found = self.reviews_by(&agents, (&round, &me), &head);
        let found = Box::pin(found).await?;
        self.event(READY, &serde_json::to_value(Ready { head, agents })?)?;
        Ok(found.join("\n"))
    }

    /// What each of `agents` found about `head`, in a line each. One that did
    /// its part of the step `me` in this round does not repeat its turn.
    async fn reviews_by(
        &mut self,
        agents: &[String],
        (round, me): (&Round, &Visit),
        head: &str,
    ) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for agent in agents {
            let mut done = round.written_by(me).iter();
            let done = done.find(|w| w.head == head && w.agent == *agent);
            let review = match done {
                Some(done) => done.clone(),
                None => {
                    let before = round.dropped(me, agent);
                    let prompt = self.reviewer_prompt(head, before, round.directions())?;
                    self.read_commit(head).await?;
                    self.write_earlier(before)?;
                    Box::pin(self.reviewer_turn(agent, &prompt, head)).await?
                }
            };
            found.push(format!("{}: {}", review.name, review.summary));
        }
        Ok(found)
    }

    /// Stop a workflow that uses the review steps for something else than the
    /// review of a pull request.
    fn reviews_a_pull(&self) -> Result<()> {
        if self.ticket.goal() == Goal::Review {
            return Ok(());
        }
        Err(blocked(
            "this workflow reviews pull requests, and the ticket is not a pull request to \
             review: it needs another workflow",
        ))
    }

    /// Give the next reviewer what it wrote `before`, and no one else's.
    fn write_earlier(&self, before: Option<&Written>) -> Result<()> {
        let file = ensure_dir(&self.worktree()?)?.join(EARLIER_FILE);
        // An earlier turn can have left a link there, which a write would follow.
        remove(&file)?;
        let Some(before) = before else { return Ok(()) };
        std::fs::write(&file, before.whole())
            .with_context(|| format!("cannot write {EARLIER_FILE}"))
    }

    /// One reviewer's turn, in a session of its own, in the worktree as it is.
    async fn reviewer_turn(&mut self, agent: &str, prompt: &str, head: &str) -> Result<Written> {
        let name = self.reviewer_name(agent)?;
        remove(&self.worktree()?.join(REVIEW_FILE))?;
        let review = self.review_turn(agent, prompt).await?;
        let summary = review.report.summary.trim().to_owned();
        let whole = lines::listed(&review.text, &review.comments);
        if let Some(secret) = self.svc.secret_in(&format!("{summary}\n{whole}"))? {
            self.event(HELD_BACK, &json!({ "name": name, "secret": secret }))?;
            self.log(&format!("{name}'s review holds the value of {secret}"));
            // The author of the pull request reads this too: it does not say
            // which secret the agent could reach.
            return Err(blocked(format!(
                "{name}'s review holds a secret, so it was not posted; the ticket's events on Amaru's page name the secret, which has to be replaced"
            )));
        }
        if review.report.outcome != StepOutcome::Completed {
            return Err(blocked(format!("{name} could not review: {summary}")));
        }
        let (text, comments) = self.on_lines(&review.text, review.comments, head).await?;
        let written = Written {
            agent: agent.to_owned(),
            name,
            head: head.to_owned(),
            verdict: review.verdict,
            summary,
            text,
            comments,
        };
        self.event(WRITTEN, &serde_json::to_value(&written)?)?;
        Ok(written)
    }

    /// Sort out which of a reviewer's `comments` can go next to their lines.
    async fn on_lines(
        &self,
        text: &str,
        comments: Vec<LineNote>,
        head: &str,
    ) -> Result<(String, Vec<LineNote>)> {
        if comments.is_empty() {
            return Ok((text.to_owned(), comments));
        }
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        let shown = self.svc.workspace.shown(&worktree, &base, head).await;
        // Going on is safe: when GitHub refuses a comment, all of them go in
        // the text of the review.
        let shown = shown.inspect_err(|e| {
            self.log(&format!("cannot tell which lines the diff shows: {e:#}"));
        });
        Ok(lines::sorted(text, comments, shown.ok().as_ref()))
    }

    /// How people know a reviewer: its profile's name, else its runtime's.
    pub(super) fn reviewer_name(&self, agent: &str) -> Result<String> {
        let resolved = self.svc.resolve(agent)?;
        Ok(resolved.profile.map_or(resolved.runtime, |p| p.name))
    }

    /// Keep the pending guidance with the round, so that it still reaches a
    /// reviewer whose turn starts after a failure or a restart.
    fn take_directions(&self) -> Result<()> {
        let guidance = self.pending_guidance()?;
        let mut texts: Vec<String> = self.sent_back_with()?.into_iter().collect();
        if !guidance.is_empty() {
            texts.push(directions(&guidance));
        }
        if texts.is_empty() {
            return Ok(());
        }
        self.svc.store.together(|| {
            // In this order: the round has the guidance from here on, whatever
            // becomes of a turn (`Store::interrupted_guidance`).
            self.deliver(&guidance)?;
            self.event(DIRECTED, &json!({ "text": texts.join(BETWEEN) }))
        })
    }

    /// What the person said who rejected the review and so sent the run back to
    /// this step. None once the step recorded it.
    fn sent_back_with(&self) -> Result<Option<String>> {
        let (_, step) = self.step.context("no workflow step runs")?;
        let recorded = |e: &Event| e.kind == DIRECTED && e.step_id == Some(step);
        if self.run_events()?.iter().any(recorded) {
            return Ok(None);
        }
        let store = &self.svc.store;
        let from = store.step(step)?.and_then(|s| s.from_step);
        let from = from.map(|id| store.step(id)).transpose()?.flatten();
        let outputs = from.and_then(|s| s.outcome).map(|o| o.outputs);
        let rejected = outputs.filter(|o| o.get("approved") == Some(&json!(false)));
        let comment = rejected.and_then(|o| Some(o.get("comment")?.as_str()?.trim().to_owned()));
        Ok(comment.filter(|c| !c.is_empty()))
    }

    /// The prompt of a reviewer: what it wrote `before` its step started
    /// over, and the `directions` given in this round.
    fn reviewer_prompt(
        &self,
        head: &str,
        before: Option<&Written>,
        directions: &[String],
    ) -> Result<String> {
        let mut vars = self.issue_vars();
        vars.push(("head".into(), head.to_owned()));
        let earlier = self.earlier_round(head)? + &before.map(not_posted).unwrap_or_default();
        vars.push(("earlier".into(), earlier));
        let prompt = self.svc.prompts.text("review_pr", &as_refs(&vars));
        Ok(directed(prompt, &directions.join(BETWEEN)))
    }

    /// What a later round has to know about the one before; empty in the first.
    /// A round that only the author's answers started, on the same commit, is
    /// about them; one a person asked for reviews the whole change again.
    fn earlier_round(&self, head: &str) -> Result<String> {
        let Some((last, _)) = self.last_posted()? else {
            return Ok(String::new());
        };
        let before = &last.head;
        let round = self.svc.store.last_event(self.ticket.id, ROUND)?;
        let answered = round.is_some_and(|r| r.payload["because"] == "replies");
        if answered && before == head {
            return Ok(format!(
                "\nThis is round {}. The review of round {}, about this same commit `{head}`, is in `.amaru/context/pr-reviews.md` with what its author answered in its threads: no commit is new since. For each finding the author answered, say whether the answer settles it, and why not when it does not. Do not repeat a finding that its author gave a good reason to leave, and do not review the rest of the change again.\n",
                last.round + 1,
                last.round,
            ));
        }
        let file = match self.context_files.iter().any(|f| f == SINCE_FILE) {
            true => format!(", which is also in `.amaru/context/{SINCE_FILE}`,"),
            false => String::new(),
        };
        Ok(format!(
            "\nThis is round {}. The review of round {}, about commit `{before}`, is in `.amaru/context/pr-reviews.md` with what its author answered. Check first whether its findings were fixed (`git diff {before} {head}`{file} shows what changed since, unless the branch was rebased), and say which are still open. Then review what is new. Do not repeat a finding that was fixed, or that its author gave a good reason to leave.\n",
            last.round + 1,
            last.round,
        ))
    }

    /// Screen the pull request, and write what a reviewer reads besides the
    /// code: the reviews and comments so far, and the issues it names. A comment
    /// or issue the guard rejects is left out.
    async fn write_pull_context(&mut self, pull: &Pull) -> Result<()> {
        let text = format!("{}\n\n{}", pull.title, pull.body);
        self.screen_or_block(GuardInput::Review, "the pull request", &text)
            .await?;
        let PrRef { repo, number } = self.reviewed()?;
        let pr = self.svc.forge.pr(&repo, number).await?;
        let mut feedback = self.svc.forge.feedback(&repo, &pr).await?.feedback;
        feedback.retain(|f| f.kind != FeedbackKind::FailedCheck);
        self.note_read(&feedback, &pr.author).await?;
        let what = |f: &Feedback| format!("{:?} `{}` by {}", f.kind, f.id, f.author);
        let feedback =
            Box::pin(self.keep_passed(GuardInput::Review, feedback, what, |f| f.body.as_str()))
                .await?;
        // Another tracker's issues are not what `#12` means here.
        let refs = match self.project.provider().kind() {
            Kind::GitHub => super::context::find_references(&pull.body, &[], pull.number),
            _ => Vec::new(),
        };
        Box::pin(self.write_pull_files(&pr, &feedback, &refs)).await?;
        let before = self.last_posted()?.map(|(last, _)| last.head);
        Box::pin(self.write_change(before.as_deref())).await
    }

    /// Remember the answers of the pull request's `author` to the review in
    /// `feedback`, which this round reads: they start no other round, also
    /// those the guard leaves out. Those written from here on do.
    async fn note_read(&mut self, feedback: &[Feedback], author: &str) -> Result<()> {
        // Logged when unknown: then nothing reads as an answer.
        let me = known_login(self.svc, &self.ticket)
            .await
            .unwrap_or_default();
        let read = replies_of(feedback, author, &me);
        let read: Vec<String> = read.into_iter().map(|f| f.id.clone()).collect();
        if read
            .iter()
            .all(|id| self.ticket.review_quiet.offered.contains(id))
        {
            return Ok(());
        }
        offer_replies(&mut self.ticket, &read);
        self.save()
    }

    /// What this round did so far, from the events of the run.
    fn round(&self) -> Result<Round> {
        let (run, _) = self.step.context("no workflow step runs")?;
        let store = &self.svc.store;
        let steps = store.steps(run)?;
        let run = store.run(run)?.context("the run is gone")?;
        let graph = super::run_graph(self.svc, &run)?;
        // A wait for new commits ends the round, also one that posted nothing.
        let waited = |s: &&StepRun| {
            let node = graph.node(&s.node);
            s.status == StepStatus::Done
                && node.is_some_and(|n| n.kind.action() == Some(SystemAction::AwaitReview))
        };
        let since = steps.iter().filter(waited).map(|s| s.id).max();
        let mut round = Round::default();
        for event in self.run_events()? {
            let mut steps = steps.iter().filter(|s| Some(s.id) > since);
            let step = steps.find(|s| Some(s.id) == event.step_id);
            if let Some(step) = step {
                round.add(&Visit::of(step), event)?;
            }
        }
        Ok(round)
    }

    /// The visit of the step that runs now.
    fn visit(&self) -> Result<Visit> {
        let (_, step) = self.step.context("no workflow step runs")?;
        let step = self.svc.store.step(step)?.context("the step is gone")?;
        Ok(Visit::of(&step))
    }

    fn run_events(&self) -> Result<Vec<Event>> {
        let run = self.step.map(|(run, _)| run);
        self.svc.store.events_where(self.ticket.id, 0, run)
    }

    /// The last review this run posted, and the step that did.
    fn last_posted(&self) -> Result<Option<(Posted, Option<i64>)>> {
        let (run, _) = self.step.context("no workflow step runs")?;
        let last = self.svc.store.last_run_event(self.ticket.id, run, POSTED)?;
        let Some(event) = last else { return Ok(None) };
        let posted = serde_json::from_value(event.payload).context("cannot read REVIEW_POSTED")?;
        Ok(Some((posted, event.step_id)))
    }

    /// The review this step posted before the daemon stopped, too early to
    /// record that the step ended.
    fn posted_here(&self) -> Result<Option<Posted>> {
        let Some((posted, Some(by))) = self.last_posted()? else {
            return Ok(None);
        };
        let by = self.svc.store.step(by)?.map(|s| Visit::of(&s));
        Ok((by == Some(self.visit()?)).then_some(posted))
    }

    /// The post step: one review with what every reviewer wrote. It decides on
    /// the pull request only when the project lets it (`pr_review.verdict`), and
    /// only about the commit it has now.
    pub(super) async fn post_review(&mut self) -> Result<PostEnd> {
        self.reviews_a_pull()?;
        if let Some(done) = self.posted_here()? {
            return Ok(self.post_end(&done));
        }
        let round = self.last_posted()?.map_or(1, |(p, _)| p.round + 1);
        let pull = self.read_pull().await?;
        if !pull.open {
            // The wait that follows ends the ticket as merged or closed.
            return Ok(PostEnd {
                verdict: Verdict::Comment,
                round,
                more: true,
            });
        }
        let Some((head, written)) = self.round()?.ready() else {
            return Err(blocked(
                "there is no review to post: no step before this one reviewed the pull request",
            ));
        };
        let sent = self.post_round(&pull, &written, round, &head).await?;
        self.end_round(&Posted {
            round,
            head,
            verdict: sent.verdict,
            url: sent.url,
            lines: Some(sent.lines),
        })
    }

    fn end_round(&self, posted: &Posted) -> Result<PostEnd> {
        self.event(POSTED, &serde_json::to_value(posted)?)?;
        self.log(&format!("posted the review of round {}", posted.round));
        Ok(self.post_end(posted))
    }

    const fn post_end(&self, posted: &Posted) -> PostEnd {
        PostEnd {
            verdict: posted.verdict,
            round: posted.round,
            more: self.project.pr_review.max_rounds.allows_after(posted.round),
        }
    }

    /// The verdict to send: a decision only when the project lets it, and never
    /// on a pull request of the account that posts it (`own`) or on commits that
    /// were not read.
    fn round_verdict(&self, written: &[Written], moved: bool, own: bool) -> Verdict {
        if self.project.pr_review.verdict && !own && !moved {
            combined(written)
        } else {
            Verdict::Comment
        }
    }

    /// Post what the reviewers wrote about `head`; the verdict it went out with.
    async fn post_round(
        &self,
        pull: &Pull,
        written: &[Written],
        round: u32,
        head: &str,
    ) -> Result<Sent> {
        let moved = pull.head_sha != head;
        let own = self.svc.reviews_own(pull).await?;
        let verdict = self.round_verdict(written, moved, own);
        let (run, _) = self.step.context("no workflow step runs")?;
        let marker = format!("<!-- amaru review {}-{run}-{round} -->", self.ticket.id);
        let draft = Draft {
            written,
            round,
            head,
            moved,
            marker: &marker,
            footers: &self.project.pr_review.footers,
            author: &pull.author,
        };
        if let Some(there) = self.posted_before(head, &marker).await? {
            return Ok(Sent::only(there));
        }
        match self.submit(&draft, verdict).await {
            Err(e) if moved && refuses_request(&e) => {
                self.log(&format!("the review was refused, commenting: {e:#}"));
                let review = draft.review(verdict, false);
                self.comment_instead(&review.body, &marker).await?;
                Ok(Sent::only(Verdict::Comment))
            }
            sent => sent,
        }
    }

    /// Put the review on the conversation. For when the author replaced the
    /// commit it is about and the forge does not know that one as part of the
    /// pull request any more: on the newest one it would speak of code nobody
    /// read.
    async fn comment_instead(&self, body: &str, marker: &str) -> Result<()> {
        self.event(POSTING, &json!({ "marker": marker, "comment": true }))?;
        let PrRef { repo, number } = self.reviewed()?;
        let body = self
            .svc
            .redact_outgoing(&self.ticket, "pull request comment", body)?;
        self.svc
            .review_forge()
            .comment_on_pr(&repo, number, &body)
            .await
    }

    /// The verdict of this round's review when a try the daemon did not hear
    /// back from did post it. Only what its own account wrote counts: anyone can
    /// copy the marker into a comment.
    async fn posted_before(&self, head: &str, marker: &str) -> Result<Option<Verdict>> {
        let last = self.svc.store.last_event(self.ticket.id, POSTING)?;
        let Some(tried) = last.filter(|e| e.payload["marker"] == marker) else {
            return Ok(None);
        };
        let PrRef { repo, number } = self.reviewed()?;
        let repo = repo.as_str();
        let forge = &self.svc.forge;
        let me = self.svc.reviewing_login().await?;
        let mine =
            |author: &str, body: &str| author.eq_ignore_ascii_case(&me) && body.contains(marker);
        let there = forge.submitted_reviews(repo, number).await?;
        let mut there = there.iter();
        if let Some(r) = there.find(|r| r.commit == head && mine(&r.author, &r.body)) {
            return Ok(Some(r.verdict));
        }
        if tried.payload["comment"] != true {
            return Ok(None);
        }
        let pr: PullRequest = forge.pr(repo, number).await?;
        let there = forge.feedback(repo, &pr).await?.feedback;
        let commented = there
            .iter()
            .any(|f| f.kind == FeedbackKind::Comment && mine(&f.author, &f.body));
        Ok(commented.then_some(Verdict::Comment))
    }

    /// Submit the review, or the same one as a comment when the forge refuses
    /// its verdict. The verdict it was taken with.
    async fn submit(&self, draft: &Draft<'_>, verdict: Verdict) -> Result<Sent> {
        self.event(POSTING, &json!({ "marker": draft.marker }))?;
        match self.submit_as(draft, verdict).await {
            Err(e) if verdict != Verdict::Comment && refuses_verdict(&e) => {
                let error = format!("{e:#}");
                self.log(&format!("the verdict was refused, commenting: {error}"));
                let payload = json!({ "verdict": verdict, "error": error });
                self.event("REVIEW_VERDICT_REFUSED", &payload)?;
                let (url, lines) = self.submit_as(draft, Verdict::Comment).await?;
                Ok(Sent {
                    verdict: Verdict::Comment,
                    url,
                    lines,
                })
            }
            sent => sent.map(|(url, lines)| Sent {
                verdict,
                url,
                lines,
            }),
        }
    }

    /// Submit the review with its comments next to their lines. The forge
    /// refuses all of it for one line it does not show, and does not say
    /// which: then the comments go in the text.
    /// Its web page, and how many comments are next to their lines.
    async fn submit_as(
        &self,
        draft: &Draft<'_>,
        verdict: Verdict,
    ) -> Result<(Option<String>, usize)> {
        let PrRef { repo, number } = self.reviewed()?;
        let repo = repo.as_str();
        let forge = self.svc.review_forge();
        let review = draft.review(verdict, true);
        match forge.submit_review(repo, number, &review).await {
            Err(e) if !review.comments.is_empty() && refuses_request(&e) => {
                self.log(&format!(
                    "the review was refused, trying without comments on lines: {e:#}"
                ));
                let review = draft.review(verdict, false);
                Ok((forge.submit_review(repo, number, &review).await?, 0))
            }
            sent => Ok((sent?, review.comments.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_review_is_cut_before_its_footer() {
        let start = "Wrong:\n\n```rust\n";
        let written = Written {
            agent: "claude".into(),
            name: "claude".into(),
            head: "abcdef123".into(),
            verdict: Verdict::Approve,
            summary: String::new(),
            text: format!("{start}{}\n```\n", "let x = 1;\n".repeat(MAX_REVIEW / 10)),
            comments: Vec::new(),
        };
        let footers = ReviewFooters::default();
        let draft = Draft {
            written: &[written],
            round: 2,
            head: "abcdef123",
            moved: true,
            marker: "<!-- m -->",
            footers: &footers,
            author: "ann",
        };
        let body = draft.body(Some("Your turn, @ann"), true);
        assert!(body.chars().count() < 65_536, "GitHub takes it");
        let (review, end) = body.split_once("\n```\n\n_The review is longer").unwrap();
        assert!(review.contains(start));
        assert!(
            end.ends_with("page._\n\n---\n\nYour turn, @ann\n\n<!-- m -->"),
            "{end}"
        );
    }

    #[test]
    fn closes_only_a_code_block_that_is_open() {
        for (text, close) in [
            ("plain `code", ""),
            ("```rust\nx\n```\nafter", ""),
            ("```rust\nx", "\n```"),
            ("```rust\nx\n``", "\n```"),
            ("```inline``` text", ""),
            ("~~~\n```\nx", "\n~~~"),
            ("````md\n```\nx\n```\n", "\n````"),
            ("```\n- ```\nx", "\n```"),
            ("1. ```sh\n   x", "\n   ```"),
            ("- ```sh\n  x\n  ```\nafter", ""),
        ] {
            assert_eq!(closing_fence(text), close, "{text:?}");
        }
    }
}
