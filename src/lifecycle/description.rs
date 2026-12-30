//! The part of a pull request's description that Amaru writes. It sits
//! between two markers, so that Amaru can bring it up to date after each
//! round while what a person writes around it stays as they wrote it.

const START: &str =
    "<!-- amaru:description: Amaru rewrites the text up to its end marker after each round -->";
const END: &str = "<!-- /amaru:description -->";

/// `text` between the markers, as a new pull request's description.
pub(super) fn block(text: &str) -> String {
    format!("{START}\n{text}\n{END}")
}

/// `body` with the text between its markers replaced by `text`, but for the
/// block's first line, which stays as it is: it says whether the pull request
/// closes its issue, which only the turn that opened it decides (a later turn
/// leaves `complete` out, which reads as false). `None` when `body` has no
/// such block: a person took the markers out, or Amaru opened the pull
/// request before it wrote them, and the description is theirs.
pub(super) fn replace(body: &str, text: &str) -> Option<String> {
    let start = body.find(START)?;
    let end = start + body[start..].find(END)? + END.len();
    let inner = body[start + START.len()..end - END.len()].trim_start_matches(['\r', '\n']);
    let opening = inner.lines().next().unwrap_or_default();
    let rest = text.split_once('\n').map_or("", |(_, rest)| rest);
    let text = format!("{opening}\n{rest}");
    Some(format!(
        "{}{}{}",
        &body[..start],
        block(&text),
        &body[end..]
    ))
}

/// Whether two descriptions say the same: GitHub keeps the line ends of a
/// description edited on its page as `\r\n`.
pub(super) fn same(a: &str, b: &str) -> bool {
    a.replace("\r\n", "\n") == b.replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_the_block() {
        let old = block("Closes #1\n\nold");
        let body = format!("Note from a person.\n\n{old}\n\nAnd after.");
        let new = replace(&body, "Closes #1\n\nnew").unwrap();
        let expected = block("Closes #1\n\nnew");
        assert_eq!(
            new,
            format!("Note from a person.\n\n{expected}\n\nAnd after.")
        );
        assert!(!new.contains("old"));
    }

    #[test]
    fn keeps_how_the_pull_request_closes_its_issue() {
        // A later turn left `complete` out: the round would say "Part of".
        let body = block("Closes #1\n\nold").replace('\n', "\r\n");
        let new = replace(&body, "Part of #1\n\nnew").unwrap();
        assert_eq!(new, block("Closes #1\n\nnew"));
    }

    #[test]
    fn leaves_a_description_without_markers() {
        assert_eq!(replace("Written by hand.", "new"), None);
        let only_start = block("old").replace(END, "");
        assert_eq!(replace(&only_start, "new"), None);
        // An end marker before the start does not count.
        let reversed = format!("{END}\n{START}");
        assert_eq!(replace(&reversed, "new"), None);
    }

    #[test]
    fn line_ends_do_not_make_a_change() {
        let body = block("a\nb");
        assert!(same(&body.replace('\n', "\r\n"), &body));
        assert!(!same(&block("a"), &block("b")));
    }
}
