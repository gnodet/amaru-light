//! Notices of review bots: automated comments that say something about the
//! review, and hold no review.

use crate::forge::{Feedback, FeedbackKind, IssueComment};

/// What marks a known notice, and what it says. A marker is one of the hidden
/// HTML comments the bot starts its text with.
const NOTICES: [(&str, &str); 3] = [
    (
        "This is an auto-generated comment: review in progress by coderabbit.ai",
        "the review is in progress",
    ),
    (
        "This is an auto-generated comment: rate limited by coderabbit.ai",
        "the bot reached its rate limit",
    ),
    (
        "This is an auto-generated comment: skip review by coderabbit.ai",
        "the bot skipped the review",
    ),
];

/// What `item` says when it is a notice, not a review: only a bot account's
/// review body or comment on the conversation. A line comment is always about
/// the code.
pub(super) fn of(item: &Feedback) -> Option<&'static str> {
    let general = matches!(item.kind, FeedbackKind::Review | FeedbackKind::Comment);
    says(&item.body).filter(|_| general && item.author_is_bot)
}

/// Whether a comment on an issue or a pull request is a notice, as [`of`] tells.
pub fn is_bot_notice(comment: &IssueComment) -> bool {
    comment.author_is_bot && says(&comment.body).is_some()
}

fn says(body: &str) -> Option<&'static str> {
    hidden_start(body).iter().find_map(|hidden| {
        let known = NOTICES.iter().find(|(marker, _)| hidden == marker);
        known.map(|(_, says)| *says)
    })
}

/// The hidden comments at the start of `body`, each on one line. What comes
/// after visible text is left out: a review can quote a marker.
fn hidden_start(body: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = body.trim_start();
    while let Some((hidden, after)) = rest
        .strip_prefix("<!--")
        .and_then(|rest| rest.split_once("-->"))
    {
        found.push(hidden.split_whitespace().collect::<Vec<_>>().join(" "));
        rest = after.trim_start();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_bot(kind: FeedbackKind, body: &str) -> Feedback {
        Feedback {
            id: "comment-1".into(),
            kind,
            author: "coderabbitai[bot]".into(),
            author_is_bot: true,
            body: body.into(),
            path: None,
            line: None,
            node_id: None,
            thread_node_id: None,
            outdated: None,
            thread_root: None,
            thread_resolved: false,
            on_pr: None,
            ci_run: None,
            review: None,
            url: None,
            written_at: None,
        }
    }

    const PLACEHOLDER: &str = "<!-- coderabbit-ai-generated:v1 -->\n\
        <!-- This is an auto-generated comment: summarize by coderabbit.ai -->\n\
        <!-- This is an auto-generated comment: review in\n\
        progress by coderabbit.ai -->\n\n> [!NOTE]\n> Currently processing new changes";

    #[test]
    fn knows_the_notices_of_a_bot() {
        let of_body = |body: &str| of(&by_bot(FeedbackKind::Comment, body));
        assert_eq!(of_body(PLACEHOLDER), Some("the review is in progress"));
        for (marker, says) in NOTICES {
            let body = format!("<!-- {marker} -->\n\n> ## Notice\n");
            assert_eq!(of_body(&body), Some(says));
        }
        assert_eq!(of_body("Review limit reached is not handled here"), None);
        assert_eq!(of_body("<!-- never closed"), None);
        let quoted = format!("Remove this line:\n\n```\n{PLACEHOLDER}\n```\n");
        assert_eq!(of_body(&quoted), None, "a review can quote a marker");
        let review = by_bot(FeedbackKind::Review, PLACEHOLDER);
        assert!(of(&review).is_some());
    }

    #[test]
    fn leaves_line_comments_and_people_alone() {
        assert_eq!(of(&by_bot(FeedbackKind::LineComment, PLACEHOLDER)), None);
        assert_eq!(of(&by_bot(FeedbackKind::FailedCheck, PLACEHOLDER)), None);
        let person = Feedback {
            author_is_bot: false,
            ..by_bot(FeedbackKind::Comment, PLACEHOLDER)
        };
        assert_eq!(of(&person), None);
    }
}
