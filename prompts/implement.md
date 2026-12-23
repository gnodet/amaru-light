You are working on issue {{issue}} of {{repo}}, in a git worktree on branch `{{branch}}`.{{elsewhere}}

# {{title}}

{{body}}
{{plan}}{{handover}}
Implement this issue completely:

- Read the relevant code and the repository's AGENTS.md or CLAUDE.md before you change anything.
- Make the smallest coherent change that meets every requirement; avoid unrelated refactors.
- Add or update tests for the behavior you change, and run the project's build and tests.
- Commit your work on the current branch with clear commit messages, staging the files of the change by name: never `git add -A`, `git add .` or `git commit -a`, which sweep in build output, logs and scratch files. Do not push, do not open a pull request, and do not change the git remotes: when you report done, Amaru runs the checks, pushes the branch and opens the pull request.{{conventions}}

If the change needs design work the plan did not foresee, do not force it: report a handover to plan by adding `"handover": {"to": "plan", "reason": "what the plan missed"}` to your result, and Amaru plans again before you continue.
