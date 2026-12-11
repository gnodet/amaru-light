You are writing tests in {{repo}}, in a git worktree on branch `{{branch}}`. This repository holds the tests for {{source}}, and {{issue}} asks for tests.

# {{title}}

{{body}}

{{latest}} When {{issue}} is a pull request, read its change with `gh pr diff {{number}} --repo {{source}}`. The full issue context (comments, referenced issues) is in `.amaru/context/`.

Design and write the tests that {{issue}} needs:

- Read this repository's AGENTS.md or CLAUDE.md, and the existing tests, before you add anything; follow their layout and conventions.
- Test the behavior {{issue}} describes or changes in {{source}}. When {{issue}} is a pull request, the code under test is that pull request's head, not {{source}}'s default branch: the tests must pass with its change, and may fail without it. To build or run it, check it out outside this worktree, for example with `gh repo clone {{source}} /tmp/source -- --depth 1 && gh -R {{source}} pr checkout {{number}}` run in `/tmp/source`. When {{issue}} is an issue, test {{source}} as it is on its default branch. Do not change {{source}}.
- The pull request under test is normally open and not merged: the tests are written so it can be verified before it merges. That {{source}}'s default branch does not have its change yet is expected, and never a reason to stop, to report "blocked" or to wait for the merge.
- Cover the cases that matter: the expected behavior, the edge cases and the failures it should handle. The branch must hold those tests, not only changes to the test tooling.
- Run the new tests and the project's build where you can. Tests that can only run elsewhere, such as in a GitHub workflow, are not a reason to stop: Amaru's checks run them after it pushes the branch.
- Commit your work on the current branch with clear commit messages, staging the files of the change by name: never `git add -A`, `git add .` or `git commit -a`, which sweep in build output, logs and scratch files. Do not push, do not open a pull request, and do not change the git remotes: when you report done, Amaru runs the checks, pushes the branch and opens the pull request.{{conventions}}
