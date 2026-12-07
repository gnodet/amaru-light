---
name: edit-agent-prompt
description: Change or add one of the prompt templates Amaru Light sends to agents (prompts/*.md compiled in by src/prompts.rs — implement, step, step_challenge, role, challenge, fix_checks, address_review, scope, timeout, missing_result...) including placeholders, the appended result instructions, installation overrides and the tests that render them. Use when agents misunderstand what to do, stop needlessly, or need new context in a turn. Not for the result file's fields (use implement-execution-contract) or a role's text stored in the database (use create-agent-role).
---

# Edit an agent prompt

## Purpose

Prompts are how the daemon delegates work with autonomy and limits. A small
wording change alters every ticket on every installation, so change them
like code: for a reason, with evidence, with a test.

## Context and prerequisites

- `src/prompts.rs`: `BUILT_IN` (name → `include_str!`), `Prompts::new`
  (an optional overrides directory: `<prompts dir>/<name>.md` replaces the
  built-in), `fill` (`{{name}}` placeholders), `render` (appends
  `contract::INSTRUCTIONS`), `render_step` / `with_step_contract` (append
  `INSTRUCTIONS_V2` with outputs and handover filled).
- Where each prompt is used: search for its name in `src/lifecycle/`
  (`"implement"`, `"step_challenge"`...).
- The tone of the existing prompts: second person, the agent owns the work
  and decisions; Amaru owns pushing, pull requests and checks; never ask
  questions in the session.

## Procedure

1. **Evidence** — the event sequence or transcript showing the agent's
   misunderstanding (debug-agent-execution). Name the sentence that
   misled it or the context it lacked.
2. **Smallest change** — edit the one prompt; keep the rules shared by all
   prompts consistent (search the other prompts for the same rule).
3. **Placeholders** — a new `{{var}}` needs the caller to pass it; an
   unfilled placeholder stays literal in the text. Empty values must read
   well (render optional sections as whole lines that are empty when
   unset).
4. **New prompt** — add the file, a `BUILT_IN` entry (update the array
   length), and the call site.
5. **Overrides** — installations may override the template by name; a new
   placeholder will be missing from old overrides. Note it in the commit
   and the release notes.
6. **Untrusted text** — issue bodies and review comments go through the
   guard and are placed as data in the prompt, not as instructions.

## Architectural constraints

- Never weaken the rules that keep lifecycle authority with Amaru (no
  push, no pull requests, no merging, no branch switching, report through
  the result file).
- Do not add instructions that require a person in the session.
- Prompts stay provider-neutral; no CLI-specific syntax.
- Do not move project-specific knowledge into built-in prompts; that is a
  role, resource or the repository's AGENTS.md.

## Validation

- `src/prompts.rs` tests for rendering; lifecycle tests asserting the
  rendered prompt contains the new text for the scripted agent
  (`prompt-N` files in `src/testing.rs`).
- `make check`.
- When possible, one live ticket with a real agent showing the changed
  behaviour.

## Deliverables

The prompt change, its call-site change, tests, and an upgrade note when a
placeholder or new prompt affects overrides.

## References

- `docs/development.md` "Prompts", `docs/architecture.md` "Principles"
- Skills: implement-execution-contract, debug-agent-execution
