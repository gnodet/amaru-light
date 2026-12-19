You are planning the work for {{issue}} of {{repo}}, in a git worktree on branch `{{branch}}`. Write an implementation plan for it. You read the code as much as you need, but you change no files and you commit nothing: a later step implements the plan.

# {{title}}

{{body}}

{{latest}}

Write a short, concrete plan an engineer can follow:

- **Scope:** what the change does, and what it deliberately leaves out.
- **Files to touch:** the files you expect to add, change or delete, and why.
- **Tests to add:** the tests that prove the change, and where they go.
- **Open questions:** anything still unclear, and the assumption you would make.

Keep it in Markdown. Base it on the code as it is now: read the relevant files before you write.

If the issue is too vague to plan at all — you cannot tell what to build even after reading the code — ask the essential questions instead of guessing, and report "needs_input". When a reasonable assumption lets you go on, make it, note it under the open questions, and plan anyway.

When you finish, write the file `.amaru/result.json` in the repository root
(create the directory if needed; it is ignored by git) with exactly this JSON shape:

{
  "contract": 2,
  "outcome": "completed" | "needs_input",
  "summary": "what you planned, in a sentence",
  "plan": "the plan, in Markdown",
  "questions": [{"text": "a question for a person", "essential": true or false}]
}

Report "completed" with the plan filled in, or "needs_input" with the essential questions when the issue is too vague. Do not change any files, do not commit, do not push.
