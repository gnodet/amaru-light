---
name: create-agent-adapter
description: Add support for a new agent CLI (a driver) to Amaru Light, or change an existing one (Claude Code, Codex, IBM Bob, OpenCode) — turn arguments, session resume, stream-json parsing into AgentEvents, cost and turn usage, environment, accounts and config directories, sign-in, install, setup and its web runtime card. Use when integrating a new coding agent CLI or fixing how one is driven. Not for roles, profiles or prompts (use create-agent-role or define-agent-capabilities).
---

# Create an agent adapter

## Purpose

Amaru drives agent CLIs, not SDKs: one resumable, streaming session per
ticket. An adapter (a `Driver` in `src/agent/`) turns a `Turn` into
command-line arguments and the CLI's output stream into events and a
`TurnResult`. Everything provider-specific stays in the adapter and in the
driver's defaults; the lifecycle never branches on the provider.

## Context and prerequisites

- `src/agent/mod.rs`: `Turn`, `AgentEvent` (`Session`, `Text`, `Tool`,
  `Retry`, `Finished`), `TurnResult` (`session_id`, `text`, `is_error`,
  `cost_usd`, `turns`, `exit`, `stderr`, `retry`), `trait Driver` (`args`,
  `parse`, `env`), `Agent::run` (timeouts, idle detection and cancellation
  come from `process::run_watched`, not the driver).
- Existing drivers to copy: `claude.rs` (simplest), `codex.rs`,
  `opencode.rs` (sets a config directory through `env`), `bob.rs` (keeps
  state across lines).
- Every place a driver kind is listed — find them with
  `grep -rn DriverKind src`: `DriverKind` and its defaults in
  `src/settings.rs` (package, install, login, login status, logout),
  `provider` and `account_variable` in `src/agents.rs`, the config
  directory and instructions file in `src/setup.rs`, `src/install.rs`,
  `src/web/runtimes.rs`, `src/web/profiles.rs`, `src/db/agents.rs`;
  `Driver` in `web/src/lib/api/types.ts` and the runtime card.
- The CLI's own documentation for its headless/JSON mode, resume flag,
  sign-in and where it keeps credentials. Fetch current docs; do not rely
  on memory.

## Procedure

1. **Check the CLI can be driven**: a non-interactive mode reading the
   prompt from stdin, a machine-readable event stream, a session id it
   prints and a way to resume it. Without resume, say so: the daemon's
   "one session per ticket" principle then falls back to a context pack
   on every turn — get the user's approval first.
2. **Driver** — `src/agent/<name>.rs` implementing `Driver`. `args` builds
   a new or resumed turn and appends `settings.args` last; `parse` reads
   one line, updates `TurnResult`, and returns at most one event. Ignore
   lines it does not know. Report reconnects as `AgentEvent::Retry` so idle
   detection does not count them as progress.
3. **Usage** — fill `cost_usd` and `turns` when the CLI reports them;
   leave them `None` otherwise. Do not estimate.
4. **Errors** — set `is_error` from the CLI's own error flag; the process
   exit code is recorded by `Agent::run`. Do not swallow stderr.
5. **Accounts** — find the variable or flag that moves the CLI's config
   directory, so two accounts never share credentials
   (`account_variable`, `setup.rs`). If none exists, accounts for that
   driver must be refused, not shared.
6. **Kind and defaults** — add the `DriverKind` variant and every match
   arm the compiler asks for: npm package or install command, login,
   login status, logout, provider name, instructions file name.
7. **Web** — add it to `Driver` in `types.ts` and anything that lists
   drivers on the Runtimes page. Use create-ui-component if the card needs
   a new state.
8. **Docs and examples** — the drivers table in `docs/architecture.md`, a
   commented runtime in `examples/daemon.yaml`.

## Architectural constraints

- No provider SDKs; drive the CLI through `process`.
- Do not force capabilities a CLI lacks (tool events, cost); leave them
  empty.
- Do not add a trait method for one provider; use `env` or the settings.
- The agent never pushes or opens pull requests whatever the CLI allows;
  the result contract tells it so.
- Tests must not touch real credentials or network.

## Validation

- Unit tests in the driver file: `args` for new and resumed turns (model,
  extra args last); `parse` over a recorded stream sample including a
  malformed line, an error result and the session id.
- A run through `Agent::run` with a fake CLI script, as in the tests at
  the bottom of `src/agent/mod.rs`.
- `src/settings.rs` tests load `examples/daemon.yaml` with the new runtime.
- `env -u CLAUDE_CONFIG_DIR -u CODEX_HOME make check`, `make web-check`.
- By hand, when the CLI is installed: `amaru doctor`, sign in from the
  Runtimes page, run one ticket ([validation.md](../_reference/validation.md)).

## Deliverables

The driver with tests, the kind wired through settings, accounts, setup and
the web page, and the docs table and example updated.

## References

- `docs/architecture.md` "Agent drivers"
- Skills: debug-agent-execution, create-agent-role
