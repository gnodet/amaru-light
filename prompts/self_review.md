Review the changes on branch `{{branch}}` against `{{base}}` for {{work}} of {{repo}}: {{title}}

{{body}}{{compared_with}}

When `.amaru/context/issue-comments.md` exists, it has the comments on the issue, which can clarify what is asked.

Use `git diff {{base}}...HEAD` and read the surrounding code. Look for bugs, missing tests, unmet
requirements and violations of the repository's conventions. Do not modify any file
and do not commit.{{checks}}

{{level}}

Write the result file as soon as you have a finding, with status "blocked" and the findings so
far, and update it as you find more; set its final status when you finish. If your turn runs out
of time and is resumed, you find your notes there.

In the result file, use status "done" when the change is ready for a pull request, or "blocked"
when it needs changes; list each concrete problem in "summary". Leave "blocker" out: here "blocked"
only means that the author has more to fix.
