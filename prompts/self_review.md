Review the changes on branch `{{branch}}` against `{{base}}` for {{work}} of {{repo}}: {{title}}

{{body}}{{compared_with}}

When `.amaru/context/issue-comments.md` exists, it has the comments on the issue, which can clarify what is asked.

Use `git diff {{base}}...HEAD` and read the surrounding code. Look for bugs, missing tests, unmet
requirements and violations of the repository's conventions. Do not modify any file
and do not commit.{{checks}}

{{level}}

Write the result file as soon as you have a finding, and update it as you find more: if your
turn runs out of time, what you found so far is not lost.

In the result file, use status "done" when the change is ready for a pull request, or "blocked"
when it needs changes; list each concrete problem in "summary". Leave "blocker" out: here "blocked"
only means that the author has more to fix.
