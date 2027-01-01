//! The account the reviews of pull requests go out from: a second GitHub
//! account when the daemon has one (`review_token_env`), else the bot's.
//!
//! Only the reviews, and the comment a refused one becomes, are posted from the
//! second account. Everything else, reading what it posted included, stays on
//! the bot's.

use super::Services;
use crate::{
    forge::{Forge, Pull},
    settings::ProjectSettings,
};
use anyhow::Result;
use std::{fmt, sync::Arc};
use tokio::sync::OnceCell;

/// The second GitHub account that posts the reviews.
pub struct Reviewer {
    forge: Arc<dyn Forge>,
    /// Its login, read once.
    login: OnceCell<String>,
}

/// Its forge holds a token.
impl fmt::Debug for Reviewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reviewer").finish_non_exhaustive()
    }
}

impl Reviewer {
    pub fn new(forge: Arc<dyn Forge>) -> Self {
        Self {
            forge,
            login: OnceCell::new(),
        }
    }
}

impl Services {
    /// Where the reviews are posted from.
    pub(crate) fn review_forge(&self) -> &dyn Forge {
        self.reviewer
            .as_ref()
            .map_or(self.forge.as_ref(), |r| r.forge.as_ref())
    }

    /// Whether a second account posts the reviews, which can then review the
    /// pull requests the bot opens.
    pub(crate) const fn reviews_apart(&self) -> bool {
        self.reviewer.is_some()
    }

    /// Whether a review of a pull request of `project` may run beside the ticket
    /// that opened it: a second account reviews the bot's own (`pr_review.own`).
    pub(crate) const fn reviews_beside_work(&self, project: &ProjectSettings) -> bool {
        self.reviews_apart() && project.pr_review.own.0
    }

    /// The login the reviews are posted with. The second account's is read
    /// once; the bot's is read each time, or is `bot_login` when an app's token
    /// cannot ask who it is.
    pub(crate) async fn reviewing_login(&self) -> Result<String> {
        if let Some(reviewer) = &self.reviewer {
            let read = || reviewer.forge.login();
            return Ok(reviewer.login.get_or_try_init(read).await?.clone());
        }
        match self.forge.login().await {
            Ok(login) => Ok(login),
            Err(e) => self.settings.daemon.bot_login.clone().ok_or(e),
        }
    }

    /// Whether the account that posts the reviews opened `pull`: GitHub then
    /// takes no verdict from it. Without a second account, the bot's pull
    /// requests are known only by `bot_login`.
    pub(crate) async fn reviews_own(&self, pull: &Pull) -> Result<bool> {
        let login = if self.reviews_apart() {
            Some(self.reviewing_login().await?)
        } else {
            self.settings.daemon.bot_login.clone()
        };
        Ok(login.is_some_and(|l| pull.author.eq_ignore_ascii_case(&l)))
    }
}
