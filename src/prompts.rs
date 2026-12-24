//! Prompt templates: built in, and overridable per installation.
//!
//! A file `<prompts dir>/<name>.md` replaces the built-in template of the
//! same name. Placeholders are written `{{name}}`.

use crate::contract;
use std::path::PathBuf;

const BUILT_IN: [(&str, &str); 26] = [
    ("role", include_str!("../prompts/role.md")),
    ("challenge", include_str!("../prompts/challenge.md")),
    ("triage_plan", include_str!("../prompts/triage_plan.md")),
    ("triage_review", include_str!("../prompts/triage_review.md")),
    ("plan", include_str!("../prompts/plan.md")),
    ("rebase", include_str!("../prompts/rebase.md")),
    ("catch_up", include_str!("../prompts/catch_up.md")),
    ("merge_parents", include_str!("../prompts/merge_parents.md")),
    ("repair", include_str!("../prompts/repair.md")),
    ("scope", include_str!("../prompts/scope.md")),
    ("timeout", include_str!("../prompts/timeout.md")),
    (
        "second_opinion",
        include_str!("../prompts/second_opinion.md"),
    ),
    ("analyze", include_str!("../prompts/analyze.md")),
    ("continue", include_str!("../prompts/continue.md")),
    ("guide", include_str!("../prompts/guide.md")),
    ("implement", include_str!("../prompts/implement.md")),
    ("test", include_str!("../prompts/test.md")),
    ("fix_checks", include_str!("../prompts/fix_checks.md")),
    ("self_review", include_str!("../prompts/self_review.md")),
    (
        "address_self_review",
        include_str!("../prompts/address_self_review.md"),
    ),
    (
        "address_review",
        include_str!("../prompts/address_review.md"),
    ),
    ("context", include_str!("../prompts/context.md")),
    ("step", include_str!("../prompts/step.md")),
    ("promote", include_str!("../prompts/promote.md")),
    (
        "step_challenge",
        include_str!("../prompts/step_challenge.md"),
    ),
    (
        "missing_result",
        include_str!("../prompts/missing_result.md"),
    ),
];

#[derive(Clone, Debug, Default)]
pub struct Prompts {
    overrides: Option<PathBuf>,
}

fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    vars.iter().fold(template.to_owned(), |text, (key, value)| {
        text.replace(&format!("{{{{{key}}}}}"), value)
    })
}

impl Prompts {
    pub const fn new(overrides: Option<PathBuf>) -> Self {
        Self { overrides }
    }

    fn template(&self, name: &str) -> String {
        let custom = self
            .overrides
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(format!("{name}.md"))).ok());
        custom.unwrap_or_else(|| {
            BUILT_IN
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, text)| (*text).to_owned())
                .unwrap_or_default()
        })
    }

    /// A template with its placeholders filled in, without the contract.
    pub fn text(&self, name: &str, vars: &[(&str, &str)]) -> String {
        fill(&self.template(name), vars)
    }

    /// A workflow step's prompt: the filled template followed by the step
    /// result contract, with the step's outputs and handover targets.
    pub fn render_step(&self, vars: &[(&str, &str)], outputs: &str, handover: &str) -> String {
        self.with_step_contract("step", vars, outputs, handover)
    }

    /// A template followed by the step result contract.
    pub fn with_step_contract(
        &self,
        name: &str,
        vars: &[(&str, &str)],
        outputs: &str,
        handover: &str,
    ) -> String {
        let instructions = contract::INSTRUCTIONS_V2
            .replace("{{outputs}}", outputs)
            .replace("{{handover}}", handover);
        format!("{}\n\n{instructions}\n", self.text(name, vars).trim_end())
    }

    /// A full prompt: the filled template followed by the result contract.
    pub fn render(&self, name: &str, vars: &[(&str, &str)]) -> String {
        format!(
            "{}\n\n{}\n",
            self.text(name, vars).trim_end(),
            contract::INSTRUCTIONS
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_placeholders_and_appends_the_contract() {
        let prompts = Prompts::default();
        let text = prompts.render(
            "implement",
            &[("issue", "#7"), ("repo", "me/app"), ("title", "T")],
        );
        assert!(text.starts_with("You are working on issue #7 of me/app"));
        assert!(text.contains(".amaru/result.json"));
        assert!(text.contains("opens or updates the pull request"));
        for (name, _) in BUILT_IN {
            assert!(!prompts.text(name, &[]).is_empty(), "{name}");
        }
    }

    #[test]
    fn renders_the_catch_up_prompt() {
        let prompts = Prompts::default();
        let text = prompts.render(
            "catch_up",
            &[
                ("command", "git cherry-pick abc123..origin/alice-feature"),
                ("tip_ref", "origin/alice-feature"),
                ("seen", "abc123"),
                ("branch", "alice-feature"),
            ],
        );
        assert!(text.contains("run `git cherry-pick abc123..origin/alice-feature`"));
        assert!(text.contains("Never drop or rewrite the commits that were pushed"));
        assert!(text.contains(".amaru/result.json"));
        assert!(!text.contains("{{"), "a placeholder was left unfilled");
    }

    #[test]
    fn address_review_asks_the_agent_to_answer_every_item() {
        let prompts = Prompts::default();
        let text = prompts.render(
            "address_review",
            &[
                ("pr_url", "https://example.com/pr/1"),
                ("feedback", "- id `x`"),
                ("base", "main"),
                ("branch", "amaru/x"),
            ],
        );
        assert!(text.contains("Answer every item, including minor ones"));
    }

    #[test]
    fn files_override_built_in_templates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("implement.md"), "Do {{title}}").unwrap();
        let prompts = Prompts::new(Some(dir.path().to_path_buf()));
        assert_eq!(prompts.text("implement", &[("title", "X")]), "Do X");
        assert!(prompts.text("fix_checks", &[]).contains("failed"));
    }
}
