Someone pushed new commits to the branch `{{branch}}` the daemon is working on — the author of the pull request, or whoever shares the branch. They are now on `{{tip_ref}}`, and the branch must take them in before it is pushed.

Take them in: run `{{command}}`, resolve every conflict keeping the intent of both sides, and continue (`git rebase --continue` or `git cherry-pick --continue`) until it is done. Then build and run the tests that cover the code that conflicted.

Never drop or rewrite the commits that were pushed: their content must stay, so that the pull request keeps every commit from `{{seen}}` to `{{tip_ref}}`. Do not replay the base's commits into the branch, never merge, and never leave the operation unfinished. Amaru pushes the result for you.
