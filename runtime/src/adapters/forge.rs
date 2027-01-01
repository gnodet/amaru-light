//! GitHub through `gh`, and Jira. What an account may do is decided in
//! `amaru-forge`, so Runtime and the daemon say the same.

use super::programs::FindSecret;
use crate::domain::{
    Answer, Diagnosis, Forge, Issues, JiraProject, Needs, Refusal, SecretName, Status,
};
use amaru_forge::{
    Forge as _, IssueProvider as _,
    access::{self, Finding, Outcome, Uses},
    github::{GhCli, GitHub, Refused},
    jira::{Auth, Jira, JiraSettings},
    provider::JiraIssues,
};
use amaru_support::{http::HttpClient, process, without_emails};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// The secret with the token for GitHub. Without it, `gh` signs in as it does
/// for the user that runs Runtime.
const GITHUB_TOKEN: &str = "GH_TOKEN";

/// How long GitHub may take for one answer.
const LIMIT: Duration = Duration::from_secs(20);

/// Asks GitHub and Jira, with the secrets of Runtime.
#[derive(Clone)]
pub struct Forges {
    /// The GitHub CLI, on the PATH of Runtime or a path.
    pub gh: String,
    pub http: Arc<dyn HttpClient>,
    pub secret: FindSecret,
}

impl Forges {
    async fn token(&self, name: &str) -> Result<Option<String>, Refusal> {
        let Some(name) = SecretName::new(name) else {
            return Ok(None);
        };
        let found = (self.secret)(&name).await?;
        Ok(found.map(|value| value.reveal().to_owned()))
    }

    /// GitHub as the account of the secret, read each time: a person can change
    /// it at any time.
    async fn github(&self) -> Result<GitHub, Refusal> {
        let token = self.token(GITHUB_TOKEN).await?;
        let env = token.map(|token| (GITHUB_TOKEN.to_owned(), token));
        let gh = GhCli::new(self.gh.clone())
            .with_env(BTreeMap::from_iter(env))
            .within(LIMIT);
        Ok(GitHub::with_api(Arc::new(gh)))
    }

    /// What a person can do when GitHub did not say who the account is. `None`
    /// when that has nothing to do with the sign-in.
    fn help(&self, error: &anyhow::Error) -> Option<String> {
        if process::find(&self.gh, std::env::var_os("PATH").as_deref()).is_none() {
            return Some("install the GitHub CLI, https://cli.github.com".to_owned());
        }
        let refused = error.chain().find_map(|e| e.downcast_ref::<Refused>());
        let other = refused.is_some_and(|refused| refused.status != 401);
        if other || process::is_unreachable(error) || process::is_out_of_time(error) {
            return None;
        }
        Some(format!(
            "set the secret {GITHUB_TOKEN}, or run `gh auth login` as the user that runs Runtime"
        ))
    }

    /// Whether Jira answers, and to whom.
    async fn jira(&self, repository: &str, of: &JiraProject) -> Result<Diagnosis, Refusal> {
        let token = self.token(&of.secret).await?;
        let is_known = token.is_some();
        let (settings, auth) = (settings_of(of), auth(token, of.user.as_ref()));
        let source = Jira::with_auth(settings.clone(), Arc::clone(&self.http), auth);
        let issues = JiraIssues(&settings);
        let Some(account) = issues.account() else {
            return Err(Refusal::Failed("Jira without an account".into()));
        };
        let mut found = shown(&access::tracker(&source, repository, &account).await);
        if !is_known {
            let why = format!("there is no secret {}: set it to sign in", of.secret);
            found.detail = format!("{why}. {}", found.detail);
            if found.status == Status::Ok {
                found.status = Status::Warning;
            }
        }
        Ok(found)
    }
}

fn auth(token: Option<String>, user: Option<&String>) -> Auth {
    match (token, user.cloned()) {
        (None, _) => Auth::Anonymous,
        (Some(token), None) => Auth::Bearer(token),
        (Some(token), Some(user)) => Auth::Basic { user, token },
    }
}

fn settings_of(project: &JiraProject) -> JiraSettings {
    JiraSettings {
        url: project.url.clone(),
        project: project.key.clone(),
        token_env: project.secret.clone(),
        user: project.user.clone(),
        jql: None,
        comment: project.comments,
        trusted_users: Vec::new(),
    }
}

impl Forge for Forges {
    fn signed_in(&self) -> Answer<'_, Diagnosis> {
        Box::pin(async move {
            let login = self.github().await?.login().await;
            let help = login.as_ref().err().and_then(|e| self.help(e));
            let mut found = shown(&access::signed_in(login));
            (found.id, found.label) = ("forge".to_owned(), "Forge access".to_owned());
            if let (Status::Failed, Some(help)) = (found.status, help) {
                found.detail = format!("{}: {help}", found.detail);
            }
            Ok(found)
        })
    }

    fn reach<'a>(&'a self, needs: &'a Needs) -> Answer<'a, Vec<Diagnosis>> {
        Box::pin(async move {
            let github = self.github().await?;
            let found = access::check(&github, &uses(needs), needs.bot.as_deref()).await;
            let mut all: Vec<Diagnosis> = found.findings.iter().map(shown).collect();
            if let Issues::Jira(jira) = &needs.issues {
                all.push(Box::pin(self.jira(&needs.repository, jira)).await?);
            }
            Ok(all)
        })
    }
}

fn uses(needs: &Needs) -> Uses {
    Uses {
        repo: needs.repository.clone(),
        fork: needs.fork.clone(),
        issues: match &needs.issues {
            Issues::Here => Some(needs.repository.clone()),
            Issues::Of(other) => Some(other.clone()),
            Issues::Jira(_) => None,
        },
        labels_pulls: needs.labels_pulls,
        asks_again: needs.asks_again,
        // Runtime shares no claims between installations yet.
        claims_in: None,
    }
}

/// A finding in the words of Runtime: its first line, without an address.
fn shown(found: &Finding) -> Diagnosis {
    let status = match found.outcome {
        Outcome::Ok => Status::Ok,
        Outcome::Warning => Status::Warning,
        Outcome::Failed => Status::Failed,
    };
    let detail = found.detail.lines().next().unwrap_or_default().trim();
    let id = found.id.replace(':', "_");
    Diagnosis::new(&id, &found.label, status, without_emails(detail))
}
