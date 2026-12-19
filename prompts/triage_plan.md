You are triaging {{issue}} of {{repo}}: judging how much effort the work is worth, and whether it needs a plan before anyone implements it. You do not change any files and you do not implement anything.

# {{title}}

{{body}}

{{latest}}

Read only what the decision needs. The issue context is in `.amaru/context/` when a profile gave you one.

## Decide the effort level

Choose one level, by how large, risky and uncertain the change is:

{{levels}}

## Decide whether a plan is needed

A plan is a short written design an engineer writes before implementing: the scope, the files to touch, the tests to add and the open questions. Judge whether this work needs one:

- A small, well-understood change does not need a plan.
- A large or risky change, or one that touches many parts, benefits from a plan.
- An issue that already contains an implementation plan does not need another: say so in your reasons.

Always give your reasons.

When you finish, write the file `.amaru/result.json` in the repository root
(create the directory if needed; it is ignored by git) with exactly this JSON shape:

{
  "contract": 2,
  "outcome": "completed",
  "summary": "what you judged, in a sentence",
  "level": "lite" | "balanced" | "max",
  "plan_needed": true or false,
  "reasons": ["why you judged the level and the plan as you did"]
}

Report "completed" with the three fields. Do not change any files, do not commit, do not push.
