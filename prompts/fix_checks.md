The project check `{{check}}` failed on your changes:

```
{{output}}
```

Find and fix the cause; never weaken or skip the check. Commit the fix on the current branch.

When the cause is the machine and not the code (a missing tool, a file or directory this user cannot write, a full disk), do not work around it: change nothing outside the worktree, and report it as `blocked` with the blocker kind `access`, saying what a person has to repair.

In the result file, the summary says what you fixed. It does not replace the summary of the change that the pull request's description shows.
