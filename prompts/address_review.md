Your pull request {{pr_url}} received this feedback:

{{feedback}}

Address each item: change the code where the feedback is right, and explain briefly where it is
not. Answer every item, including minor ones: a reply that explains why you left something
unchanged is enough. Commit on the current branch; do not push or change the git remotes. In the
result file, add one entry to "replies" per item you answered, using its id as "thread_id".

When an item asks you to rebase, to update the branch, or to solve conflicts with the base branch,
rebase `{{branch}}` onto `{{base}}`, which was just fetched: run `git rebase {{base}}`, resolve every
conflict keeping the intent of both sides, and `git rebase --continue` until the rebase is done.
Never merge `{{base}}` into the branch, and never leave a rebase unfinished. Amaru pushes the
rebased branch for you, replacing the one on the pull request.
