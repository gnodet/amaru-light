# AGENTS.md

Instructions for AI coding agents (Claude Code, Codex, etc.) working on this
repository.

## Project overview

Amaru Light is a personal daemon that turns GitHub and Jira issues into pull
requests using an agent CLI (Claude Code, Codex, IBM Bob, OpenCode, oh-my-pi, Kimi
Code or Grok Build). It is built in Rust with a React/TypeScript web interface.

### Repo layout

| Directory | What it holds |
| --- | --- |
| `src/` | Rust daemon: scheduler, lifecycle, agent drivers, store, settings, web API |
| `web/` | React/TypeScript web page (TanStack Router, Query, Tailwind CSS, Radix UI) |
| `forge/` | `amaru-forge` crate: the issue trackers (GitHub, another repository, Jira) and GitHub pull requests |
| `guard/` | `amaru-guard` crate: prompt injection classifier (ONNX Runtime) |
| `bot/` | `amaru-bot` crate: runs coding bots in containers |
| `plugin/` | `amaru-plugin` crate: what a plugin file (WebAssembly) declares, the interface it is written against (`wit/`) and the process that runs it |
| `support/` | `amaru-support` crate: what the crates share: child processes, commands that an operator follows (`terminal`), HTTP, the log, locks |
| `runtime/` | `amaru-runtime` crate: Amaru Runtime, the successor of the daemon. A preview that does no work yet; it never uses the daemon's crate (`src/`) |
| `agent-cli/` | `amaru-agent-cli` crate: the facts about each agent CLI, such as its package and how it signs in; for the daemon and Runtime |
| `workflow/` | `amaru-workflow` crate: workflow graphs, what makes one valid, and which step comes next; for the daemon and Runtime |
| `simhub/` | `simhub` crate (tests only): a stand-in for the GitHub and Jira APIs and `simhub-agent`, a scripted agent CLI, that `make itest` runs `amaru serve` against |
| `prompts/` | Prompt templates compiled into the binary |
| `examples/` | Example configuration files (loaded by tests), an example plugin in TypeScript, and the script that writes the index of a plugin marketplace |
| `design/` | Pencil design files for the web page |
| `tests/` | End-to-end CLI tests, and `amaru serve` against simhub (`serve.rs`, run by `make itest`) |
| `scripts/` | Build and packaging scripts |

### Key documents

Decisions and developer documentation are in the knowledge base,
[amaru-oss/amaru-docs](https://github.com/amaru-oss/amaru-docs), and not in
this repository. Use the [amaru-kb](.claude/skills/amaru-kb/SKILL.md) skill to
get it, search it and change it. A path that starts with `amaru-docs/` is a
path in it. Never add decisions or design documents here.

- [development](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/development.md) — building, testing, linting and CI
- [architecture](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/architecture.md) — principles, components, modules and the ticket lifecycle
- [CONTRIBUTING.md](CONTRIBUTING.md) — how to propose a change and what a pull request needs

## Pre-push checks

Run these before pushing. CI runs the rest: `make check` (every Rust test,
the slow modules included) and `make itest`.

```sh
make fmt-check    # cargo fmt --all -- --check
make clippy       # cargo clippy --locked --workspace --all-targets -- -D warnings
make test-fast    # cargo test --locked --workspace, without the slow modules (SLOW_TESTS in the Makefile: lifecycle::, scheduler::)
make web-check    # cd web && npm ci && npm run typecheck && npm run lint && npm run unused && npm run format:check && npm test && npm run build
```

`make test-fast` leaves out `lifecycle::` and `scheduler::`, which build real
Git repositories and take most of the time of `make test`. When your change
touches them, run their tests related to it by name:
`cargo test --locked -p amaru-light --lib -- <module or test name>`. For a
scenario of `tests/serve.rs`, build the scripted agent first (`cargo build
--locked -p simhub --bin simhub-agent`), then run that scenario alone:
`cargo test --locked -p amaru-light --test serve -- --ignored --exact <name>`.
`make check`, `make test` and `make itest` run everything, as CI does.

When you change the store, the migrations, or the start and stop of `runtime/`, run
`make test-postgres` too: it needs a PostgreSQL server at
`AMARU_TEST_POSTGRES`, and the other targets skip its tests.

When you only change Rust code, leave out `make web-check`. When you only
change files in `web/`, `make web-check` is enough.

Run `make image-check` too when you change the `Containerfile`, `packaging/`
or anything the image copies.

## Auto-fix

```sh
make fmt                      # fix Rust formatting (cargo fmt --all)
cd web && npm run format      # fix web formatting (Prettier)
```

## Before you build

- Replace, do not add. A change that brings a second implementation of
  something the code already does removes the first one in the same pull
  request. When it cannot, open an issue that says what is left to remove
  and what it waits for, and link it from the pull request. This is about
  duplicate code, never a reason to drop a feature. Another agent CLI or
  issue tracker behind its interface is not a second implementation, and
  neither is code that keeps older settings or stored data readable.
- Follow [review-architecture](.claude/skills/review-architecture/SKILL.md)
  on the design before you write a change that adds one of these: a setting,
  a database table or column, a ticket state or field, a workflow step kind
  or system action, a result file field, an agent driver, an issue tracker, a
  crate or a top-level module. Put the decision, and why nothing that exists
  could carry the change, in the pull request. When the decision is
  "redesign", change the design first; when you cannot settle it, stop and
  say what a person has to decide.

## Code rules

- No `unwrap`, `expect`, `panic` or `unsafe` outside tests.
- No `std::thread::spawn` or `std::thread::sleep` — the daemon runs on tokio.
- Use [Conventional Commits](https://www.conventionalcommits.org) for commit messages.
- A new setting needs an entry in the example files (`examples/`), which the tests load.
- Untrusted text must go through the prompt guard before an agent reads it.
  Untrusted text is anything written by third parties or produced by an
  automated source: issue titles, bodies and comments (GitHub or Jira),
  pull request reviews and comments, CI and project check output, and any
  new source of the same kind. Screen it with the helpers in
  `src/lifecycle/screen.rs` (`screen_or_block`, `screen_issue`,
  `screen_feedback`) on every path that puts it in a prompt, including
  workflow steps.
  - Exceptions: guidance a user gives directly (the web page, or
    `amaru guide` on the command line), and text Amaru produces itself
    (role text, prompt templates, handovers between steps).
  - Pick the `GuardInput` (`src/settings.rs`) that matches the kind of
    source. Add a variant only for a new kind, and update
    `default_guard_inputs` and `examples/` when you do.
- When running tests from an agent session, unset `CLAUDE_CONFIG_DIR` and
  `CODEX_HOME` first so the tests cannot touch the session's agent settings.
- A ticket's `number` is not always a GitHub issue number. In Jira
  projects it is the number part of the key, in `tickets_from` projects it
  is an issue in another repository, in fork tickets (`Kind::Fork`) it is
  an issue on the fork, in a ticket about a failed build it is
  the CI run (`Ticket::forge_item()` is the issue that reports it, if there is
  one), and in a ticket that adopted a pull request it is the pull request (an issue ticket that took over an
  existing pull request keeps the issue's number). `Ticket::kind` says
  which, and `Ticket::subject()` names and links it: ask them instead of
  `key`, `project.jira` or `tickets_from` (`Origin::Adopted` only says the
  ticket works on an existing pull request, whatever its number names),
  and look a ticket up with its kind (`Store::open_ticket(repo, kind,
  number)`).
  Never compare `number` with the pull request's number, and never pass
  it to a call that only accepts one kind. Reach the ticket's own issue or
  pull request through `Ticket::forge_item()` (comments and labels go
  through `lifecycle::comment_on`, `try_label` and `try_unlabel`) and its
  pull request through `Ticket::pr()`: both carry the repository, so do
  not pair `ticket.repo` with a number by hand.
- Outside `src/settings.rs` and the settings API (`src/web/api.rs`), never
  read `project.jira` or `project.tickets_from` to decide what to do.
  Ask the project's issue provider (`ProjectSettings::provider()`, the
  `IssueProvider` trait in `forge/src/provider.rs`) about the project's
  tracker, and `Ticket::subject()` about one ticket: its project may have
  moved to another tracker since. When neither answers your question, add a
  method there. How to add a tracker is in
  [conventions.md](.claude/skills/_reference/conventions.md#issue-trackers).
- Call GitHub through `Forge` or `TicketSource`, never by running `gh`: only
  `GhCli` (`forge/src/github/api.rs`) runs it, behind the `GitHubApi` trait
  (`src/diagnostics.rs` checks `gh` itself). Tell a missing thing from another
  failure with `forge::is_not_found`, not by searching the error's text.
- A change to the lifecycle must work on every path that reaches the same
  code. Check each of these and say in the pull request which ones apply:
  - the built-in workflows (Default, Adopt, Analysis, Review, Backport, and
    the three for failed builds) and a workflow of the project's own
    (`src/lifecycle/graph/`);
  - Jira, `tickets_from` and adopted tickets, not only GitHub issues;
  - tickets in a terminal state (`State::is_terminal`): DONE
    normally means the pull request merged, so never push to its branch
    or reopen it into review.
- `Store::save` overwrites the whole ticket row. Change a ticket only from
  the job that owns it. To change another ticket (a dependent, a parent),
  skip it while it is running, or let its own job make the change.
- Do not swallow errors. `unwrap_or(false)`, `unwrap_or_default()` and
  `if let Ok(..)` on a store or forge result hide failures: propagate with
  `?`, or log the error and say in a comment why going on is safe. An
  optional fetch (extra context, a referenced issue) logs and continues
  instead of failing the whole turn.
- Do not match on `DriverKind` outside `src/agent/`: ask `DriverKind::cli()`,
  and add a field to `Cli` (`agent-cli/src/lib.rs`) for a new fact about an
  agent CLI. Comparing two drivers with `==`, such as an account's with its
  runtime's, is fine.
- Run processes through `process::run` / `process::capture` (they have
  timeouts and cancellation), and git through the existing async helpers.
  Never call `std::process::Command` from async code. A process that runs code
  nobody vouches for gets none of the daemon's environment
  (`process::spawn_bare`, for plugins).
- Call a server that has no command-line tool of its own through `HttpClient`
  (`support/src/http.rs`): it keeps tokens off the command line, and a test can
  answer in its place. Do not run `curl` anywhere else in the daemon.
- Ask Git, not GitHub, about what was just pushed: GitHub updates a pull
  request's head asynchronously, so use the worktree's `HEAD`. Never
  force-push over commits that are not in the worktree, and after a
  squash or rebase merge of a parent branch rebase with `--onto`.
- Do not add `#[allow(clippy::...)]`. Fix the shape instead: split the
  function, take a struct, or box a large field. If an allow is the only
  way, say why in a comment and in the pull request.
- Keep comments that are still true. When the change makes a doc comment, a
  prompt template or UI text wrong, fix it in the same pull request: search
  for the old behaviour's wording. When it makes a note in the knowledge base
  wrong, open the pull request in `amaru-docs` first, link the two both ways,
  and merge that one first.
- Each GitHub or Jira call in a turn costs rate limit and time. Do not add
  calls that run on every turn without saying how many in the pull request.

## Tests

- A regression test must fail without the fix. Drive the real path (for a
  race, interleave the two sides; for a scheduler change, run the loop),
  not a state written directly into the store.
- Assert the outcome that matters, not just that the call returned: where
  the commit ended up, that a collaborator's commit survives, that the
  wake was sent.
- Make test doubles behave like the real thing where it matters to the
  change: a fake ticket source that rejects pull request numbers, a fake
  merge that moves upstream `main`. When a fake accepts what the real one
  refuses, the test hides the bug.
- Keep test names, comments and data in step with what they check: a limit
  test needs more rows than the limit.
- A change to what the bot does on GitHub or with the agent (intake, a
  lifecycle or review step, recovery from a failure or restart, a driver)
  needs an end-to-end scenario in `tests/serve.rs` besides its unit tests:
  play the people through simhub, script the agent, assert what they see,
  and end with `check_invariants`. A bug fix in those areas gets one when
  the bug reproduces there. See CONTRIBUTING.md, "Testing a change".

## Pull requests

- The description must match the diff. Before you open or update a pull
  request, read the diff and remove any claim it does not show. Do not
  say an issue is fixed when only part of it is; say what is left.
- Fill in "How it was tested" with the tests you added and what you ran.
  An empty section is not acceptable.
- List decisions a reviewer should check, and known limitations.
- Keep the change to one thing. Work you find along the way goes in a new
  issue, linked from the pull request.

## UI and Design Guidelines

When a pull request includes UI changes, all applicable guidelines in this section must be followed.

### Design consistency

- Strictly follow the existing design system. Never invent colors, typography, spacing, shadows, border radii, or other design tokens.
- Reuse existing design tokens, styles, and components whenever possible.
- If a required design token or component does not exist, evaluate whether the existing design system can accommodate the requirement before introducing anything new.
- New UI components must be implemented in the application and added to `design/amaru-light.pen`, following the existing design system and component conventions.
- Document new components and their variants, states, and usage conventions as appropriate.
- Preserve visual consistency across existing screens and components.

### Pencil design file

- The canonical Pencil design file is `design/amaru-light.pen`.
- Keep `design/amaru-light.pen` synchronized with the implemented UI.
- When introducing new components or significantly changing existing UI, update the corresponding designs in `design/amaru-light.pen` using [Pencil](https://www.pen.dev/).
- Pencil can be used in either headless or graphical mode, depending on the available environment and workflow.
- Never create duplicate Pencil files or alternative design files elsewhere in the repository.
- Updating `design/amaru-light.pen` is recommended but is not a merge blocker.
- If the design file is not updated as part of the pull request, create a follow-up GitHub issue describing the required design synchronization work. Reference that issue in the pull request.

### Screenshots

- Do not take screenshots or add them to pull requests: a reviewer does
  that after reviewing (see [development](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/development.md#screenshots)).
- When a change adds or alters a screen, add it to `SCREENS` in
  `web/e2e/screenshots.spec.ts`, and give `web/e2e/fixtures.ts` the API
  answers it needs, so that the screenshots show the change.
- Fixtures hold made-up data only: never credentials, tokens or real user
  data.

### Component states and responsiveness

- New components must account for all relevant interaction states, including loading, empty, error, disabled, hover, focus, and active states, where applicable.
- Ensure UI changes preserve accessibility and keyboard navigation.
- Maintain responsive behavior across supported screen sizes, especially desktop and mobile.
- Reuse existing responsive patterns and breakpoints instead of introducing arbitrary values.

### Frontend dependencies

- Avoid adding frontend dependencies unless they provide clear and necessary value.
- Before introducing a dependency, check whether the requirement can be satisfied with existing libraries, components, browser APIs, or project utilities.
- Prefer native platform capabilities and existing project dependencies over introducing new packages.
- Avoid dependencies that duplicate existing functionality.
- Any new dependency must have a clear justification in the pull request.

### Asset format preference

When selecting or introducing visual assets, prefer the following formats, in order:

1. **SVG** — preferred for icons, logos, illustrations, and scalable vector graphics.
2. **WebP** — preferred for photographic and raster images where vector graphics are not suitable.
3. **PNG** — use when lossless raster quality, transparency, or compatibility is required.
4. **JPEG/JPG** — use primarily for photographs when the alternatives are not appropriate.

- Prefer vector assets whenever possible.
- Optimize raster assets for web delivery.
- Avoid unnecessarily large assets and redundant image formats.
- Do not replace existing assets or introduce new ones without considering their impact on bundle size and visual quality.
