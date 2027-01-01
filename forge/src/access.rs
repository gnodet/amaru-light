//! What an account may do where a project needs it: the repository, the one it
//! pushes to, the one its issues are in, and its tracker. The daemon and Runtime
//! say the same about it.
//!
//! [`check`] asks GitHub one to four times: the repository, the fork, the
//! repository of the issues, and who the account is. Not for every turn.

use super::{Forge, Refused, Rights, TicketSource, provider::Account};
use anyhow::Result;

/// How a finding came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// Works, and needs a look.
    Warning,
    /// Work on the project fails until it is fixed.
    Failed,
}

/// One thing that a project needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// `github:repo`, `github:push`, `github:bot`, `github:issues`,
    /// `github:rights`, or the id of the tracker's account, such as `jira`.
    pub id: &'static str,
    pub label: String,
    pub outcome: Outcome,
    /// It can have several lines; the first one says what matters.
    pub detail: String,
}

impl Finding {
    fn new(
        id: &'static str,
        label: impl Into<String>,
        outcome: Outcome,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            outcome,
            detail: detail.into(),
        }
    }
}

/// What a project does on GitHub that needs rights there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uses {
    /// The repository of the project, `owner/name`.
    pub repo: String,
    /// Where it pushes, when that is not `repo`.
    pub fork: Option<String>,
    /// The repository whose issues it labels, which can be `repo`. `None` when
    /// its tracker has no labels.
    pub issues: Option<String>,
    /// It labels the pull requests of others, which it reviews.
    pub labels_pulls: bool,
    /// It asks reviewers to look again.
    pub asks_again: bool,
    /// Where it claims each issue with a ref (`intake.shared_claims`), which
    /// needs write access there: `repo`, or `None` when it shares no claims.
    pub claims_in: Option<String>,
}

impl Uses {
    /// The repository of the issues, when it is another one.
    fn elsewhere(&self) -> Option<&str> {
        let issues = self.issues.as_deref()?;
        (!issues.eq_ignore_ascii_case(&self.repo)).then_some(issues)
    }
}

/// What `forge` answered about the account's rights on a repository.
type Access = Result<Option<Rights>>;

/// What [`check`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub findings: Vec<Finding>,
    /// The rights on the repositories that the project works in, as far as
    /// GitHub told them. The fork is not among them.
    pub rights: Vec<(String, Rights)>,
}

impl Found {
    /// Ask for the rights on `repo`, and keep them.
    async fn learn(&mut self, forge: &dyn Forge, repo: &str) -> Access {
        let access = forge.repo_access(repo).await;
        if let Ok(Some(rights)) = access {
            self.rights.push((repo.to_owned(), rights));
        }
        access
    }
}

/// The rights in an answer; `None` when it gives none.
fn known(access: &Access) -> Option<Rights> {
    access.as_ref().ok().copied().flatten()
}

/// Everything that `uses` needs on GitHub. `bot` is the account that is meant to
/// do the work.
pub async fn check(forge: &dyn Forge, uses: &Uses, bot: Option<&str>) -> Found {
    let mut found = Found::default();
    let upstream = found.learn(forge, &uses.repo).await;
    let own = known(&upstream);
    found
        .findings
        .push(readable("github:repo", &uses.repo, &upstream));
    found.findings.extend(push(forge, uses, own).await);
    found.findings.extend(claimable(uses, own));
    let mut account = bot.map(str::to_owned);
    if let Some(bot) = bot {
        let login = forge.login().await;
        // The rights are those of the account that the forge acts as.
        if let Ok(login) = &login {
            account = Some(login.clone());
        }
        found.findings.push(is_bot(bot, login));
    }
    let mut issues = None;
    if let Some(repo) = uses.elsewhere() {
        let access = found.learn(forge, repo).await;
        issues = known(&access);
        found
            .findings
            .push(readable("github:issues", repo, &access));
    }
    let lacks = lacking(forge, uses, account, own, issues).await;
    found.findings.extend(lacks);
    found
}

/// Only what is wrong with the rights of the account: which repository cannot be
/// read, and what is not done for lack of rights. It names `account`, or the one
/// that `forge` acts as.
pub async fn missing(forge: &dyn Forge, uses: &Uses, account: Option<String>) -> Vec<Finding> {
    let upstream = forge.repo_access(&uses.repo).await;
    let mut findings = vec![readable("github:repo", &uses.repo, &upstream)];
    let mut issues = None;
    if let Some(repo) = uses.elsewhere() {
        let access = forge.repo_access(repo).await;
        issues = known(&access);
        findings.push(readable("github:repo", repo, &access));
    }
    findings.extend(claimable(uses, known(&upstream)));
    findings.retain(|one| one.outcome != Outcome::Ok);
    findings.extend(lacking(forge, uses, account, known(&upstream), issues).await);
    findings
}

/// Whether the account can read `repo`: the project's own (`github:repo`), or
/// the one its issues are in (`github:issues`).
fn readable(id: &'static str, repo: &str, access: &Access) -> Finding {
    let label = if id == "github:issues" {
        "Issue repository"
    } else {
        "GitHub repository"
    };
    let (outcome, detail) = match access {
        Ok(Some(_)) => (Outcome::Ok, repo.to_owned()),
        Ok(None) => {
            let why = format!("{repo} not found, or the GitHub token cannot see it");
            (Outcome::Failed, why)
        }
        Err(e) => (Outcome::Failed, format!("{e:#}")),
    };
    Finding::new(id, label, outcome, detail)
}

/// Whether the account can push where the project does. `None` when that is the
/// repository itself, and its rights (`own`) are not known: that is said already.
async fn push(forge: &dyn Forge, uses: &Uses, own: Option<Rights>) -> Option<Finding> {
    match &uses.fork {
        Some(fork) => Some(pushable(fork, forge.repo_access(fork).await, true)),
        None => own.map(|rights| pushable(&uses.repo, Ok(Some(rights)), false)),
    }
}

/// Whether the account can push to `to`: the fork, or the repository itself.
fn pushable(to: &str, access: Access, fork: bool) -> Finding {
    let (outcome, detail) = match access.map(|found| found.map(Rights::push)) {
        Ok(Some(true)) => (Outcome::Ok, format!("can push to {to}")),
        Ok(Some(false)) if fork => (Outcome::Failed, format!("cannot push to the fork {to}")),
        Ok(Some(false)) => (
            Outcome::Failed,
            format!("cannot push to {to}: set a fork, or give the bot write access"),
        ),
        Ok(None) => (
            Outcome::Warning,
            format!("the fork {to} does not exist yet: it is created on the first ticket"),
        ),
        Err(e) => (Outcome::Failed, format!("{e:#}")),
    };
    Finding::new("github:push", "Push access", outcome, detail)
}

/// Whether the account may make the claims in the project's repository. `None`
/// when the project shares no claims, or its rights there are not known: that
/// is said already.
fn claimable(uses: &Uses, own: Option<Rights>) -> Option<Finding> {
    let repo = uses.claims_in.as_deref()?;
    let (outcome, detail) = if own?.push() {
        (Outcome::Ok, format!("can claim issues in {repo}"))
    } else {
        let why = format!(
            "intake.shared_claims claims each issue with a ref in {repo}, which needs the \
             Write role there: no work starts until the account has it"
        );
        (Outcome::Failed, why)
    };
    Some(Finding::new(
        "github:claims",
        "Shared claims",
        outcome,
        detail,
    ))
}

/// Whether the account is the configured bot.
pub fn is_bot(bot: &str, login: Result<String>) -> Finding {
    let (outcome, detail) = match login {
        Ok(login) if login.eq_ignore_ascii_case(bot) => (Outcome::Ok, login),
        Ok(login) => (
            Outcome::Warning,
            format!("gh acts as {login}, but the bot login is set to {bot}"),
        ),
        Err(e) => (Outcome::Warning, format!("{e:#}")),
    };
    Finding::new("github:bot", "Bot account", outcome, detail)
}

/// What is not done for lack of triage access on the project's repository
/// (`upstream`) or on the one its issues are in (`issues`). `None` when nothing
/// is missing.
async fn lacking(
    forge: &dyn Forge,
    uses: &Uses,
    account: Option<String>,
    upstream: Option<Rights>,
    issues: Option<Rights>,
) -> Option<Finding> {
    let below = |rights: Option<Rights>| rights.is_some_and(Rights::below_triage);
    let elsewhere = uses.elsewhere().filter(|_| below(issues));
    let own_issues = uses.issues.is_some() && uses.elsewhere().is_none();
    let own_labels = below(upstream) && (own_issues || uses.labels_pulls);
    let reviews = below(upstream) && uses.asks_again;
    let labels = own_labels || elsewhere.is_some();
    let what = left_out(labels, reviews)?;
    let own = (own_labels || reviews).then_some(uses.repo.as_str());
    let repos: Vec<&str> = own.into_iter().chain(elsewhere).collect();
    let account = match account {
        Some(known) => known,
        // The warning is worth showing without the name.
        None => forge
            .login()
            .await
            .unwrap_or_else(|_| "the GitHub account".to_owned()),
    };
    let grant = if labels { GRANT_LABELS } else { GRANT };
    let detail = format!(
        "{account} has only read access to {}, so Amaru {what} there: {grant}",
        repos.join(" and ")
    );
    let label = "Labels and review requests";
    let id = "github:rights";
    Some(Finding::new(id, label, Outcome::Warning, detail))
}

/// What Amaru does not do without the rights to label or to ask for reviews.
const fn left_out(labels: bool, reviews: bool) -> Option<&'static str> {
    match (labels, reviews) {
        (true, true) => Some("adds no labels and does not ask reviewers to look again"),
        (true, false) => Some("adds no labels"),
        (false, true) => Some("does not ask reviewers to look again"),
        (false, false) => None,
    }
}

const GRANT: &str = "grant it triage access";
/// The labels too: creating one, as the first use of it does, needs write.
const GRANT_LABELS: &str = "grant it triage access and create the labels amaru:working and \
                            amaru:blocked, or grant it write access";

/// Whether the tracker of `repo` lets `account` in. `source` is what reaches it.
pub async fn tracker(source: &dyn TicketSource, repo: &str, account: &Account<'_>) -> Finding {
    let (outcome, detail) = match source.check_access(repo).await {
        Ok(Some(text)) => (Outcome::Ok, text),
        Ok(None) => (
            Outcome::Warning,
            format!("the {} tracker is not loaded", account.tracker),
        ),
        Err(e) => (Outcome::Failed, format!("{e:#}")),
    };
    Finding::new(account.id, account.label(), outcome, detail)
}

/// Whether GitHub knows the account at all: `login` is what it said.
pub fn signed_in(login: Result<String>) -> Finding {
    let (outcome, detail) = match login {
        Ok(login) => (Outcome::Ok, format!("signed in to GitHub as {login}")),
        Err(e) if is_of_app(&e) => (
            Outcome::Warning,
            "GitHub takes the token, which is that of an app, and does not say whose it is"
                .to_owned(),
        ),
        Err(e) => (Outcome::Failed, format!("{e:#}")),
    };
    Finding::new("github", "GitHub", outcome, detail)
}

/// Whether GitHub took the token of an app, which is no user. It also answers
/// 403 to a used up rate limit and to a suspended account.
fn is_of_app(error: &anyhow::Error) -> bool {
    let refused = error.chain().find_map(|e| e.downcast_ref::<Refused>());
    refused.is_some_and(|refused| {
        let says = "Resource not accessible by integration";
        refused.status == 403 && refused.message.contains(says)
    })
}

#[cfg(test)]
mod tests;
