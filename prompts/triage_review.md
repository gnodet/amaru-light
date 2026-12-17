You are assessing a change for review: judging how much review effort the change on branch `{{branch}}` for {{issue}} of {{repo}} is worth. You do not review the change here, and you do not change any files.

Amaru's deterministic rules already looked at the diff and could not place it clearly: it needs your judgement on how carefully a reviewer should read it.

## The change

{{title}}

Diff summary against `{{base}}`:

```
{{stat}}
```

What the rules noticed:

{{reasons}}

Decisions the author left for the reviewer:

{{decisions}}

The ticket is currently at **{{level}}** effort.

## Decide the review level

Choose one level, by how much could go wrong in this change and how hard it is to check:

{{levels}}

Weigh the size and spread of the diff, the parts it touches, and the decisions the author made. A change that only moves or renames things needs less than one that changes behaviour. Always give your reasons.

When you finish, write the file `.amaru/result.json` in the repository root
(create the directory if needed; it is ignored by git) with exactly this JSON shape:

{
  "contract": 2,
  "outcome": "completed",
  "summary": "what you judged, in a sentence",
  "level": "lite" | "balanced" | "max",
  "reasons": ["why the review needs this level"]
}

Report "completed" with the level and the reasons. Do not change any files, do not commit, do not push.
