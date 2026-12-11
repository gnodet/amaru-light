//! Pre-fetched issue and PR context written to `.amaru/context/` in the
//! worktree so the agent has the full picture from its first turn, without
//! tool calls to fetch it.

use crate::forge::{Feedback, FeedbackKind, Issue, IssueComment, PullRequest};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use super::profile::CONTEXT_DIR;

/// Prepare the context directory and return its path.
pub fn ensure_dir(worktree: &Path) -> Result<PathBuf> {
    let dir = worktree.join(CONTEXT_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, "*\n")?;
    }
    Ok(dir)
}

pub fn write_issue(dir: &Path, issue: &Issue) -> Result<()> {
    let state = if issue.open { "open" } else { "closed" };
    let labels = if issue.labels.is_empty() {
        String::new()
    } else {
        format!("\n**Labels:** {}", issue.labels.join(", "))
    };
    let assignees = if issue.assignees.is_empty() {
        String::new()
    } else {
        format!("\n**Assignees:** {}", issue.assignees.join(", "))
    };
    let content = format!(
        "# {} (#{}, {}){}{}\n\n{}\n",
        issue.title,
        issue.number,
        state,
        labels,
        assignees,
        issue.body.trim()
    );
    std::fs::write(dir.join("issue.md"), content).context("cannot write issue.md")
}

pub fn write_comments(dir: &Path, comments: &[IssueComment]) -> Result<()> {
    if comments.is_empty() {
        let _ = std::fs::remove_file(dir.join("issue-comments.md"));
        return Ok(());
    }
    let mut content = String::from("# Issue comments\n\n");
    for c in comments {
        content.push_str(&format!(
            "## {} ({})\n\n{}\n\n",
            c.author,
            c.created_at,
            c.body.trim()
        ));
    }
    std::fs::write(dir.join("issue-comments.md"), content).context("cannot write issue-comments.md")
}

pub fn write_referenced_issue(
    dir: &Path,
    number: u64,
    issue: &Issue,
    comments: &[IssueComment],
) -> Result<()> {
    let subdir = dir.join("referenced-issues");
    std::fs::create_dir_all(&subdir)?;
    let state = if issue.open { "open" } else { "closed" };
    let mut content = format!(
        "# {} (#{}, {})\n\n{}\n",
        issue.title,
        number,
        state,
        issue.body.trim()
    );
    if !comments.is_empty() {
        content.push_str("\n## Comments\n\n");
        for c in comments {
            content.push_str(&format!(
                "### {} ({})\n\n{}\n\n",
                c.author,
                c.created_at,
                c.body.trim()
            ));
        }
    }
    std::fs::write(subdir.join(format!("{number}.md")), content)
        .with_context(|| format!("cannot write referenced-issues/{number}.md"))
}

pub fn write_pr(dir: &Path, pr: &PullRequest) -> Result<()> {
    let state = if pr.merged {
        "merged"
    } else if pr.open {
        "open"
    } else {
        "closed"
    };
    let sha = &pr.head_sha[..pr.head_sha.len().min(10)];
    let content = format!(
        "# Pull request #{} ({})\n\n\
         **URL:** {}\n\
         **Head:** {} ({})\n\
         **Mergeable:** {}\n",
        pr.number,
        state,
        pr.url,
        pr.head_ref,
        sha,
        pr.mergeable.map_or("unknown".into(), |m| m.to_string())
    );
    std::fs::write(dir.join("pr.md"), content).context("cannot write pr.md")
}

pub fn write_pr_reviews(dir: &Path, feedback: &[Feedback]) -> Result<()> {
    let reviews: Vec<&Feedback> = feedback
        .iter()
        .filter(|f| !matches!(f.kind, FeedbackKind::FailedCheck))
        .collect();
    if reviews.is_empty() {
        let _ = std::fs::remove_file(dir.join("pr-reviews.md"));
        return Ok(());
    }
    let mut content = String::from("# Pull request reviews and comments\n\n");
    for f in reviews {
        let place = match (&f.path, f.line) {
            (Some(path), Some(line)) => format!(" on `{path}:{line}`"),
            (Some(path), None) => format!(" on `{path}`"),
            _ => String::new(),
        };
        content.push_str(&format!(
            "## {:?} by {}{}\n\n{}\n\n",
            f.kind,
            f.author,
            place,
            f.body.trim()
        ));
    }
    std::fs::write(dir.join("pr-reviews.md"), content).context("cannot write pr-reviews.md")
}

const MAX_DIFF_BYTES: usize = 50_000;

pub fn write_pr_diff(dir: &Path, diff: &str) -> Result<()> {
    if diff.trim().is_empty() {
        let _ = std::fs::remove_file(dir.join("pr-diff.md"));
        return Ok(());
    }
    let body = if diff.len() > MAX_DIFF_BYTES {
        let end = (0..=MAX_DIFF_BYTES)
            .rev()
            .find(|i| diff.is_char_boundary(*i))
            .unwrap_or(0);
        format!(
            "{}...\n\n(truncated, {} bytes total)\n",
            &diff[..end],
            diff.len()
        )
    } else {
        diff.to_owned()
    };
    let content = format!("# Pull request diff\n\n```diff\n{body}```\n");
    std::fs::write(dir.join("pr-diff.md"), content).context("cannot write pr-diff.md")
}

const MAX_REFERENCED_ISSUES: usize = 10;

/// Issue numbers referenced as `#NNN` in the body and comments.
pub fn find_references(body: &str, comments: &[IssueComment], own: u64) -> Vec<u64> {
    let mut found = Vec::new();
    extract_refs(body, own, &mut found);
    for c in comments {
        extract_refs(&c.body, own, &mut found);
    }
    found.truncate(MAX_REFERENCED_ISSUES);
    found
}

fn extract_refs(text: &str, own: u64, found: &mut Vec<u64>) {
    for (pos, _) in text.match_indices('#') {
        if pos > 0 && text.as_bytes()[pos - 1].is_ascii_alphanumeric() {
            continue;
        }
        let after = &text[pos + 1..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<u64>()
            && n != own
            && n > 0
            && !found.contains(&n)
        {
            found.push(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_issue_references() {
        let comments = [IssueComment {
            body: "see #3 and #4".into(),
            ..IssueComment::default()
        }];
        let refs = find_references("Depends on #1, see #2", &comments, 5);
        assert_eq!(refs, [1, 2, 3, 4]);
    }

    #[test]
    fn skips_own_number_and_non_references() {
        let refs = find_references("fix #5, not a&# or word#7", &[], 5);
        assert!(refs.is_empty());
    }

    #[test]
    fn caps_at_max() {
        let body = (1..=20)
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let refs = find_references(&body, &[], 0);
        assert_eq!(refs.len(), MAX_REFERENCED_ISSUES);
    }

    #[test]
    fn writes_issue_file() {
        let dir = tempfile::tempdir().unwrap();
        let issue = Issue {
            number: 42,
            title: "Fix the parser".into(),
            body: "It crashes on empty input".into(),
            labels: vec!["bug".into()],
            assignees: vec!["alice".into()],
            open: true,
            ..Issue::default()
        };
        write_issue(dir.path(), &issue).unwrap();
        let content = std::fs::read_to_string(dir.path().join("issue.md")).unwrap();
        assert!(content.contains("Fix the parser (#42, open)"));
        assert!(content.contains("**Labels:** bug"));
        assert!(content.contains("**Assignees:** alice"));
        assert!(content.contains("It crashes on empty input"));
    }

    #[test]
    fn writes_comments_file() {
        let dir = tempfile::tempdir().unwrap();
        let comments = vec![IssueComment {
            author: "bob".into(),
            body: "I can reproduce this".into(),
            created_at: "2024-01-01T00:00:00Z".into(),
            ..IssueComment::default()
        }];
        write_comments(dir.path(), &comments).unwrap();
        let content = std::fs::read_to_string(dir.path().join("issue-comments.md")).unwrap();
        assert!(content.contains("bob"));
        assert!(content.contains("I can reproduce this"));
    }

    #[test]
    fn writes_no_comments_file_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        write_comments(dir.path(), &[]).unwrap();
        assert!(!dir.path().join("issue-comments.md").exists());
    }

    #[test]
    fn truncates_large_diffs() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_DIFF_BYTES + 1000);
        write_pr_diff(dir.path(), &big).unwrap();
        let content = std::fs::read_to_string(dir.path().join("pr-diff.md")).unwrap();
        assert!(content.contains("truncated"));
        assert!(content.len() < MAX_DIFF_BYTES + 500);
    }
}
