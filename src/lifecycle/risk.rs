//! Deterministic rules on a change's diff, for the adaptive self review (#30).
//!
//! Before Amaru reviews its own work, it looks at what actually changed: how
//! much, where, and what the agent said about it. The rules here are pure and
//! make no network calls: they turn the diff and the agent's report into a
//! `RiskAssessment` with a `floor` (the least review the change warrants), a
//! `score` (how risky it looks) and the human-readable `reasons` behind both.
//! The review step then picks the level from the score's band, asking a triage
//! turn only in the middle, and never reviews below the `floor`.

use crate::{
    settings::{EffortSettings, Level},
    ticket::Effort,
};

/// What the diff looks like, from `git diff --numstat <base>...HEAD`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffFacts {
    /// Lines added and deleted across every changed file.
    pub lines: u32,
    /// The paths the change adds, changes or deletes.
    pub files: Vec<String>,
    /// Whether every changed line is a deletion (no line was added).
    pub deleted_only: bool,
}

/// What the agent said about the work it did, from its result and the run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReportFacts {
    /// Decisions the agent left for the reviewer (its "assumptions").
    pub decisions: usize,
    /// Check-fix rounds the agent needed to get the checks green.
    pub fix_rounds: u32,
    /// Times the agent's report was challenged before it was accepted.
    pub challenges: u32,
}

/// What the rules make of a change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RiskAssessment {
    /// The least the review may be: the rules never let it go below this, and
    /// a risky path forces it to `max`.
    pub floor: Level,
    /// How risky the change looks; `band` turns it into Low, Middle or High.
    pub score: u32,
    /// One human-readable line per rule that fired.
    pub reasons: Vec<String>,
}

/// How risky a change's `score` makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    /// Trivial: skip the review when the floor allows it.
    Low,
    /// Unclear: ask a triage turn.
    Middle,
    /// Clearly risky: review at the maximum, no triage turn.
    High,
}

/// A point of score per this many changed lines.
const LINES_PER_POINT: u32 = 40;
/// Each directory a change spreads into, beyond the first, adds this.
const SPREAD_POINT: u32 = 2;
/// Each decision the agent left for the reviewer adds this.
const DECISION_POINT: u32 = 2;
/// Each check-fix round the agent needed adds this.
const FIX_ROUND_POINT: u32 = 2;
/// Each challenged report adds this.
const CHALLENGE_POINT: u32 = 3;
/// A changed dependency manifest adds this and lifts the floor to balanced.
const MANIFEST_POINT: u32 = 4;

/// The score at or above which a change is clearly risky: review at `max`,
/// with no triage turn.
pub const HIGH_BAND: u32 = 12;
/// The score below which a change is trivial: the review may be skipped when
/// the floor allows. Between the two bands, a triage turn decides.
pub const MIDDLE_BAND: u32 = 4;

/// Which band a `score` falls in. The thresholds are the constants above.
#[must_use]
pub const fn band(score: u32) -> Band {
    if score >= HIGH_BAND {
        Band::High
    } else if score >= MIDDLE_BAND {
        Band::Middle
    } else {
        Band::Low
    }
}

/// The first changed file that matches one of the project's `risk_paths`, if
/// any: a match forces the maximum review effort, above the ceiling.
#[must_use]
pub fn forces_max(files: &[String], settings: &EffortSettings) -> Option<String> {
    for file in files {
        if settings
            .risk_paths
            .iter()
            .any(|pattern| glob_match(pattern, file))
        {
            return Some(file.clone());
        }
    }
    None
}

/// The level to review at, and whether the ceiling trimmed it: at least the
/// rules' `floor` and the `target` the band or triage chose, never above the
/// `max` ceiling unless a risk path `forced` the maximum.
#[must_use]
pub fn review_level(floor: Level, target: Level, forced: bool, max: Level) -> (Level, bool) {
    if forced {
        return (Level::Max, false);
    }
    let wanted = floor.max(target);
    let clamped = wanted.min(max);
    (clamped, clamped != wanted)
}

/// Judge a change from its diff and the agent's report, against the ticket's
/// current effort and the project's settings. The result's `floor` is never
/// below the ticket's level, and a risky path forces it to `max`.
#[must_use]
pub fn assess(
    diff: &DiffFacts,
    report: &ReportFacts,
    ticket: &Effort,
    settings: &EffortSettings,
) -> RiskAssessment {
    let mut reasons = Vec::new();
    let mut score = 0u32;
    // The review is never lighter than what the planning already thought.
    let mut floor = ticket.level;

    if let Some(hit) = forces_max(&diff.files, settings) {
        reasons.push(format!("touches a risky path: {hit}"));
        floor = Level::Max;
    }

    if only_tests_docs_or_formatting(&diff.files) {
        // A change to tests, docs or formatting carries little risk, whatever
        // its size: it keeps a low score and does not lift the floor.
        reasons.push("only tests, docs or formatting".into());
        return RiskAssessment {
            floor,
            score,
            reasons,
        };
    }

    let (diff_score, diff_reasons, manifest) = score_diff(diff);
    score += diff_score;
    reasons.extend(diff_reasons);
    if manifest {
        floor = floor.max(Level::Balanced);
    }
    let (report_score, report_reasons) = score_report(report);
    score += report_score;
    reasons.extend(report_reasons);

    RiskAssessment {
        floor,
        score,
        reasons,
    }
}

/// Score a change by its diff: size, spread, dependency manifests and whether
/// it only deletes. Returns the points, the reasons, and whether a manifest
/// changed (which lifts the floor to balanced).
fn score_diff(diff: &DiffFacts) -> (u32, Vec<String>, bool) {
    let mut score = 0u32;
    let mut reasons = Vec::new();

    let size = diff.lines / LINES_PER_POINT;
    if size > 0 {
        score += size;
        reasons.push(format!("{} lines changed", diff.lines));
    }
    let dirs = directories(&diff.files);
    if dirs > 1 {
        score += (dirs - 1) * SPREAD_POINT;
        reasons.push(format!("spread across {dirs} directories"));
    }
    let manifest = diff.files.iter().find(|f| is_manifest(f));
    if let Some(manifest) = manifest {
        score += MANIFEST_POINT;
        reasons.push(format!("changes a dependency manifest: {manifest}"));
    }
    if diff.deleted_only {
        reasons.push("only deletions".into());
        score = score.saturating_sub(SPREAD_POINT);
    }
    (score, reasons, manifest.is_some())
}

/// Score a change by what the agent reported: decisions left for the reviewer,
/// check-fix rounds, and challenged reports.
fn score_report(report: &ReportFacts) -> (u32, Vec<String>) {
    let mut score = 0u32;
    let mut reasons = Vec::new();
    if report.decisions > 0 {
        let points = u32::try_from(report.decisions).unwrap_or(u32::MAX);
        score += points.saturating_mul(DECISION_POINT);
        reasons.push(format!("{} decisions to review", report.decisions));
    }
    if report.fix_rounds > 0 {
        score += report.fix_rounds.saturating_mul(FIX_ROUND_POINT);
        reasons.push(format!("{} check-fix rounds", report.fix_rounds));
    }
    if report.challenges > 0 {
        score += report.challenges.saturating_mul(CHALLENGE_POINT);
        reasons.push(format!("{} challenged reports", report.challenges));
    }
    (score, reasons)
}

/// How many distinct directories the changed files sit in; files at the repo
/// root count as one directory together.
fn directories(files: &[String]) -> u32 {
    let mut dirs: Vec<&str> = files
        .iter()
        .map(|f| f.rsplit_once('/').map_or(".", |(dir, _)| dir))
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    u32::try_from(dirs.len()).unwrap_or(u32::MAX)
}

/// Whether every changed file is a test, documentation or a formatting-only
/// kind of file, so the change carries little review risk.
fn only_tests_docs_or_formatting(files: &[String]) -> bool {
    !files.is_empty() && files.iter().all(|f| is_test_or_doc(f))
}

/// Whether one file is a test, a document or config that only formats.
fn is_test_or_doc(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.ends_with(".adoc")
        || lower.starts_with("docs/")
        || lower.contains("/docs/")
        || lower.starts_with("tests/")
        || lower.contains("/tests/")
        || name.starts_with("test_")
        || name.ends_with("_test.rs")
        || name.ends_with(".test.ts")
        || name.ends_with(".test.tsx")
        || name == ".editorconfig"
        || name == "rustfmt.toml"
        || name == ".prettierrc"
}

/// Whether one file is a dependency manifest or lock file.
fn is_manifest(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    name == "cargo.toml"
        || name == "package.json"
        || name.ends_with(".lock")
        || name == "go.mod"
        || name == "pom.xml"
        || name == "requirements.txt"
}

/// Match a path against a glob with `*` (within a path segment) and `**`
/// (across segments). A small matcher, so the daemon needs no glob crate for
/// the handful of `risk_paths` a project lists.
fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let seg: Vec<&str> = path.split('/').collect();
    segments_match(&pat, &seg)
}

/// Match path segments against pattern segments, with `**` matching any run of
/// segments.
fn segments_match(pat: &[&str], seg: &[&str]) -> bool {
    match pat.split_first() {
        None => seg.is_empty(),
        Some((&"**", rest)) => (0..=seg.len()).any(|skip| segments_match(rest, &seg[skip..])),
        Some((head, rest)) => {
            !seg.is_empty() && wildcard_match(head, seg[0]) && segments_match(rest, &seg[1..])
        }
    }
}

/// Match one path segment against a pattern segment, where `*` matches any run
/// of characters (none included) within the segment.
const fn wildcard_match(pat: &str, text: &str) -> bool {
    let (pat, text) = (pat.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < text.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < pat.len() && pat[pi] == text[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(risk_paths: &[&str]) -> EffortSettings {
        EffortSettings {
            risk_paths: risk_paths.iter().map(|s| (*s).to_owned()).collect(),
            ..EffortSettings::default()
        }
    }

    fn diff(lines: u32, files: &[&str], deleted_only: bool) -> DiffFacts {
        DiffFacts {
            lines,
            files: files.iter().map(|s| (*s).to_owned()).collect(),
            deleted_only,
        }
    }

    fn effort(level: Level) -> Effort {
        Effort {
            level,
            ..Effort::default()
        }
    }

    #[test]
    fn docs_only_is_lite_and_low() {
        let d = diff(120, &["docs/architecture.md", "README.md"], false);
        let a = assess(
            &d,
            &ReportFacts::default(),
            &effort(Level::Lite),
            &settings(&[]),
        );
        assert_eq!(a.floor, Level::Lite);
        assert_eq!(band(a.score), Band::Low);
        assert!(a.reasons.iter().any(|r| r.contains("only tests, docs")));
    }

    #[test]
    fn a_risky_path_forces_max_even_against_a_lite_triage() {
        let d = diff(5, &["src/db/migrate.rs"], false);
        let a = assess(
            &d,
            &ReportFacts::default(),
            &effort(Level::Lite),
            &settings(&["src/db/migrate.rs", "src/lifecycle/**", "**/Cargo.toml"]),
        );
        assert_eq!(a.floor, Level::Max);
        assert!(a.reasons.iter().any(|r| r.contains("risky path")));
        // Even when triage judges it lite, the floor wins.
        let (level, _) = review_level(a.floor, Level::Lite, true, Level::Max);
        assert_eq!(level, Level::Max);
    }

    #[test]
    fn the_ceiling_clamps_except_for_a_forced_max() {
        // Triage wants max but the ceiling is balanced: it is clamped.
        let (level, clamped) = review_level(Level::Lite, Level::Max, false, Level::Balanced);
        assert_eq!((level, clamped), (Level::Balanced, true));
        // A risk path forces max above the ceiling.
        let (level, clamped) = review_level(Level::Max, Level::Max, true, Level::Balanced);
        assert_eq!((level, clamped), (Level::Max, false));
    }

    #[test]
    fn every_rule_that_fires_leaves_a_reason() {
        let d = diff(400, &["src/a/one.rs", "src/b/two.rs", "Cargo.toml"], false);
        let report = ReportFacts {
            decisions: 2,
            fix_rounds: 1,
            challenges: 1,
        };
        let a = assess(
            &d,
            &report,
            &effort(Level::Lite),
            &settings(&["src/db/migrate.rs"]),
        );
        let joined = a.reasons.join(" | ");
        assert!(joined.contains("lines changed"), "{joined}");
        assert!(joined.contains("spread across"), "{joined}");
        assert!(joined.contains("dependency manifest"), "{joined}");
        assert!(joined.contains("decisions to review"), "{joined}");
        assert!(joined.contains("check-fix rounds"), "{joined}");
        assert!(joined.contains("challenged reports"), "{joined}");
        assert_eq!(band(a.score), Band::High);
    }

    #[test]
    fn deletions_only_lower_the_score() {
        let base = diff(80, &["src/one.rs"], false);
        let del = diff(80, &["src/one.rs"], true);
        let s = settings(&[]);
        let scored = assess(&base, &ReportFacts::default(), &effort(Level::Lite), &s);
        let deleted = assess(&del, &ReportFacts::default(), &effort(Level::Lite), &s);
        assert!(deleted.score < scored.score);
        assert!(deleted.reasons.iter().any(|r| r.contains("only deletions")));
    }

    #[test]
    fn a_manifest_lifts_the_floor_to_balanced() {
        let d = diff(10, &["package.json"], false);
        let a = assess(
            &d,
            &ReportFacts::default(),
            &effort(Level::Lite),
            &settings(&[]),
        );
        assert_eq!(a.floor, Level::Balanced);
    }

    #[test]
    fn globs_match_as_documented() {
        assert!(glob_match("src/db/migrate.rs", "src/db/migrate.rs"));
        assert!(!glob_match("src/db/migrate.rs", "src/db/other.rs"));
        assert!(glob_match(
            "src/lifecycle/**",
            "src/lifecycle/graph/system.rs"
        ));
        assert!(glob_match("src/lifecycle/**", "src/lifecycle/mod.rs"));
        assert!(!glob_match("src/lifecycle/**", "src/db/migrate.rs"));
        assert!(glob_match("**/Cargo.toml", "Cargo.toml"));
        assert!(glob_match("**/Cargo.toml", "guard/Cargo.toml"));
        assert!(glob_match("**/*.lock", "Cargo.lock"));
        assert!(!glob_match("*.lock", "web/pnpm.lock"));
        assert!(glob_match("**/*.lock", "web/pnpm.lock"));
        assert!(glob_match("Containerfile", "Containerfile"));
    }

    #[test]
    fn bands_match_the_constants() {
        assert_eq!(band(MIDDLE_BAND - 1), Band::Low);
        assert_eq!(band(MIDDLE_BAND), Band::Middle);
        assert_eq!(band(HIGH_BAND - 1), Band::Middle);
        assert_eq!(band(HIGH_BAND), Band::High);
    }
}
