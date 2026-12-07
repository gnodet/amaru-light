# Architecture

How Amaru Light is built: its principles, components, modules and the
ticket lifecycle in the code. For using and operating it, see the
[documentation](../README.md#documentation).

Amaru Light is one Rust binary, `amaru`, plus the separate `amaru-guard`
crate. It is a long-running daemon for one person: it claims GitHub or Jira
issues, works each one in a single agent CLI session, opens a pull request
on GitHub and keeps fixing it from review feedback and CI until a human
merges it. It never merges.

## Goals and non-goals

Goals:

- Autonomy for one person, with as few moving parts as possible.
- About as fast and token-efficient as using an agent CLI by hand.
- Reliable: survives restarts, retries transient failures, and explains every
  stop on the ticket.
- Runs unattended for days on a laptop, a home server or a cloud VM.

Non-goals: team features (multi-tenancy, RBAC), auto-merge, agent SDKs, a
general-purpose workflow engine. Projects can shape how their tickets run
with [project workflows](#project-workflows), but those run on the same
lifecycle, one ticket at a time.

## Principles

1. **One agent session per ticket.** Implementation, check fixes and review
   fixes all resume the same CLI session. When a session cannot be resumed,
   a new one starts with a context pack: the issue, the current diff and the
   review threads.
2. **Deterministic orchestrator.** Rust owns tickets, worktrees, branches,
   checks, pushes, pull requests and labels. The agent writes code. No
   language model picks the work.
3. **Structured results.** At the end of every step the agent writes
   `.amaru/result.json` (`src/contract.rs`), git-ignored through
   `.git/info/exclude`. Nothing is scraped from prose. A missing or invalid
   file triggers up to two resumes asking for it (`prompts/missing_result.md`).
   A `blocked` result needs a `blocker` of kind `decision`, `access`,
   `external` or `unsafe`. One without it, or about something the daemon or
   the agent handles (pushing, pull requests, rebases, conflicts, checks that
   only run after the push), gets a challenge turn in the same session
   (`prompts/challenge.md`), at most twice, before the ticket blocks with the
   agent's reason. The `assumptions` go into the pull request body under
   "Decisions to review".
4. **Verification gates the work.** Checks are real commands run by the
   daemon; failures go back into the session, up to `max_fix_rounds`. A
   failed local check runs once more before a round is spent on it. When the
   rounds run out, another signed-in agent gets one turn
   (`prompts/second_opinion.md`) before the ticket blocks.
5. **Every stop is explained on the ticket.**
6. **Typed configuration.** Every settings struct uses
   `deny_unknown_fields`, so an unknown key fails at startup.
7. **The pull request holds only the change.** The agent lists in `files`
   every path the branch adds, changes or deletes. The daemon commits the
   changes to tracked files and only the new files listed, so build output,
   logs and notes stay in the worktree. Before every push it sends back any
   file the branch changes that is not listed (`prompts/scope.md`), at most
   twice per push, then takes out what is left itself with a commit "Leave
   out files unrelated to the change", unless no file of the branch is
   listed. A branch that changed on the way goes through the checks again.

## Components

| Component | Role | Implementation |
| --- | --- | --- |
| Scheduler | Intake, the ticket queue, worker slots, polling pull requests, retention | `src/scheduler.rs`, `src/scheduler/` |
| Lifecycle | One ticket's steps, its session and review rounds | `src/lifecycle/` |
| Workflows | Versioned step graphs per project, and the runs that follow them | `src/workflow/`, `src/lifecycle/graph.rs`, `src/db/workflows.rs` |
| Ticket source | List, claim, comment on and label issues; dependencies | GitHub through `gh`, Jira through its REST API and `curl` (`src/forge/`) |
| Forge | Push branches, open pull requests, read reviews and checks, reply | GitHub through `gh` (`src/forge/github.rs`) |
| Agent drivers | Start and resume sessions, stream events, cancel | Claude Code, Codex, IBM Bob and OpenCode (`src/agent/`) |
| Workspace | Mirror clone, one worktree per ticket, retention | Git worktrees (`src/worktree.rs`, `src/cleanup.rs`) |
| Checks | The project's commands, with timeouts | `sh -c` (`src/checks.rs`) |
| Store | Tickets, states, session IDs, the event log, and the settings set on the web page | SQLite (`src/db.rs`) |
| Settings | The optional daemon file composed with stored runtimes, projects, policy and secrets; rebuilt live | `src/settings.rs`, `src/settings/stored.rs`, `src/live.rs`, `src/configure.rs` |
| Web interface | The pages and JSON API served by `amaru serve` | `src/web/`, assets in `web/` |
| Prompt guard | Screens untrusted text before the agent reads it | `src/guard.rs`, `src/lifecycle/screen.rs`, crate `guard/` |

The daemon acts as a separate bot GitHub account; its token comes from
`GH_TOKEN`, either in the daemon's environment or stored as a secret.

Settings have one owner each. The daemon file (optional) declares bootstrap
keys and, for installations managed as code, runtimes, projects and policy
keys; those are read only on the web page. Everything else is set on the web
page, stored in SQLite and applied at once: a change rebuilds the services
snapshot (`Live`), which the scheduler and requests take afresh while a
running job keeps the one it started with. `SIGHUP` reads the file again. See
[configuration-architecture.md](configuration-architecture.md).

### Agent drivers

| Driver | New session | Resume |
| --- | --- | --- |
| `claude` | `claude -p --output-format stream-json --verbose` | `--resume <session>` |
| `codex` | `codex exec --json` | `codex exec --json resume <session>` |
| `bob` | `bob run --format stream-json --trust` | `--resume <session>` |

Each step has a wall-clock budget (`step_timeout`) and an idle timeout. A
turn of the ticket's own session that exhausts `step_timeout` is resumed
twice (`prompts/timeout.md`), then the ticket blocks. An idle or failed turn
is resumed after a pause (1, 5, 15, then 60 minutes); the fifth error in a
row blocks the ticket.

## Ticket lifecycle

The states are `TicketState` in `src/ticket.rs`; the steps are in
`src/lifecycle/steps.rs`.

```text
QUEUED -> PREPARING -> IMPLEMENTING -> CHECKING -> [SELF_REVIEW] -> PUBLISHING
                            ^              |
                            +-- fails -----+
PUBLISHING -> AWAITING_REVIEW -> DONE (a human merged the pull request)
                  |      ^
                  v      | push and reply
              ADDRESSING_REVIEW
QUEUED -> WAITING (a dependency has no pull request yet) -> QUEUED
any state -> BLOCKED (reason posted on the issue) | CANCELLED (issue closed)
```

An issue claimed for analysis (`intake.analyze_label` or `--analyze`) takes
`PREPARING -> ANALYZING -> DONE`: the agent writes `.amaru/analysis.md`,
the daemon posts it on the issue, and nothing is pushed
(`src/lifecycle/analyze.rs`).

A worker slot is held only for agent work: a ticket in `AWAITING_REVIEW`,
or in `CHECKING` with no failed check for the agent to fix, does not use
one. Review rounds,
rebases and CI fixes are in `src/lifecycle/review.rs`; directions from
`amaru guide` in `src/lifecycle/guide.rs`.

## Project workflows

The engine owns the lifecycle, the project defines the workflow, and the
agent owns the implementation.

A workflow is a graph of steps (`src/workflow/model.rs`): agent steps,
human steps (an approval or a form), system steps that wrap the built-in
pipeline's work (run checks, self review, publish, await and address the
review, post an analysis), conditions, parallel splits and joins, and ends.
Connections follow an outcome: `completed`, `failed`, `blocked`,
`needs_input` or `handover`. A condition's connections carry predicates
over earlier steps' outputs (`src/workflow/predicate.rs`), data and never
code.

- **Versions.** Edits make a draft; publishing checks it
  (`src/workflow/validate.rs`) and freezes it. A run pins the version it
  started with, so later edits never change it.
- **Runs are ticket-bound.** An issue's first label with a mapping picks
  the workflow, else the project's default mapping; with no mapping the
  ticket takes the built-in pipeline above. A run can also start from the
  web page. The built-in Default workflow (`src/workflow/builtin.rs`)
  reproduces that pipeline as a graph.
- **The engine decides.** `src/workflow/plan.rs` computes, as pure
  functions, which steps follow a step that ended. `src/lifecycle/graph.rs`
  runs them in the ticket's job, so steps on parallel branches run one at
  a time and a restart runs an interrupted step again. Each transition is
  one transaction.
- **Agent steps run under a contract.** The step's objective, scope,
  constraints, criteria, stop conditions and output fields go into the
  prompt, with what earlier steps reported and handed over. The agent
  plans, implements, tests and fixes on its own, then writes a result with
  `"contract": 2` (`src/contract.rs`). The engine checks the outputs and
  any handover target against the step, and asks again
  (`prompts/step_challenge.md`) before it fails the step.
- **People step in through requests.** An approval, a form, an agent's
  essential question or a stopped step opens an intervention: the ticket
  blocks with its reason on the issue, and the answer on the web page (or
  removing the label) resumes the run (`src/lifecycle/graph/human.rs`).
  Non-essential questions are posted on the issue and the run goes on.

The web page draws a workflow with React Flow: a designer under the
project's Workflows tab, and a live monitor for each run.

## Runtime and safety

- One process; polling (60 seconds by default), no webhooks.
- Each state transition is stored before its side effect, and side effects
  are idempotent, so a restart resumes where it stopped. Check results are
  saved per commit, so a restart does not run again the checks that passed.
- Transient errors retry with backoff and do not consume fix budgets.
- No merges. Pushes only to branches the daemon created; a rebased branch
  is pushed with `--force-with-lease`.
- Worktrees separate changes but are not a sandbox: the agent and the checks
  run with the daemon user's permissions. Run the daemon in a container or a
  VM.

## Modules

| Module | Role |
| --- | --- |
| `bin/amaru.rs`, `app.rs` | Command line and wiring |
| `actions.rs` | What a person can do to tickets, shared by the CLI and the web interface |
| `scheduler.rs`, `scheduler/` | Intake, the run loop, keeping tickets in step with GitHub, taking work only for signed-in agents |
| `lifecycle/` | Steps, turns, review rounds, analysis, guidance, screening |
| `workflow/`, `db/workflows.rs`, `lifecycle/graph.rs`, `lifecycle/graph/` | Workflow graphs, their checks and planning; versions, runs and requests in the store; running a ticket through its workflow |
| `agent/` | Claude Code, Codex, IBM Bob and OpenCode drivers |
| `forge/` | GitHub issues and pull requests through `gh`, Jira issues through `curl` |
| `contract.rs`, `prompts.rs` | The result file and the prompts |
| `worktree.rs`, `cleanup.rs` | Mirror clone, worktrees, disk retention and `amaru clean` |
| `checks.rs`, `process.rs` | Project checks and child processes |
| `db.rs`, `ticket.rs`, `settings.rs` | State, ticket states and configuration |
| `settings/stored.rs`, `db/config.rs`, `configure.rs`, `live.rs` | Settings set on the web page: provenance, storage, validated changes and the live snapshot |
| `diagnostics.rs` | The checks `amaru doctor` prints and the setup shows |
| `guard.rs` | Running the prompt guard on untrusted text |
| `agents.rs`, `db/agents.rs`, `lifecycle/profile.rs` | Roles, versioned resources, agent profiles and accounts; what a profile adds to a turn |
| `web/` | The web page and its JSON API: the setup (`/api/setup`), projects, runtimes, policy, secrets, accounts, roles, resources, profiles, workflows, runs and requests under `/api/...`, the disk page; the first-start token (`web/token.rs`) |
| `login.rs`, `setup.rs`, `install.rs` | Signing agent CLIs in, running their setup steps, installing them |
| `init.rs` | Process 1 in a container: reaping orphaned processes |
| `testing.rs` | Test doubles: an in-memory forge, a scripted agent CLI and local Git remotes |
| `guard/` (crate `amaru-guard`) | The prompt guard: model download and ONNX inference |

The prompts in `prompts/` are compiled into the binary. An installation can
override one by putting a file with the same name in a `prompts/` directory
next to the daemon file (or in the daemon's home directory when there is no
file).

Configuration lives in `src/settings.rs`; `examples/amaru.yaml`,
`examples/daemon.yaml` and `examples/project.yaml` are loaded by the tests, so
they stay valid.
