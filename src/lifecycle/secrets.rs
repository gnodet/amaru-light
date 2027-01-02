//! What the agents of a ticket must not have, and what no agent must say.
//!
//! A ticket's turn reads text that anyone can write, so no such turn gets the
//! tokens the daemon signs in with (`own_tokens`); the one exception is a turn
//! that writes tests for another repository, whose prompt drives `gh`, and it
//! keeps only the GitHub tokens (`GITHUB_TOKENS`), not the web page's own token
//! or other projects' tracker tokens. Scheduled agent jobs (`cron`) run a
//! prompt of the operator and keep all of them.
//!
//! On top of that, a review that holds a secret the daemon knows is not posted
//! at all, and in everything else Amaru posts for a ticket such a secret is cut
//! out (`redact_secrets`). The commits an agent makes are not screened. Neither
//! is a sandbox: an agent runs as the daemon's user and can read what that user
//! can, and the project's checks run with the daemon's own environment.

use super::Services;
use crate::{
    process,
    web::{TOKEN_ENV, TOKEN_FILE},
};
use anyhow::{Context, Result};

/// The variables with the tokens of the daemon's own account on GitHub.
pub(crate) const GITHUB_TOKENS: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// How the name of a variable that holds a secret ends. The last one is AWS's
/// `AWS_BEARER_TOKEN_BEDROCK`.
const SECRET_NAMES: [&str; 5] = ["TOKEN", "KEY", "SECRET", "PASSWORD", "TOKEN_BEDROCK"];

/// A shorter value, such as `none` or `changeme`, is in too many texts.
const SHORTEST: usize = 12;

impl Services {
    /// The variables with the tokens the daemon acts with: on GitHub, as the
    /// bot and as the account that posts reviews, on the projects' other
    /// trackers, and on its own web page.
    pub(super) fn own_tokens(&self) -> Vec<String> {
        let projects = self.settings.projects.iter();
        let trackers = projects.filter_map(|p| Some(p.provider().account()?.token_env.to_owned()));
        let mut names: Vec<String> = GITHUB_TOKENS.map(String::from).to_vec();
        names.extend(self.settings.daemon.review_token_env.clone());
        names.push(TOKEN_ENV.to_owned());
        names.extend(trackers);
        names
    }

    /// The daemon's own tokens that a coding turn must not get (`own_tokens`).
    /// A turn that writes tests for another repository is the exception: its
    /// prompt drives `gh` against that repository, so it keeps the GitHub
    /// tokens, and only those. The web page's own token and other projects'
    /// tracker tokens stay withheld even then, since the test-writing prompt
    /// does not need them.
    pub(super) fn withheld_tokens(&self, writes_tests: bool) -> Vec<String> {
        // The reviewing account's token is not one of `GITHUB_TOKENS`: it stays
        // withheld from a turn that writes tests too.
        let mut names = self.own_tokens();
        if writes_tests {
            names.retain(|n| !GITHUB_TOKENS.contains(&n.as_str()));
        }
        names
    }

    /// The installation's known secrets, each by the variable that holds it:
    /// one of the daemon's environment or a runtime's own, one stored on the
    /// web page, or the web page's own token.
    fn known_secrets(&self) -> Result<Vec<(String, String)>> {
        let mut known: Vec<(String, String)> = self.store.secret_values()?.into_iter().collect();
        for name in self.own_tokens() {
            known.extend(process::env_var(&name).map(|value| (name, value)));
        }
        let text_of = |v: std::ffi::OsString| v.into_string().ok();
        let own = std::env::vars_os().filter_map(|(n, v)| Some((text_of(n)?, text_of(v)?)));
        let runtimes = self.settings.daemon.agents.values();
        let own = own.chain(runtimes.flat_map(|a| a.env.clone()));
        known.extend(own.filter(|(name, _)| names_a_secret(name)));
        known.extend(self.web_token()?.map(|token| (TOKEN_ENV.to_owned(), token)));
        Ok(known)
    }

    /// The name of a secret whose value is in `text`, in the clear or base64
    /// encoded.
    pub(super) fn secret_in(&self, text: &str) -> Result<Option<String>> {
        Ok(holds(text, &self.known_secrets()?))
    }

    /// `text` with every known secret value taken out, in the clear or base64
    /// encoded, and the names of the secrets removed. Amaru screens the text
    /// it posts itself — pull request descriptions, comments, review replies —
    /// so an agent cannot disclose a secret by writing it into one; the guard
    /// keeps most untrusted text from the agent, and this is the backstop for
    /// what the agent asks Amaru to post.
    pub(crate) fn redact_secrets(&self, text: &str) -> Result<(String, Vec<String>)> {
        let mut forms: Vec<(String, String)> = Vec::new();
        for (name, value) in self.known_secrets()? {
            for form in secret_forms(&value) {
                forms.push((form, name.clone()));
            }
        }
        // Longest first: when one secret's text contains another's, replacing
        // the shorter first would break up the longer so it no longer matched,
        // and part of it would go out. The same holds for one secret's padded
        // base64 and its unpadded prefix.
        forms.sort_by_key(|(form, _)| std::cmp::Reverse(form.len()));
        let mut out = text.to_owned();
        let mut removed: Vec<String> = Vec::new();
        for (form, name) in forms {
            if out.contains(&form) {
                out = out.replace(&form, REDACTED);
                if !removed.iter().any(|n| n == &name) {
                    removed.push(name);
                }
            }
        }
        Ok((out, removed))
    }

    /// The web page's token that the daemon made up itself, if it did.
    fn web_token(&self) -> Result<Option<String>> {
        let path = self.settings.state_dir().join(TOKEN_FILE);
        match std::fs::read_to_string(&path) {
            Ok(token) => Ok(Some(token)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }
}

fn names_a_secret(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    SECRET_NAMES.iter().any(|end| name.ends_with(end))
}

/// What is put in place of a secret taken out of outgoing text.
const REDACTED: &str = "[redacted secret]";

/// The forms of a secret to look for in text: the value itself and its base64
/// encodings (standard, unpadded and URL-safe), so that a value the agent
/// base64-encodes is caught too. The standard encoding is also wrapped at 76
/// and 64 columns, the line widths `base64` and `openssl base64` use by
/// default, as it is and in the quotes that Amaru puts around an agent's words.
/// Base64 wrapped at another width is not caught. A short value is skipped, as
/// it is in too many ordinary texts to match on.
fn secret_forms(value: &str) -> Vec<String> {
    use base64::Engine;
    let value = value.trim();
    if value.len() < SHORTEST {
        return Vec::new();
    }
    let standard = base64::engine::general_purpose::STANDARD.encode(value);
    let nopad = base64::engine::general_purpose::STANDARD_NO_PAD.encode(value);
    let url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value);
    // A file with several lines, as it is and in the quotes that Amaru makes.
    let mut forms = vec![value.to_owned(), value.replace('\n', "\n> "), url];
    // `echo` adds a line break to what it encodes, which takes the place of the
    // padding: the unpadded text is the part that stays the same.
    for text in [standard, nopad] {
        for width in [76, 64] {
            for end in ["\n", "\n> "] {
                forms.push(wrapped(&text, width, end));
            }
        }
        forms.push(text);
    }
    forms.sort();
    forms.dedup();
    forms
}

/// `text` with `end` after every `width` characters, as `base64` wraps it.
/// Base64 is ASCII, so bytes and characters are the same here.
fn wrapped(text: &str, width: usize, end: &str) -> String {
    text.as_bytes()
        .chunks(width)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(end)
}

/// The name of the first of the `known` secrets whose value is in `text`, in
/// the clear or base64 encoded.
fn holds(text: &str, known: &[(String, String)]) -> Option<String> {
    let found = known
        .iter()
        .find(|(_, value)| secret_forms(value).iter().any(|form| text.contains(form)));
    found.map(|(name, _)| name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_whole_secret_and_no_short_value() {
        let known = [("SHORT_KEY", "none"), ("GH_TOKEN", " made-up-token-1\n")];
        let known = known.map(|(n, v)| (n.to_owned(), v.to_owned()));
        let found = |text| holds(text, &known);
        assert_eq!(found("see `made-up-token-1`."), Some("GH_TOKEN".into()));
        assert_eq!(found("there is none, and no made-up-token"), None);
    }

    #[tokio::test]
    async fn knows_a_runtimes_own_secrets_and_the_made_up_web_token() {
        let fake = crate::testing::Fake::new("").await;
        let found = |text| fake.svc.secret_in(text);
        // The runtime `other` has it in its `env`.
        assert_eq!(
            found("env: made-up-token").unwrap(),
            Some("GH_TOKEN".into())
        );
        let file = fake.svc.settings.state_dir().join(TOKEN_FILE);
        std::fs::write(&file, "made-up-by-amaru").unwrap();
        assert_eq!(found("made-up-by-amaru").unwrap(), Some(TOKEN_ENV.into()));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(found("made-up-by-amaru").unwrap(), None);
        // A token that cannot be read is not taken for none.
        std::fs::create_dir(&file).unwrap();
        assert!(found("nothing").is_err());
    }

    #[tokio::test]
    async fn a_test_writing_turn_keeps_only_the_github_tokens() {
        // A Jira project so `own_tokens` holds a non-GitHub tracker token too.
        let fake = crate::testing::Fake::jira().await;
        let coding = fake.svc.withheld_tokens(false);
        // An ordinary coding turn withholds every one of the daemon's tokens.
        assert!(coding.iter().any(|n| n == "GH_TOKEN"), "{coding:?}");
        assert!(coding.iter().any(|n| n == TOKEN_ENV), "{coding:?}");
        let jira = coding
            .iter()
            .find(|n| n.contains("JIRA"))
            .expect("a Jira tracker token")
            .clone();
        // A test-writing turn keeps the GitHub tokens, and only those: the web
        // page's own token and the Jira token stay withheld.
        let tests = fake.svc.withheld_tokens(true);
        assert!(!tests.iter().any(|n| n == "GH_TOKEN"), "{tests:?}");
        assert!(tests.iter().any(|n| n == TOKEN_ENV), "{tests:?}");
        assert!(tests.contains(&jira), "{tests:?}");
    }

    /// The reviewing account's token is one of the daemon's own: no turn gets
    /// it, one that writes tests neither, and it is cut out of what is posted.
    #[tokio::test]
    async fn the_reviewing_token_is_withheld_and_redacted() {
        let fake = crate::testing::Fake::reviewing_apart("").await;
        for writes_tests in [false, true] {
            let withheld = fake.svc.withheld_tokens(writes_tests);
            assert!(
                withheld.iter().any(|n| n == "AMARU_REVIEW_TOKEN"),
                "{withheld:?}"
            );
        }
        let token = "made-up-review-token";
        fake.svc
            .store
            .set_secret("AMARU_REVIEW_TOKEN", token)
            .unwrap();
        let (out, removed) = fake.svc.redact_secrets(&format!("it is {token}")).unwrap();
        assert!(!out.contains(token), "{out}");
        assert_eq!(removed, ["AMARU_REVIEW_TOKEN"]);
    }

    #[test]
    fn finds_a_base64_encoded_secret() {
        use base64::Engine;
        let known = [("GH_TOKEN".to_owned(), "made-up-token-1".to_owned())];
        let encoded = base64::engine::general_purpose::STANDARD.encode("made-up-token-1");
        assert_eq!(
            holds(&format!("blob: {encoded}"), &known),
            Some("GH_TOKEN".into())
        );
        assert_eq!(holds("blob: bWFkZS11cC10b2tlbg", &known), None);
    }

    #[tokio::test]
    async fn redacts_a_secret_in_the_clear_and_base64_encoded() {
        use base64::Engine;
        let fake = crate::testing::Fake::new("").await;
        let secret = "made-up-token";
        let encoded = base64::engine::general_purpose::STANDARD.encode(secret);
        let text = format!("here {secret} and base64 {encoded}, but short `none` stays");
        let (out, removed) = fake.svc.redact_secrets(&text).unwrap();
        assert!(!out.contains(secret), "{out}");
        assert!(!out.contains(&encoded), "{out}");
        assert!(out.contains("[redacted secret]"), "{out}");
        assert!(out.contains("short `none` stays"), "{out}");
        assert!(removed.contains(&"GH_TOKEN".to_owned()), "{removed:?}");
    }

    #[tokio::test]
    async fn redacts_the_longer_of_two_overlapping_secrets_whole() {
        let fake = crate::testing::Fake::new("").await;
        let store = &fake.svc.store;
        store.set_secret("A_KEY", "abcdefghijkl").unwrap();
        store.set_secret("B_KEY", "abcdefghijklmnopqrst").unwrap();
        let (out, removed) = fake.svc.redact_secrets("x abcdefghijklmnopqrst y").unwrap();
        assert_eq!(out, "x [redacted secret] y");
        assert_eq!(removed, ["B_KEY"]);
    }

    #[tokio::test]
    async fn redacts_base64_whole_with_its_padding_and_line_breaks() {
        use base64::Engine;
        let fake = crate::testing::Fake::new("").await;
        // As long as a fine-grained GitHub token.
        let secret = "made-up-long-value-".repeat(5)[..93].to_owned() + "x";
        fake.svc.store.set_secret("LONG_KEY", &secret).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&secret);
        assert!(encoded.ends_with('=') && encoded.len() > 76, "{encoded}");
        for text in [
            encoded.clone(),
            wrapped(&encoded, 76, "\n"),
            wrapped(&encoded, 64, "\n"),
            wrapped(&encoded, 76, "\n> "),
        ] {
            let (out, removed) = fake.svc.redact_secrets(&text).unwrap();
            assert_eq!(out, "[redacted secret]");
            assert_eq!(removed, ["LONG_KEY"]);
        }
    }

    #[tokio::test]
    async fn redacts_what_echo_encodes_and_a_quoted_key_of_several_lines() {
        use base64::Engine;
        let fake = crate::testing::Fake::new("").await;
        let long = "made-up-long-value-".repeat(9)[..164].to_owned();
        fake.svc.store.set_secret("LONG_KEY", &long).unwrap();
        let echoed = base64::engine::general_purpose::STANDARD.encode(format!("{long}\n"));
        let (out, removed) = fake
            .svc
            .redact_secrets(&wrapped(&echoed, 76, "\n"))
            .unwrap();
        // Only what encodes the line break is left.
        assert!(out.len() < "[redacted secret]".len() + 4, "{out}");
        assert_eq!(removed, ["LONG_KEY"]);

        let lines = "made-up first line\nmade-up second line";
        fake.svc.store.set_secret("FILE_KEY", lines).unwrap();
        let quoted = "> made-up first line\n> made-up second line";
        let (out, _) = fake.svc.redact_secrets(quoted).unwrap();
        assert_eq!(out, "> [redacted secret]");
    }

    #[test]
    fn a_name_tells_which_variable_is_a_secret() {
        assert!(
            ["BOB_API_KEY", "gh_token", "AWS_BEARER_TOKEN_BEDROCK"].map(names_a_secret)
                == [true; 3]
        );
        assert!(["PATH", "AWS_WEB_IDENTITY_TOKEN_FILE"].map(names_a_secret) == [false; 2]);
    }
}
