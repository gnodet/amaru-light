# Amaru Light engineering skills

Reusable procedures for coding agents working on this repository. Each skill
encodes how a kind of change is made here: what to read first, the order of
work, the rules to keep, and how to prove the result.

These are skills for agents that *develop* Amaru Light. They are not the
"skill" resources the daemon gives its own agents (`ResourceKind::Skill` in
`src/agents.rs`), which are data in the daemon's database.

## Format and discovery

- One directory per skill, holding a `SKILL.md` with YAML front matter
  (`name`, `description`) in the [Agent Skills](https://agentskills.io)
  format. The `name` equals the directory name.
- Claude Code loads them from `.claude/skills/` automatically and picks
  one by its `description`; a user can also call one as `/<name>`.
- Other agents (Codex, OpenCode, IBM Bob): read this catalog, pick the
  skill whose "Use when" matches the task, and read its `SKILL.md` before
  starting.
- Shared knowledge lives once, in `_reference/`, and skills link to it:

| Reference | Holds |
| --- | --- |
| [engine-model.md](_reference/engine-model.md) | Who owns the lifecycle, definition vs execution, node kinds and outcomes, invariants, the two result contracts, handover and interventions, what is not implemented |
| [conventions.md](_reference/conventions.md) | Rust, store, API, web page and writing conventions |
| [validation.md](_reference/validation.md) | Gates per change, environment traps, seeing UI changes, reporting |
| [pencil.md](_reference/pencil.md) | Pencil-first workflow, the structure of `design/amaru-light.pen`, gotchas |

## Catalog

### Product and feature development

| Skill | Use when | Composes |
| --- | --- | --- |
| [create-feature](create-feature/SKILL.md) | A change spans several layers (store, API, UI, docs) | analyze-requirement, review-architecture, create-ui, implement-api, create-database-change, implement-feature-tests, document-feature, review-code |
| [analyze-requirement](analyze-requirement/SKILL.md) | Before planning any non-trivial issue; asked to scope or analyze | — |
| [implement-api](implement-api/SKILL.md) | A new or changed `/api/...` endpoint and its TS client | create-database-change |
| [create-database-change](create-database-change/SKILL.md) | Stored data changes shape: tables, columns, stored JSON | — |
| [add-setting](add-setting/SKILL.md) | Behaviour must become configurable in the daemon or project file | document-feature |
| [implement-feature-tests](implement-feature-tests/SKILL.md) | Choosing and writing tests for a change | — |

### Workflow and orchestration

| Skill | Use when | Composes |
| --- | --- | --- |
| [define-workflow](define-workflow/SKILL.md) | Modelling a project's process as a workflow, label mappings, publishing | implement-execution-contract |
| [create-workflow-step](create-workflow-step/SKILL.md) | A new node kind, system action or step option | create-step-executor, implement-react-flow-editor, implement-feature-tests, document-feature |
| [create-step-executor](create-step-executor/SKILL.md) | How a step runs inside the ticket's job | improve-observability |
| [implement-execution-contract](implement-execution-contract/SKILL.md) | Contract fields, step prompt, result file v2, validation and challenges | edit-agent-prompt |
| [implement-handover](implement-handover/SKILL.md) | Handover between steps, questions, interventions, resumption, retries | implement-ui-interactions |
| [recover-workflow-run](recover-workflow-run/SKILL.md) | Runs stall, loop, end wrongly or do not resume | debug-issue |
| [cross-project-workflow](cross-project-workflow/SKILL.md) | Work that spans projects or repositories (not implemented yet: design first) | analyze-requirement, review-architecture, implement-handover |

### AI agents and runtime

| Skill | Use when | Composes |
| --- | --- | --- |
| [create-agent-adapter](create-agent-adapter/SKILL.md) | A new agent CLI driver, or fixing how one is driven | debug-agent-execution |
| [create-agent-role](create-agent-role/SKILL.md) | A new role or profile, or changing how roles work | define-agent-capabilities |
| [define-agent-capabilities](define-agent-capabilities/SKILL.md) | What agents may do; autonomy vs lifecycle authority | — |
| [edit-agent-prompt](edit-agent-prompt/SKILL.md) | Changing or adding a prompt template in `prompts/` | — |
| [debug-agent-execution](debug-agent-execution/SKILL.md) | An agent turn or step failed, looped, or stopped needlessly | recover-workflow-run |

### UI and design system (Pencil first)

| Skill | Use when | Composes |
| --- | --- | --- |
| [create-ui](create-ui/SKILL.md) | A new page, tab or flow | create-ui-component, implement-ui-interactions, extend-design-system, implement-api |
| [create-ui-component](create-ui-component/SKILL.md) | A reusable component that does not exist yet | extend-design-system |
| [extend-design-system](extend-design-system/SKILL.md) | A token, variant or visual rule; fixing an audit item | — |
| [implement-react-flow-editor](implement-react-flow-editor/SKILL.md) | The workflow designer or run monitor | implement-ui-interactions |
| [implement-ui-interactions](implement-ui-interactions/SKILL.md) | Wiring controls, forms, dialogs, feedback | — |

### Engineering quality and operations

| Skill | Use when | Composes |
| --- | --- | --- |
| [debug-issue](debug-issue/SKILL.md) | Any bug with an unknown cause | debug-agent-execution, recover-workflow-run |
| [review-architecture](review-architecture/SKILL.md) | Before building a new module, table, step kind, contract field or boundary | — |
| [review-code](review-code/SKILL.md) | Reviewing a diff or pull request | — |
| [improve-observability](improve-observability/SKILL.md) | Hard-to-explain stops, waits or decisions; events for a new feature | — |
| [document-feature](document-feature/SKILL.md) | Docs, examples or skills no longer match the code | — |
| [prepare-release](prepare-release/SKILL.md) | Cutting a release or early-access build, release notes | — |

## Choosing a skill

```text
New issue? ─────────────► analyze-requirement ─► create-feature (multi-layer)
                                                └► the one specialised skill (single layer)
Bug? ──► agent turn ─────► debug-agent-execution
     ├─► run state ──────► recover-workflow-run
     └─► anything else ──► debug-issue
Workflow graph (data) ───► define-workflow
Workflow engine (code) ──► create-workflow-step → create-step-executor → implement-execution-contract
Screen / component ──────► create-ui / create-ui-component (Pencil first)
Review ──────────────────► review-architecture (design) / review-code (diff)
```

## Prerequisites shared by most skills

- Rust at `rust-toolchain.toml`, Node.js 22+, a C compiler; podman or
  docker for image checks ([validation.md](_reference/validation.md)).
- The Pencil MCP tools for any UI work.
- `gh` for issues and pull requests.

## Maintaining the library

- A skill states what the code does today. When code moves, update the
  skill or reference in the same change (document-feature).
- Add a skill only for a recurring kind of work with its own procedure;
  extend an existing one otherwise.
- Keep `description` specific: what it does, "Use when", "Not for".
