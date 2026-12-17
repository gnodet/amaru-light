//! Comments and labels on a ticket's own issue or pull request, its
//! [`Ticket::forge_item`](crate::ticket::Ticket::forge_item). A ticket without
//! one gets none: each helper then does nothing.

use super::Services;
use crate::ticket::ForgeItem;
use anyhow::Result;

/// Comment on a ticket's own issue or pull request; nothing for a ticket
/// without one.
pub async fn comment_on(svc: &Services, item: Option<&ForgeItem>, body: &str) -> Result<()> {
    match item {
        Some(item) => svc.items(item).comment(&item.repo, item.number, body).await,
        None => Ok(()),
    }
}

/// Add a label to a ticket's own issue or pull request; false, and nothing
/// done, for a ticket without one.
pub(super) async fn add_label_on(
    svc: &Services,
    item: Option<&ForgeItem>,
    label: &str,
) -> Result<bool> {
    let Some(item) = item else {
        return Ok(false);
    };
    svc.items(item)
        .add_label(&item.repo, item.number, label)
        .await?;
    Ok(true)
}

/// Take a label off a ticket's own issue or pull request; nothing for a
/// ticket without one.
pub(super) async fn remove_label_on(
    svc: &Services,
    item: Option<&ForgeItem>,
    label: &str,
) -> Result<()> {
    match item {
        Some(item) => {
            svc.items(item)
                .remove_label(&item.repo, item.number, label)
                .await
        }
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        forge::{Issue, Selector, TicketSource, Trackers},
        lifecycle::{try_label, try_unlabel},
        testing::Fake,
        ticket::{Kind, Origin, Ticket},
    };
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    /// A tracker that records where each comment and label goes.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, u64, String)>>);

    impl Recorder {
        fn record(&self, repo: &str, number: u64, what: &str) {
            let mut calls = self.0.lock().unwrap();
            calls.push((repo.to_owned(), number, what.to_owned()));
        }
        fn calls(&self) -> Vec<(String, u64, String)> {
            self.0.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl TicketSource for Recorder {
        async fn eligible(&self, _: &str, _: &Selector) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn milestone(&self, _: &str, _: &str) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn issue(&self, repo: &str, number: u64) -> Result<Issue> {
            anyhow::bail!("{repo}#{number} is not read here")
        }
        async fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()> {
            self.record(repo, number, body);
            Ok(())
        }
        async fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
            self.record(repo, number, &format!("+{label}"));
            Ok(())
        }
        async fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
            self.record(repo, number, &format!("-{label}"));
            Ok(())
        }
    }

    /// The fake's services, with `source` as the ticket source.
    fn services(fake: &Fake, source: Trackers) -> Services {
        Services {
            source: Arc::new(source),
            ..(*fake.svc).clone()
        }
    }

    /// Comment on, label and unlabel the ticket's item; what landed where.
    async fn touch(svc: &Services, mut ticket: Ticket) -> Ticket {
        comment_on(svc, ticket.forge_item().as_ref(), "hi")
            .await
            .unwrap();
        assert!(try_label(svc, &mut ticket, "amaru:working").await);
        try_unlabel(svc, &ticket, "amaru:working").await;
        ticket
    }

    fn calls(repo: &str, number: u64) -> Vec<(String, u64, String)> {
        ["hi", "+amaru:working", "-amaru:working"]
            .map(|what| (repo.to_owned(), number, what.to_owned()))
            .to_vec()
    }

    fn ticket(kind: Kind, number: u64) -> Ticket {
        let mut t = Ticket::new(0, "me/app".into(), number, "t".into(), Origin::Manual);
        t.kind = kind;
        t
    }

    /// A GitHub issue, an adopted pull request and an issue that adopted
    /// one are all commented on and labelled through their own number: the
    /// pull request through the pull requests, the issues through the ticket
    /// source.
    #[tokio::test]
    async fn github_items_get_comments_and_labels_on_their_number() {
        let fake = Fake::new("").await;
        let (github, pulls) = (Arc::new(Recorder::default()), Arc::new(Recorder::default()));
        let svc = Services {
            pulls: pulls.clone(),
            ..services(&fake, Trackers::new(github.clone()))
        };
        let mut adopting = ticket(Kind::GitHub, 12);
        adopting.work_on_pull(50);
        for t in [
            ticket(Kind::GitHub, 12),
            ticket(Kind::PullRequest, 12),
            adopting,
        ] {
            let t = touch(&svc, t).await;
            assert_eq!(t.labels, ["amaru:working"]);
        }
        let issues = [calls("me/app", 12), calls("me/app", 12)].concat();
        assert_eq!(github.calls(), issues);
        assert_eq!(pulls.calls(), calls("me/app", 12));
    }

    /// Jira and `tickets_from` tickets pass the project's repository, and
    /// the trackers send the call to Jira or to the other repository.
    #[tokio::test]
    async fn jira_and_tickets_from_items_reach_their_tracker() {
        let fake = Fake::new("").await;
        let (github, jira) = (Arc::new(Recorder::default()), Arc::new(Recorder::default()));
        let svc = services(
            &fake,
            Trackers::new(github.clone()).with("me/app", jira.clone()),
        );
        touch(&svc, ticket(Kind::Jira, 12)).await;
        assert_eq!(jira.calls(), calls("me/app", 12));

        let lib = Arc::new(Recorder::default());
        let routes = Trackers::new(github.clone()).redirect("me/app", "org/lib", lib.clone());
        let tests = ticket(Kind::External("org/lib".into()), 12);
        touch(&services(&fake, routes), tests).await;
        assert_eq!(lib.calls(), calls("org/lib", 12));
        assert!(github.calls().is_empty());
    }

    /// Without an item there is nothing to comment on or label.
    #[tokio::test]
    async fn no_item_gets_nothing() {
        let fake = Fake::new("").await;
        let github = Arc::new(Recorder::default());
        let svc = services(&fake, Trackers::new(github.clone()));
        comment_on(&svc, None, "hi").await.unwrap();
        assert!(!add_label_on(&svc, None, "amaru:working").await.unwrap());
        remove_label_on(&svc, None, "amaru:working").await.unwrap();
        assert!(github.calls().is_empty());
    }
}
