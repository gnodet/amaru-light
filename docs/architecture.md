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
   listed. Only a turn in which the agent answered counts. A new file taken
   out leaves the worktree too, so that the checks, which a branch that
   changed on the way goes through again, do not pass because of it.

## Components

| Component | Role | Implementation |
| --- | --- | --- |
| Scheduler | Intake, the ticket queue, worker slots, polling pull requests, retention | `src/scheduler.rs`, `src/scheduler/` |
| Lifecycle | One ticket's steps, its session and review rounds | `src/lifecycle/` |
| Workflows | Versioned step graphs per project, and the runs that follow them | `src/workflow/`, `src/lifecycle/graph.rs`, `src/db/workflows.rs` |
| Ticket source | List, claim, comment on and label issues; dependencies | GitHub through `gh`, Jira through its REST API and `curl` (`forge/src/`) |
| Issue provider | What a project's tracker answers without a call: the kind of its tickets, how its issues are named and linked, where they live, which account it needs, and which ticket source serves it | The project's own issues, another repository's, and Jira (`forge/src/provider.rs`) |
| Forge | Push branches, open pull requests, read reviews and checks (through ETag-conditional GETs), reply and resolve review threads, re-request reviews | GitHub (`forge/src/github.rs`), whose API is reached through the `GitHubApi` trait; `GhCli` implements it with `gh` (`forge/src/github/api.rs`) |
| Agent drivers | Start and resume sessions, stream events, cancel | Claude Code, Codex, IBM Bob and OpenCode (`src/agent/`) |
| Workspace | Mirror clone, one worktree per ticket, retention | Git worktrees (`src/worktree.rs`, `src/cleanup.rs`) |
| Checks | The project's commands, with timeouts | `sh -c` (`src/checks.rs`) |
| Store | Tickets, states, session IDs, the event log, and the settings set on the web page | SQLite (`src/db.rs`) |
| Settings | The optional daemon file composed with stored runtimes, projects, policy and secrets; rebuilt live | `src/settings.rs`, `src/settings/stored.rs`, `src/live.rs`, `src/configure.rs` |
| Web interface | The pages and JSON API served by `amaru serve` | `src/web/`, assets in `web/` |
| Prompt guard | Screens untrusted text before the agent reads it | `src/guard.rs`, `src/lifecycle/screen.rs`, crate `guard/` |
| Bot runner | Runs coding bot images on a host and scaffolds new ones; not part of the daemon | crate `bot/` (`amaru-bot`) |

The daemon acts as a separate bot GitHub account; its token comes from
`GH_TOKEN`, either in the daemon's environment or stored as a secret.

The GitHub instance is github.com unless the daemon file's `github_host` (or
`AMARU_GITHUB_HOST`) names another one: a GitHub Enterprise Server host or a
`<name>.ghe.com` subdomain. It is read once, at the start. Mirrors clone from
`https://<host>/`, issue and pull request URLs are parsed and built on it, and
every child process, agents included, gets `GH_HOST=<host>`
(`process::child_env`). `gh` reads `GH_TOKEN` only for github.com and
`*.ghe.com`, so for a Server host the token is also passed as
`GH_ENTERPRISE_TOKEN`, unless one is set already. Git still needs credentials
for the host: `gh auth setup-git --hostname <host>`, or a
`credential.https://<host>.helper`.

Polling a ticket in review is kept cheap. Every REST GET the poll makes
(`GitHub::get`) carries an `If-None-Match` ETag, so an unchanged resource
answers `304 Not Modified`, which does not count against GitHub's primary rate
limit. The one call with no ETag, the GraphQL `reviewThreads` query, is skipped
while the pull request's `updated_at`, head commit and line-comment count are
unchanged (and the last read is younger than a ten-minute refresh), so an idle
tick makes no full-cost call. The gate never skips a REST call: comments,
reviews, checks and conflicts are still read every tick, as before. A list of
comments, reviews or checks takes one GET for every 100 items, and the
`reviewThreads` query is repeated for every 100 threads, with one more query for
every further 100 comments of a single thread. The ETag cache stores each
response as its raw JSON text and is bounded by both a fixed entry cap and a
byte budget (least-recently-used eviction), and a pull request's gate entry is
dropped once it is seen closed or merged, so a long-running daemon stays flat.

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
| `opencode` | `opencode run --standalone --format json` | `--session <session>` |

A driver's file in `src/agent/` holds two things: its `Driver`, which runs
a turn, and its `Cli` (`src/agent/cli.rs`), the facts the daemon needs
between turns: the package to install, the sign-in commands, the variable
that moves an account's directory, where the CLI reads its instructions,
and whether it takes a reasoning effort or an endpoint. Code outside
`src/agent/` asks `DriverKind::cli()` instead of matching on the driver.

Each turn saves its cost, tokens and API time as one row of
`session_costs`, which the Costs page and the ticket's Costs card sum.
Claude Code reports a resumed session's cost and API time as running
totals for the whole session (`TurnResult::session_totals`), so the row
also keeps the session and those totals, and the next turn that resumes
the session records the difference (`Job::turn_cost`). A new session, or
a total smaller than the last one, records the total as it is. A turn
stopped by a usage limit says `limited` in its event.

A runtime reaches a self-hosted, OpenAI-compatible endpoint the way its
CLI supports it. Claude Code and Codex read the endpoint from variables
in the runtime's `env` (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`) and the
key from a secret. OpenCode has no such variables: it needs a provider in
its configuration, so an `opencode` runtime takes an `endpoint` (`url`,
`key_env`, `models`, `provider`, default `custom`), which the driver
writes into `OPENCODE_CONFIG_CONTENT` as an `@ai-sdk/openai-compatible`
provider. The key stays the reference `{env:<key_env>}`, which OpenCode
fills in from its environment. A profile on that runtime picks a model as
`<provider>/<model>`. `OPENCODE_CONFIG_CONTENT` is merged, object by
object, from the endpoint, the turn's MCP servers and the runtime's own
`env` (`Driver::config_variable`), in that order, so a value of the
operator's own wins without dropping the rest.

A profile may also set a `reasoning_effort` (`low`, `medium`, `high`,
`xhigh` or `max`) — how hard the model thinks, separate from the ticket's
effort `Level` (lite/balanced/max). It rides on the profile next to the
model (not in the session pin, so a later edit takes effect on the next
turn, and a resume is unaffected). Each driver turns it into its own flag:
Claude Code `--effort <level>`, Codex `-c model_reasoning_effort=<level>`
(which has no level above `high`, so `xhigh` and `max` are capped to
`high`). Bob and OpenCode have no such option and ignore it; the API marks
it as having no effect there (`reasoning_effort_applies`). The flag is
added after the runtime's own `args`, so a profile's effort wins over one a
runtime set. With this, the effort matrix (`effort.agents`) can keep one
model across levels and only think harder: the same model at `high` for
`balanced` and `xhigh` for `max`.

### MCP servers

MCP servers are shared items (`src/mcp.rs`, tables `mcp_servers`,
`role_mcp_servers`, `profile_mcp_servers`): a role links servers, and a
profile switches one of its role's off or adds one, for every project or
one. A server is stdio (a command) or HTTP (a URL); a value names a secret
as `${NAME}`. Only a turn under a profile gets servers: the enabled ones
it uses on the project (`Services::mcp_choice` in `src/lifecycle/mcp.rs`),
cron agent jobs included (while Wanaku is on, every turn gets its gateway
instead: see below). With Claude Code those are exactly its servers
(`--strict-mcp-config`, even when the list is empty), so a profile no
longer gets the servers of the account's own Claude settings; Codex and
OpenCode merge them over their own configuration. A turn of a runtime name
keeps the CLI's own configuration. Each turn takes the servers as they are
when it starts, also in a running ticket.

| Driver | How the turn gets its servers |
| --- | --- |
| `claude` | `.amaru/mcp.json` (Git-ignored, mode 0600, removed after the turn) through `--mcp-config` and `--strict-mcp-config`; `${NAME}` stays as written |
| `codex` | `-c mcp_servers.<id>={...}`; secrets by name (`env_vars`, `env_http_headers`, `bearer_token_env_var`) |
| `opencode` | `OPENCODE_CONFIG_CONTENT`, with `{env:NAME}` |
| `bob` | none: Bob reads servers only from its own settings files, so each is left out with a reason; with Wanaku on, the gateway goes into `~/.bob/settings/mcp.json` (below) |

Secret values never reach an argument, a prompt or an event: the CLI reads
them from its environment, where every process the daemon starts already
has them, so an agent can read every page secret with `env`. Moving a
credential to secrets keeps it out of the server's settings, events and
logs, not out of agents' reach; the page names it after the server and the
field, and asks before replacing a name that is already set. A server whose secret is not set, or that the runtime cannot
take, is left out of the turn with the event `MCP_SERVER_FAILED`, as is one
Claude Code reports it could not connect; the turn goes on without it.
`MCP_SERVERS` records which servers a turn got. The page tests a server
with `initialize` and `tools/list` (`src/mcp/probe.rs`), redacting secret
values from the error. The catalog (`src/mcp/catalog.rs`) holds the
servers Amaru can set up; mcpcatalog.dev has no API, so the page links to
it and reads a pasted install line, URL or `mcpServers` JSON in the
browser (`web/src/lib/mcp-import.ts`). Plain `http://` is accepted only
for a host that is this machine (`localhost`, `127.0.0.1`, `[::1]`).

#### Wanaku, the MCP gateway

The container runs Wanaku (<https://github.com/wanaku-ai/wanaku>), a
governed MCP proxy that records every call in its audit log, next to the
daemon (`packaging/container-entrypoint.sh`, with `packaging/wanaku.yaml`,
or `/config/wanaku.yaml` when one is mounted). The entrypoint starts it
before the daemon, waits for `GET :8080/healthz`, and sets
`AMARU_WANAKU=1`, which turns on `wanaku.enabled` (off by default outside
the container); `AMARU_WANAKU=0` keeps Wanaku from starting and turns it off
in the daemon too. While Wanaku is on (`src/wanaku.rs`):

- Every enabled HTTP server is a Wanaku forward, named by its id, in one
  namespace (`wanaku.namespace`, `amaru`), labelled `managed-by=amaru`. The
  web API registers a server's forward when it is created, changed or
  enabled, and removes it when it is disabled or deleted; the daemon
  reconciles them all when it starts. Amaru removes only forwards with its
  label, and refuses to replace one of the same name that it did not make.
  A replacement whose discovery fails is put in place anyway, so that the
  forward follows the store and says why it is unavailable.
- Every turn on Claude Code, Codex or OpenCode, with a profile or not, gets
  one MCP entry, `wanaku`, at `<wanaku.mcp_url>/<namespace>/mcp`
  (`Services::gateway_choice`), in place of the servers' own addresses: the
  role and profile links no longer limit which tools a turn sees. A turn
  with a profile gets only the gateway (`--strict-mcp-config`); one without
  keeps the CLI's own servers next to it.
- Credentials stay in Amaru. The entry carries the headers of every server,
  with their `${NAME}` references, and each forward's
  `wanaku.forward_headers` label passes its own on to its calls. A server
  that sends a header another one sends with another value is left out.
  Wanaku's own discovery request carries no header.
- Stdio servers, and servers with a secret in their URL, are neither
  forwards nor given to agents: each is left out with `MCP_SERVER_FAILED`,
  and the page says so. Nothing falls back to direct connections while
  Wanaku is down, which would skip the audit: Claude Code reports the
  gateway failed, which becomes `MCP_SERVER_FAILED`.
- IBM Bob takes MCP servers from no flag or variable, only from its own
  settings files, so a Bob turn gets the gateway in
  `~/.bob/settings/mcp.json` (`McpArgs::home_files`): the `wanaku` entry,
  with `${env:NAME}` in its headers, replaces any earlier one and the
  user's own servers stay. It stays there after the turn (it holds no
  secret value, and a Bob session started by hand then goes through the
  gateway too). The file keeps its mode (a new one is 0600). A file that
  is not a JSON object is left alone and the turn fails, since Bob would
  otherwise reach its servers around Wanaku's audit. Bob's own servers still load next to it (#318). With
  Wanaku off, Bob still gets no servers from Amaru: a profile's servers
  differ from turn to turn and would stay behind in that file.
- The server pages show each forward's state (`gateway` in
  `/api/mcp-servers`, read with one `GET /api/v1/forwards`), and the page
  links to the Admin UI, opened in a new tab (the CSP blocks frames). The
  link is `wanaku.ui_url` when set, else `/admin/` on port
  `wanaku.ui_port` of the host the browser reached the page by
  (`/api/info` gives both), so it works from another machine. The
  management API has no authentication: publish port 8080 only where the
  web page is published, and only to people who may change the gateway.

The entrypoint supervises both processes: a stop signal reaches both (the
daemon stops on SIGTERM as on Ctrl-C; Wanaku saves its state, which takes up
to 10 s), the container ends with the daemon, and a Wanaku that exits is
logged and started again.

Each step has a wall-clock budget (`step_timeout`) and an idle timeout. A
turn of the ticket's own session that exhausts `step_timeout` is resumed
twice (`prompts/timeout.md`), then the ticket blocks. An idle or failed turn
is resumed after a pause (1, 5, 15, then 60 minutes); the fifth error in a
row blocks the ticket.

A usage limit is not such an error. The Claude and Codex drivers recognise
it (`TurnResult::limit`, `src/agent/limit.rs`) and read when it resets: a
time of day such as `resets 8:40pm (UTC)`, which means tomorrow once it has
passed today, or a wait such as `try again in 2 hours`. A time of day that
passed less than an hour ago is a reset the provider has not quite applied:
the next try is in 5 minutes, not tomorrow. A zone given by name
(`Europe/Paris`), or none, is this machine's local time, since the CLI runs
here. The turn stops at once (`Job::limited`, the error `AgentLimited`): it
is not a lost session, and it records `AGENT_LIMITED`. A resumed session
stays the ticket's, whatever session the refused turn reported; a new
session (the ticket's first turn, or the one after a lost session) is kept,
since the limit may have come after it did work. The turn's cost is
recorded as for any turn, so a resume refused at once costs nothing. The
limit belongs to the sign-in (`agent::login_key`: the CLI, its account
directory, and the cloud switch, API key or endpoint its `env` sets), so
runtimes and profiles that share one wait together. It is kept in the store
(`Store::record_usage_limit`, the `usage_limits` setting), and until a
minute after the reset the scheduler starts no ticket, claim or pull request
review that needs that sign-in, after a restart too; tickets on other
sign-ins keep the slots. The error is not counted against the pauses above.
A limit whose reset cannot be read (a date) waits 30 minutes. When a limit
ends, every ticket waiting on it can start again, up to `max_parallel`.
`/api/info` lists the limits under `agent_limits`, and
`POST /api/agent-limits/clear` with `{"login": ...}` drops one early (read
wrongly, or lifted by a plan change); the tickets it held start within a
few minutes.

## Ticket lifecycle

The states are `TicketState` in `src/ticket.rs`; the steps are in
`src/lifecycle/steps.rs`.

```text
QUEUED -> PREPARING -> [PLANNING] -> IMPLEMENTING -> CHECKING -> [SELF_REVIEW] -> PUBLISHING
                                          ^              |
                                          +-- fails -----+
PUBLISHING -> AWAITING_REVIEW -> DONE (a human merged the pull request)
                  |      ^
                  v      | push and reply
              ADDRESSING_REVIEW
AWAITING_REVIEW -> PUBLISHING (a stacked ticket one of whose parents moved or
                   merged: freshen rebuilds its integration branch, if it has
                   one, rebases, or retargets onto the base, and pushes;
                   `src/lifecycle/review.rs`; the workflow step that waits
                   does it, if the ticket has a run, see "Workflows")
QUEUED -> WAITING (a dependency has no pull request yet, or the dependencies'
                   pull requests conflict with each other) -> QUEUED
any state -> BLOCKED (reason posted on the issue) | CANCELLED (issue closed)
```

`PLANNING` is the Default workflow's first step (`SystemAction::Plan`); it does
plan work only when a project opts into the plan phase (`plan` or the effort
agents), and otherwise passes straight through to `IMPLEMENTING`.

In `ADDRESSING_REVIEW` the agent acts on new feedback, the branch is pushed,
and each addressed item is answered. A line comment it answers also has its
review thread resolved (`Forge::resolve_thread`), as a signal that the
feedback was handled. Resolving is best-effort: GitHub only lets the author
of a pull request, or an account with write access to its repository, resolve
a thread. Where the bot's account may not (a babysat pull request or a
carried-over review, when it cannot push to the upstream repository), the
call is refused and only logged, and the thread stays open. Resolved threads
are still read: a reply added to a thread — a reviewer following up while the
agent works, or continuing after an answer — is picked up on the next poll,
and `handled_feedback` keeps already-answered comments from being addressed
twice.

Once the round is answered, a review is re-requested
(`Forge::request_review`) from each person whose review feedback the agent
addressed — the distinct, non-bot authors of the answered reviews and line
comments, less the pull request's own author — so the pull request comes back
into their review queue and the reviewers sidebar shows it awaiting them again.
It does not dismiss the earlier review: `reviewDecision` stays
`CHANGES_REQUESTED` until a reviewer submits a new one. Like resolving a
thread, it is best-effort: a token without write or triage access on the
upstream repository is only logged (`REVIEW_REREQUEST_SKIPPED`). The project
setting `review.rerequest` (default on) turns it off for projects that prefer a
comment to a review request.

A review or line comment whose author is not in `review.reviewers` never
reaches the agent. The review poll records it once, in a `FEEDBACK_IGNORED`
event that names the authors, so a ticket that keeps waiting explains itself;
comments on the pull request's conversation and in resolved threads are not
reported. Without `bot_login`, neither is what the pull request's author
writes, since that is usually the daemon's own account. `amaru doctor` warns
about a project that responds to reviews and names no reviewer.

A review bot also writes notices that hold no review: CodeRabbit's "review in
progress", its rate limit and a review it skipped (`src/lifecycle/notice.rs`
knows them by the hidden marker their text starts with). The review poll marks such a
review body or conversation comment of a bot account as handled, with a
`NOTICE_SKIPPED` event, and starts no round for it. The bot may later edit the
notice into its summary, which is then not read; its findings are line
comments or a review of their own.

With `review.resolve_threads` on, a line comment the agent leaves unanswered is
not marked handled: it is offered once more, in a new round, until the agent
answers it or a person resolves its thread on GitHub. If it is skipped that
second time it is handled and a `FEEDBACK_LEFT_OPEN` event records it, so a
stubborn nit can neither loop nor use up `max_rounds` — a round made only of
comments offered again does not count against `max_rounds`, so one skipped nit
per reviewer round never blocks the ticket. A round counts once its turn
has run: a turn that failed (a usage limit, a stall, a crash) is tried again
as the same round. A thread whose resolving was refused
is not offered again — the comment was answered, so re-offering it would only
loop. A reviewer's follow-up left in a thread that was already resolved is
recorded and handled the first time it is skipped, not offered again: a comment
whose thread is resolved is dropped on the next poll, so re-offering it would
only make it vanish silently. The setting changes nothing for review bodies or
PR comments, which have no thread state. It is `false` by default.

When the pull request merges, `finish` (`src/lifecycle/review.rs`) marks the
ticket `DONE` and, with the project setting `delete_merged_branches` (default
on, so existing projects start deleting merged branches when they upgrade,
upstream too for projects without a fork), deletes the branch it pushed from
the repository it pushed to (the fork for fork projects, which GitHub's
"Automatically delete head branches" does not cover), in
`src/lifecycle/branch.rs`. An adopted pull request's branch is never deleted:
it belongs to a person. The merged pull request's head is recorded with the
owed delete in `Ticket::branch_to_delete`, and the branch is deleted only
while its tip (`Forge::branch_head`) is still that head: a branch that moved
since, such as one a stacked pull request merged into, holds commits the base
lacks and is kept (`BRANCH_DELETE_SKIPPED`). That is two forge calls per
merged ticket. A branch another ticket still needs is kept
(`BRANCH_DELETE_DEFERRED`), and each poll (`lifecycle::delete_owed`) deletes it
once none does (`Store::branch_in_use`): a stacked ticket based on it, until
GitHub has moved its pull request onto the base branch (deleting a pull
request's base closes it; a refused retarget stays in
`Ticket::retarget_pending` and `poll_review` tries it again on each poll); a
cancelled stacked ticket with a pull request, which cancelling leaves open
(not for a branch in a fork, which no upstream pull request can be based on);
and a later claim of the same issue on the same branch, live or cancelled,
whose work the branch holds. A branch already gone (GitHub's 422 "Reference
does not exist"; a 404 may only mean the token cannot see the repository)
counts as deleted (`BRANCH_DELETED`). A failure (`BRANCH_DELETE_FAILED`) is
tried again on later polls, up to three times in all: the ticket is done
either way.

An adopted PR (`Origin::Adopted`) skips implementation:

```text
QUEUED -> PREPARING -> CHECKING -> AWAITING_REVIEW -> DONE
```

Preparing fetches the PR's head via `refs/pull/N/head` into a bot-owned
branch (`amaru/adopt-N`). The Adopt workflow runs checks and review but
not `implement` or `self_review`.

Adoption has two modes (`AdoptMode`):

| Mode | Branch | Push target | PR tracked |
| --- | --- | --- | --- |
| **Babysit** | `amaru/adopt-N` (local) | PR's `head_ref` on the PR's head repository (a contributor's fork, the project's fork, or the upstream itself) | The adopted PR itself |
| **Takeover** | `amaru/adopt-N` | Project fork or upstream | A new PR that supersedes the original |

Babysit pushes to the PR's original head branch, so the existing pull
request receives the work. It requires write access to the head
repository: without it, babysit is refused when a pull request is claimed,
and a ticket that would babysit an issue's pull request blocks and asks
again. A push that fails because the access is gone blocks the ticket too,
instead of retrying.

Someone other than the daemon may push to a branch it works on: a babysat
pull request shares its branch with the author, and the repository owner may
push to a ticket's branch instead of leaving it to the daemon. The daemon
remembers the commit it last saw on the branch (`Ticket::remote_seen`, set
when the worktree is taken in and after each push). Before each review round
and before every push it takes those later commits in (`Job::catch_up`): it
fetches the branch, and when it carries commits the daemon has not seen, it
rebases the daemon's own commits onto them — cleanly by itself, or with an
agent turn (`prompts/catch_up.md`, counted against `MAX_REBASE_TURNS`) when
they conflict, the same way `freshen` takes in a base that moved. Before a
review round a clean rebase is enough and a conflict is left to the push;
before the push the agent resolves it. The change then goes through the
checks again.
Those commits are never dropped and never force-pushed over: the daemon
verifies they survive the rebase, and blocks rather than force-push over them
when the turns run out or when the agent drops them. When someone pushes again
in the race between the catch-up and the push, the push is held off and the
change goes back through the checks so the next round takes the new commits in;
on the workflow path that repeats up to `MAX_PUBLISH_ROUNDS` before it blocks.
A later base rebase
(`freshen`) replays them onto the moved base like any other commit, keeping
their content under new ids. Catching up runs before `freshen`, so the pushes
come in before the base moves on. It is skipped only for stacked tickets
whose branch is the daemon's alone (`Ticket::stacked_on_own_branch`), which
keep themselves on their parents with their own `--onto` rebase (`freshen`);
a push to such a branch is not caught up: after one rejected push, the daemon
forces over it. A babysat pull request that is stacked has its author's
pushes taken in like any other.

An adopted pull request keeps the base it has on the forge, not the
project's (`src/lifecycle/pr_base.rs`). When that base is the branch of
another ticket's pull request, the ticket is stacked on it, whichever of the
two was adopted first. The ticket also follows a base that changes later,
whether a person changed it or the forge did: each review poll compares the
two with the read it does anyway, and each publish reads the pull request
once more. The ticket then records the new base (`RETARGETED`) and rebases
only the pull request's own commits onto it. A base other than the project's
is read through a ref of its own, `refs/amaru/base/<branch>`
(`Workspace::fetch_base`, with the slashes of the name escaped): only the upstream's branch is ever written there,
while `origin/<branch>` is also any head of that name in a contributor's fork,
and it outlives the branch, so where the pull request's own commits begin is
still known once the base was merged and deleted. A takeover follows the
original's base until it has a pull request of its own. Once its parent
merges, an
adopted pull request goes to the branch the parent merged into, which can be
a release branch rather than the project's base. A takeover's own pull
request gets the same base, and the original's is never changed.

A ticket whose issue depends on others that are tickets with a pull request
is stacked on them (`src/lifecycle/stack.rs`). On one parent, its branch
starts from the parent's and its pull request targets it. On several, the
daemon builds an integration branch, the ticket's branch with `-base`
appended: the project's base with each parent's branch merged in, in the
order of the dependencies, pushed to `origin`. The ticket's branch starts
from it and its pull request targets it, so that its diff is its own; a fork
project's pull request targets the base branch and says so. The integration
branch is always rebuilt from scratch and force-pushed, never merged into,
since parents are rebased and squash-merged.

Each review poll fetches every parent's branch (one `git fetch` each, no
forge call). When a parent's tip is no longer in the ticket's branch, or a
parent's ticket is DONE, the ticket goes back to `PUBLISHING`. Its own job
drops the merged parents (`PARENT_MERGED`), rebuilds the integration branch
from the base and the parents that remain (`INTEGRATION_REBUILT`; even with
one left, since the base then holds the merged parent's change), and
rebases `--onto <new tip> <old tip>`. A merged parent's branch may be
deleted at once (`delete_merged_branches`): the child's pull request
targets the integration branch, and the merged parent leaves the list
before any fetch. When no parent remains, the ticket retargets onto the
base branch (`RETARGETED`) and the integration branch is deleted once the
pull request no longer targets it: a refused retarget stays in
`Ticket::retarget_pending`, tried again on each poll and publish.

The integration branch is deleted too when the ticket ends: merged, or with
its pull request closed. A cancel (by an operator, or with the issue
closed) that leaves the pull request open keeps it, since deleting a pull
request's base closes it; a fork project's pull request targets the base
branch, so there it always goes. A delete that fails is tried again by
later polls, up to three times in all (`Integration::failures`). A ticket
that comes back from a terminal state builds the branch again if it is
gone before its worktree is made, and rebases its branch `--onto` the new
tip from the old one at once.

Parents that conflict with each other leave a ticket without a worktree
`WAITING`, and a published one with its pull request as it is and a
`STACK_CONFLICT` event; neither is tried again until one of their tips
moves, and no agent turn is spent on such a conflict. A ticket is stacked
when it is prepared, and on a workflow the step that waits for the review
runs this refresh (see "Project workflows").

Takeover works on a bot-owned branch and opens its own pull request. Its
body supersedes the original (`ImplementationData::supersedes`); a takeover
that came from an issue also closes the issue, as the pull request it
continues claimed to. While the original stays open, its unresolved review is
carried over to the new pull request, and the answers go back to the
original, where the review was left.

The daemon never chooses a mode for external work itself. A ticket whose
issue already has an open pull request from someone else, claimed by a
person or picked up by label or milestone, blocks and names the pull
request (`ImplementationData::awaiting_mode`). Claiming it again with a mode,
from the claim dialog or with `amaru claim … --babysit` / `--takeover`,
settles the choice and lets it go on. The claim dialog is the exception for the
daemon's own work — a pull request it authored, or an issue whose open
pull requests are all on its own repository: it hides the choice and
babysits implicitly, since the daemon can always push to its own branch.
Ownership is decided on positive evidence, so when it cannot be determined
the dialog keeps the selector and its takeover escape. A ticket adopted
before modes existed blocks the same way rather than guessing one: it marks
`awaiting_mode` with the pull request it adopts (its `supersedes` when it
opened its own, else its `pr_number`, so the daemon's own pull request is
never mistaken for the contributor's), and claiming it again settles the
mode on that same ticket — babysit sets the head branch and its push target
after the access check, takeover records what it supersedes. The files the
adopted pull request already changes count as part of the change, so the
agent is not asked whether to keep its author's work.

### Ticket origins

A ticket enters the queue through one of four origins (`Origin` in
`src/ticket.rs`):

| Origin | How it enters |
| --- | --- |
| `Manual` | Claimed by a person from the CLI or the web page |
| `Milestone` | Picked up from a GitHub milestone |
| `Autonomous` | Picked up by label (`intake.label`) |
| `Adopted` | An existing pull request the daemon takes over |

When an issue already has an open PR that addresses it, its ticket adopts
that PR in the mode a person chose and switches to the Adopt workflow;
without a choice, it blocks and asks (see above). This holds for every
origin, so a labelled issue with a pull request is not passed over in
silence. Analysis tickets change no code and ignore the pull request.

The search for that PR (`Forge::prs_for_issue`, matched by `pr_addresses` in
`forge/src/lib.rs`) respects the issue's kind: a GitHub issue is found by a
closing keyword and `#N` of its own repository, a `tickets_from` issue by
`Tests for owner/name#N` or a closing keyword and `owner/name#N`, and a Jira issue by its key in the pull request's
title or after a closing keyword — never by a bare `#N`, which would be an
unrelated GitHub issue. Adopting a pull request directly (a PR reference in
the claim dialog or on the CLI) stays a GitHub-only feature: for a Jira or
`tickets_from` project the preview and the claim both refuse it.

An issue whose ticket the operator cancelled, or whose pull request merged
without closing it, keeps its label, but is held:
neither the `Autonomous` nor the `Milestone` intake claims it again
(`Store::cancel`, `Store::hold`, `Store::is_held`), so work that is already
merged is not done twice, and a cancelled ticket can still be retried or
guided, which ends the hold, and a person can claim the issue anew. The hold
also ends when a poll finds that the issue left the intake (closed, or, for
the `Autonomous` intake, without the labels and assignee that select it), and takes the
labels the ticket had put on it off: putting the label on again after that gets
it claimed. The `Milestone` intake looks only at the issues a milestone run
claimed, with one request a poll for each that is not in its list. A label taken off and put back between two polls goes
unnoticed. A ticket cancelled another way, as when its pull request is closed,
does not hold its issue.

### What a ticket works on

A ticket's `number` names what its `kind` says (`Kind` in
`forge/src/issue.rs`): a GitHub issue of the project, a Jira issue (with its key
in `key`), an issue or pull request of the `tickets_from` repository, or an
adopted pull request. `Ticket::subject()` turns the two into a `Subject`,
which names the item in logs and prompts, links it, and says how the pull
request refers to it (`Closes`, `Fixes`, `Tests for` or `Part of`).

Code that depends on where a project's issues live asks the project's issue
provider (`ProjectSettings::provider()`, the `IssueProvider` trait in
`forge/src/provider.rs`) instead of checking `jira` or `tickets_from`. Code
that depends on what one ticket works on asks its `Subject`: a ticket keeps
its kind when its project moves to another tracker.

A `tickets_from` project does one of two kinds of work with the other
repository's items, set by `tickets_work`. With `tests` (the default) it
writes the tests an issue or pull request asks for: the `test` prompt, a
pull request titled `Tests for owner/name#N` that closes nothing, and a
ticket that outlives its item, because the item closes when the code under
test merges. With `implement` it implements the issue as if it were its
own: the `implement` prompt, told the change belongs in this repository, a
pull request that says `Closes owner/name#N` (GitHub closes an issue of
another repository on merge), and a ticket that ends when its issue
closes. `ProjectSettings::tests_for` gives the tested repository, and only
for `tests`. The
store keeps the kind in a column too: there is at most one unfinished
ticket per repository, kind and number, whatever its goal, so an adopted
pull request and an issue with the same number are two tickets, while an
analysis and an implementation of one issue are not (they would share a
branch and a worktree). A unique index (`tickets_open_item`) holds this
even when two claims race: the one that loses is told the item is already
claimed. An issue ticket that took over
an existing pull request keeps the issue's number and kind. Tickets from
before kinds get theirs when the settings load (`Store::settle_kinds`);
until then they match any kind, and settling them cancels all but the
newest unfinished ticket of an item.

A ticket's goal (implement, analyze or review) is stored once, as the tag of its
payload (`TicketData`), which holds the fields only that goal uses:
`ImplementationData` keeps the adoption mode, the pull request awaiting a
mode and the one a takeover supersedes. `Ticket::goal()` reads it. The
migration that moved these fields (`TICKET_DATA`) has no way back: a binary
that predates it reads the adoption fields as unset and every ticket as an
implementation, so back up `amaru.db` before upgrading if a downgrade may be
needed.

An issue to analyze (claimed with `--analyze`, or assigned to a workflow that
does nothing else, as the label of `intake.analyze_label` is by default) takes
`PREPARING -> ANALYZING -> DONE`: the agent writes `.amaru/analysis.md`,
the daemon posts it on the issue, and nothing is pushed
(`src/lifecycle/analyze.rs`). The `analyze` step of a workflow runs the same
turn.

A worker slot (`max_parallel`, at most 4) is held for agent work and for
local checks: a ticket in `AWAITING_REVIEW` does not use one, nor does one
in `CHECKING` when every check of its project is `remote` and none failed
for the agent to fix (waiting on CI costs the machine nothing). A project
with a local check holds the slot for the whole check run, remote checks
included, so that a heavy build cannot run once per ticket at the same
time (`ProjectSettings::ticket_uses_worker`). A job keeps its slot from one
state to the next while the ticket needs one, unless the step of a waiting
job outranks the ticket's new step, however long that job waited: then the
job stops at the state change, the slot goes to the waiting job, and the
scheduler starts the ticket again at its new rank (`Job::yield_to`).

The slots are served by step, not by arrival (`src/scheduler/slots.rs`).
When one frees, it goes to the waiting job whose ticket is nearest done:
`PUBLISHING`, then `ADDRESSING_REVIEW`, `SELF_REVIEW`, `CHECKING`,
`IMPLEMENTING`, `ANALYZING` and `PLANNING`, `PREPARING` and `QUEUED` last. A
ticket that
others are stacked on ranks one step higher, and a waiting job gains one
step for every 20 minutes it waits, so that new tickets are not starved;
ties go by arrival. `dispatch` asks for the slots of the tickets it starts
in one batch, so that tickets started together (after a restart, say) are
served by step too, even when slots are free; a job that asks inside a
batch only says it waits once the batch closes and it is still waiting.
The `WAITING_FOR_SLOT` event
names the tickets that hold a slot, in their current state, and the job's
place in the queue. Review rounds,
rebases and CI fixes are in `src/lifecycle/review.rs`; directions from
`amaru guide` in `src/lifecycle/guide.rs`.

Every agent turn that works on the issue (implement, analyze, a review
round, guidance, and each agent step of a workflow) first runs
`prepare_agent_input` (`src/lifecycle/context.rs`). It fetches the issue,
its comments and the issues it references, screens the text with the
prompt guard, empties `.amaru/context/` and writes what passes there, with
the pull request a review round or guidance already fetched. A rejected
issue blocks the ticket. A comment or referenced issue that is rejected, or
that the guard cannot check, is left out, so that one comment cannot stop
the work; a Jira issue's body carries its comments, so there a rejected
comment blocks the ticket. A referenced issue that cannot be fetched is
left out with a `CONTEXT_SKIPPED` event, and a referenced pull request is
left out quietly. Text the guard passed once is not checked again: the
ticket keeps its fingerprints. A ticket that adopted a pull request by its
number has no issue: its context is the pull request and its feedback.

The built-in guard (the `amaru-guard` crate) is linked into the daemon: its
ONNX classifier is loaded once at startup (`prepare_guard` in
`src/bin/amaru.rs`, kept in `Services.classifier`) and reused in memory for
every check, so no check spawns a subprocess or reloads the model. The
model stays resident for the daemon's life, a few hundred MB for the
default model: count it when sizing a container. A check runs on a
blocking thread, bounded by `guard.timeout` like the command; one that takes
longer is a guard error, so `guard.on_error` applies. A guard configured
with a custom command still runs that command for each check, and the
command is the fallback when the model cannot load at startup. The model is
loaded only at startup: when a reload (SIGHUP or a change on the web page)
switches `guard.command` to a custom one, points `guard.config` at another
file, or finds the guard's config file edited, `Live::reload` drops the
model and checks run the command, which reads the new settings, until the
next start loads the model again.

Started under the name `amaru-guard`, `amaru` runs the guard's command line
(`amaru_guard::cli`). The container image has a link of that name instead of
the separate binary, so it holds the ONNX Runtime once.

### Reviewing other people's pull requests

A ticket with the goal `Review` (`src/lifecycle/pr_review.rs`) reviews a pull
request that someone else opened. It pushes nothing, so it needs no fork and
no access to the author's branch. It starts in one of two ways:

- **Intake** (`src/scheduler/reviews.rs`), when the project sets
  `pr_review.enabled`. Each poll lists the open pull requests of the
  repository, in one conditional request that costs no rate limit while
  nothing changed. A draft, a pull request of the bot account, one with an
  `intake.skip_labels` label and one that an unfinished ticket works on are
  left alone. With `pr_review.labels`, one of these labels asks for the
  review. Without, every pull request opened since the setting was turned on
  gets one: the store keeps that moment, so that turning it on does not
  review the whole backlog.
- **A person**, with "Review only" in the claim dialog or
  `amaru claim … --review`, also in a project that does not enable it.

A pull request has one unfinished ticket at most when one of them reviews it:
it is not claimed for review while a ticket opened it or works on it, and an
issue's ticket that would adopt it blocks until the review is over. Both sides
check in the transaction that takes the pull request (`Store::pull_owner`).

A pull request that was reviewed is held until it stops asking (its label is
removed, it becomes a draft or it closes); asking again reviews it again. Amaru
does not remove the label itself: an account without a role on the repository
cannot.

The ticket runs the built-in Review workflow: `review`, `post_review`,
then `await_review` until the next round. The labels of the pull request can
pick one of the project's own instead (see "Project workflows"), such as one
that asks for a person's approval before it posts, or one with a security
reviewer.

- **`review`** puts a detached worktree on the pull request's newest
  commit, with the files that configure agents (`CLAUDE.md`, `.claude`, …) kept
  as the base branch has them. The title and body pass the prompt guard or
  block the ticket; a comment that does not pass is left out. Each reviewer of
  `pr_review.agents` then takes a turn in a session of its own, one after the
  other: a profile's role says what it looks at, such as architecture,
  documentation or performance. It writes `.amaru/review.md` and a verdict.
  A step may name its own reviewer instead (`agent`), so that each one is a
  step. The review steps of one round read the same commit, and one that the
  workflow goes back to starts over, with those after it. Its reviewer gets the
  review that was not posted (`.amaru/context/your-earlier-review.md`), and the
  comment of the person who rejected it. So does one that had finished when
  guidance started its step over.
- **`post_review`** posts one review with a section for each reviewer of the
  review steps since the last post. It is a
  comment unless `pr_review.verdict` is on: then one reviewer that asks for
  changes decides, and an approval takes all of them. It stays a comment on the
  bot's own pull request, when newer commits came meanwhile, and when GitHub
  refuses the verdict. It is always submitted for the commit that was read. When
  GitHub does not take that one any more, after a force push, the review goes on
  the conversation instead.
- **Rounds.** `pr_review.max_rounds` is 1 unless set: a number, or
  `unlimited`. While a round is left the ticket waits in `AWAITING_REVIEW`,
  without a worker slot, reads the pull request once a poll, and starts the
  next round when its head changes. A comment alone does not start one. The
  ticket ends when the pull request merges or closes, or after the last round.
  The setting reaches a workflow as `post_review.more`, which says whether a
  round is left. A workflow of the project that does not read it has the rounds
  that its own connections give it. A wait for new commits ends the round, also
  one that posted nothing.

A review that waits for a person's approval, or that one rejected, says so on
the web page only: the author of the pull request sees the `amaru:blocked` label
and no comment. Before a pull request is claimed, the project's reviewers have
to be signed in, also when its workflow names others.

What a round did is in the run's events (`REVIEW_WRITTEN`, `REVIEW_READY`,
`REVIEW_POSTED`), so a daemon that stops in the middle repeats neither a
finished reviewer's turn nor the post. `REVIEW_READY` names the reviewers of a
step whose texts and verdicts count (`src/lifecycle/pr_review/round.rs`).
Guidance and the comment of a rejection reach the review step that runs next and
those after it, until the round ends: with a post, or a wait for new commits.
After a post whose answer never came, only a review by the bot's own account,
with the round's marker and on the same commit, counts as posted.

The agents of a review go without the tokens the daemon acts with
(`src/lifecycle/secrets.rs`): `GH_TOKEN` and its variants, the token of each
project's other tracker, and `AMARU_WEB_TOKEN`, also when the runtime's own `env`
sets one. An MCP server that names one of them is left out of the turn. A review
that holds the value of a secret the daemon knows blocks the ticket instead of
being posted, with the secret's name in `REVIEW_HELD_BACK`, and a comment that says why a review stopped leaves such a reason
out. The known secrets are those stored on the web page, the web page's token,
and the variables of the daemon's environment and of the runtimes' `env` whose
name ends in `TOKEN`, `KEY`, `SECRET` or `PASSWORD`, or is
`AWS_BEARER_TOKEN_BEDROCK`. Only a value of 12 characters or more counts, and
only as it is, not encoded or split.

This does not contain a reviewer. Except for the tokens it has the rights of any
other agent turn, and is only told not to run or publish anything. It runs as the
daemon's user, so it can read that user's files, such as a `gh auth login`, the
secrets in the store and the environment of other processes. The code of
the pull request is not screened, and a file that the base branch's own agent
configuration runs or includes can come from the pull request. On a repository
where anyone can open pull requests, use `pr_review.labels`, so that someone
who may set labels looks first, and leave `pr_review.verdict` off.

## Effort and the agent per phase

A project can scale how much effort it spends on a ticket (`effort` in the
project file, `EffortSettings` in `src/settings.rs`). A ticket has an effort
`Level` (`lite < balanced < max`): its own when set, else the project's
`default`, clamped to `max` unless a person chose it. The level is only ever
raised, through `Ticket::raise_effort`, and a person's level is final except
for a rule forcing `max` on a risky path.

Each phase — plan, implement, review — picks its agent with
`Services::phase_agent`: a person's choice for the ticket (implement only),
then the `effort.agents.<phase>[level]` map, then the agent that phase used
before. A running session keeps its agent, so a profile change never breaks
`--resume`. A person sets a ticket's effort at claim (`--effort`,
`--plan`/`--no-plan`, or the claim API) or, before implementation starts,
through `POST /api/tickets/{id}/effort`; every decision is recorded as an
`EFFORT_ASSESSED` event with its reasons. The `Triage` role judges a
ticket's effort without doing the work.

### The plan phase

Every ticket runs a workflow, and the Default workflow's first step is the
`SystemAction::Plan` step, which runs `Job::plan_phase`
(`src/lifecycle/plan.rs`) before implementing and shows as the `PLANNING`
state. The step does plan work only when a project opts in (`plan: on`/`adaptive`,
or several effort levels), and is a no-op otherwise. It can run a triage turn
(with `effort.triage`) that judges the level and whether a plan is needed,
and a planner turn (with the plan agent) that writes a plan to
`.amaru/plan.md`, kept out of the branch like the analysis file. Later
implement turns carry the plan in their prompt. Triage clamps to the ceiling
and records an `EFFORT_ASSESSED { phase: "plan" }` event; a triage that
fails falls back to `effort.default` so the work never stops. `plan: adaptive`
and `review.self: adaptive` require a triage agent; escalation arrives in #31.

### The adaptive self review

With `review.self: adaptive`, the self-review step first weighs the actual
change with deterministic rules (`src/lifecycle/risk.rs`, no network calls):
the diff size, how many directories it spreads into, dependency manifests,
risky paths (`effort.risk_paths` globs), whether it only touches tests, docs
or deletions, and what the agent reported (decisions, check-fix rounds,
challenges). The rules give a `floor` (never below the ticket's level, forced
to `max` on a risky path) and a `score` that falls in a Low, Middle or High
band. A Low-band change with a `lite` floor is trivial: the review is skipped
and the ticket counts as reviewed. A High band, or a forced risky path, goes
to `max` with no extra turn. Only the middle band runs a triage turn
(`prompts/triage_review.md`, `effort.triage`). The level is then
`max(floor, triage)`, clamped to `effort.max` except where a risk path forces
`max`, applied through `raise_effort` and recorded as an
`EFFORT_ASSESSED { phase: "review" }` event. The review itself runs the
`effort.agents.review[level]` profile, with the self-review prompt framed for
the level (lighter at `lite`, more thorough at `max`). The pull-request body
says how the change was reviewed. Both the classic path (`steps.rs::self_review`)
and the workflow path (`graph/system.rs::review_step`) share this code.

### Deciding effort vs applying it

This is execution policy, not a task estimator. The boundary matters as the
[semantic decision layer](https://github.com/amaru-oss/amaru-light/issues/249)
(Brain/JEV) takes shape: that layer may *recommend* how much effort a task
needs; the engine *decides* whether the recommendation is valid and controls
how it runs.

- **A level reaches the engine from one of several sources**, named by
  `EffortSource` (`src/ticket.rs`): the project `Default`, a `User` (claim or
  the web page), a `Rules` verdict (a risky path), the `Triage` role (#29),
  or a ticket that `Escalated` after struggling (#31). The enum is open: a
  future provider (JEV, another agent, a deterministic rule) is a new source,
  not a change to how the level is applied. Nothing here assumes a semantic
  assessment produced the level — `Default` and `User` never run one.
- **The engine validates and applies deterministically.** It clamps a level
  to the project ceiling (except a `User` level), raises only through
  `raise_effort`, resolves a phase to an allowed, configured agent through
  `phase_agent`, and keeps a live session's agent. It owns retries, the
  lifecycle and workflow transitions; a recommender never starts agents or
  moves a ticket between states.
- **`Triage` is one assessor, not the owner of the decision.** It is the
  built-in way to run an assessment with an agent, and it is required only
  when a project opts a phase into an `adaptive` mode (#29–#30). A level that
  comes from a user, a default or a rule needs no triage.
- **The `EFFORT_ASSESSED` event records what happened**, not what was asked
  for: the applied `level`, its `source`, its `reasons`, and
  `ceiling_applied` when project policy trimmed a higher request. Emitted for
  `Default` and `User`, and for `Triage` in the plan phase (#29), it is the
  contract later providers extend (rationale, confidence or an input
  fingerprint ride in as a provider adds them), and the record a learning pass
  reads back.

Ticket effort and a profile's model `reasoning_effort` (above) stay two
independent dimensions: the engine validates each against the profile,
runtime and driver on its own, and never infers one from the other.

## Project workflows

The engine owns the lifecycle, the project defines the workflow, and the
agent owns the implementation.

A workflow is a graph of steps (`src/workflow/model.rs`): agent steps,
human steps (an approval or a form), system steps that wrap the built-in
pipeline's work (plan, run checks, self review, publish, await and address
the review, analyze the issue, post an analysis, review a pull request, post its
review), conditions, parallel splits and joins, and ends.
Connections follow an outcome: `completed`, `failed`, `blocked`,
`needs_input` or `handover`. A condition's connections carry a condition
over earlier steps' outputs: either a declarative predicate
(`src/workflow/predicate.rs`), data and never code, or a CEL expression
(the edge's `cel` field), for authors who need the list, string or
arithmetic operations predicates cannot express. A CEL expression reads a
completed step's latest outputs as `<node>.<field>` (and the kind of its
end as `<node>.outcome`), or through a `steps` map, `steps["<id>"].<field>`
or `steps.<id>.<field>`; the index form is required when the id is not a
bare identifier (it has a hyphen), since `agent-2.field` would parse as a
subtraction. A whole-number output reaches CEL as an `int` (above `i64::MAX`
a `uint`) and a fractional one as a `double`, so arithmetic with numeric
literals works. At most one of `when` and `cel` may be set on an edge; publishing
rejects an edge with both, a CEL expression that fails to compile, one that
names a step the graph does not have, one that reads a field no step
reports, and one that calls a function this build does not provide (see
below). When any edge uses CEL, a node id may not be `steps` or a CEL
keyword (`true`, `in`, `for`, …), since those cannot be read as a bare
`<node>` variable; `src/workflow/validate.rs` lists them. An evaluation
error — a missing field, a type mismatch — counts as "the branch does not
hold" and is recorded as a `cel_error` output on the condition step; it is
not treated as logically `false`. Because that error then falls through to
the default edge, the default edge must be the deliberately safe branch for
the condition's purpose, especially before a consequential transition such
as an approval or a publish. A single evaluation is capped at
`CEL_MAX_ITERATIONS` comprehension iterations (`eval_cel`), since the lists
an expression iterates are as large as the agent that wrote the output made
them; over budget is a `cel_error` like any other. The expression is
compiled both at publish time (validation) and again on each evaluation
(`eval_cel` in `src/workflow/plan.rs`); reusing a compiled program is a later
optimisation, left out here. `Edge`
rejects unknown fields, so a workflow saved with a `cel` edge does not load
on a binary that predates the field: a downgrade makes that version's page
and runs fail to load (`versions()` reports a corrupt graph), so roll a
`cel` workflow out only once every binary understands the field.

The `cel` crate is built with its `json` and `regex` features and without
`chrono`. So an expression may use the operators, the comprehension macros
(`exists`, `all`, `filter`, `map`, `size`, `has`), the type conversions
(`int`, `double`, `string`, `bool`, …), the string methods (`contains`,
`startsWith`, `endsWith`, `matches` and the like) and list and map
literals, but not `timestamp`, `duration` or their accessors. A call parses
whether or not the build provides the function, so validation checks every
function an expression calls against the same stdlib env the runtime
evaluates with (`cel::Env::stdlib` in `src/workflow/validate.rs`): a
misspelling (`sizee`) or an unavailable function (`timestamp`) is rejected
at publish rather than failing a run into the default branch.

- **Versions.** Edits make a draft; publishing checks it
  (`src/workflow/validate.rs`) and freezes it. A run pins the version it
  started with, so later edits never change it.
- **Intake, assignment and workflow are apart.** The intake
  (`src/scheduler/intake.rs`, `src/scheduler/reviews.rs`) finds the items to
  work on, and does not know what runs them. The project's assignment
  (`Store::workflow_for`, table `project_workflows`) says which workflow runs
  an item, by its type (`Item`: an issue, or a pull request to review) and
  labels. The workflow does the work, and does not know which filter brought
  the item in. The assignment is an ordered list of rows. The first one whose
  label the item has decides, whatever the order of the item's own labels, then
  the row for any other label, then the built-in Default or Review. The label of
  `intake.analyze_label` has a row that runs Analysis until the project saves
  another one for it. A row takes only a workflow that suits its item type
  (`Item::run_by`), and a workflow with rows takes no version that would not
  suit them. The reviewers, rounds and verdict of `pr_review` are values of the
  project, which every workflow that reviews its pull requests uses.
- **Runs are ticket-bound.** A ticket runs the workflow that the assignment gives
  its item, except that one claimed for analysis runs only a workflow that does
  nothing else, or the built-in Analysis, and an adopted pull request runs the
  built-in Adopt. So every ticket has a run once it is prepared. A run can also
  start from the web page. A ticket that was done and is opened again gets a
  new run of its workflow. So does a retried or reopened ticket whose run ended
  without success, and that run starts at the step that matches the state the
  ticket goes on in (`src/lifecycle/graph/entry.rs`): one reopened by guidance
  with a pull request at `address_review`. A cancelled ticket that is
  retried goes on where its last run stopped (`stopped_in`): at `run_checks`
  when that was during its checks, at `address_review` when it was during its
  review, or at `await_review` when an approval lies between the two. It starts
  over, on a branch named after the issue as it is now, when its pull request is
  not open any more. The run starts at the workflow's first step instead when the
  ticket goes on in `QUEUED` or `IMPLEMENTING`, when the earlier runs did not
  come that far, when an approval before that step was not given or is asked in
  each review round, when a newer version has a step before it that did not
  run, or when a later step reads what an earlier one reported
  (`src/workflow/entry.rs`). An unfinished ticket that an older daemon ran
  without a run gets one of the built-in workflow when the daemon starts
  (`give_runs`), with the steps before its state done; a finished one gets it
  when a person takes it up again. The built-in Default
  workflow (`src/workflow/builtin.rs`) is the lifecycle above as a graph. The
  built-in Adopt workflow is the same for adopted PRs: it runs `run_checks`,
  review and publish steps, skipping `implement` and `self_review` since the
  code already exists. The built-in Analysis workflow is one `analyze` step,
  which posts the analysis itself (`post_analysis` is for a workflow whose own
  agent step wrote it). A ticket whose workflow does nothing else
  (`Graph::only_analyzes`) is an analysis ticket, as one claimed for analysis
  is. In the same way, a pull request to review runs only a workflow
  that does nothing but review (`Graph::only_reviews`), and an issue never does. Validation keeps the review
  steps apart from steps that change code, and asks for a review step on every
  way to a `post_review`. Nothing closes an issue whose
  workflow ended without a pull request, so it is not claimed again while it
  is assigned to that workflow (`src/scheduler/intake.rs`). In a workflow that also
  changes code, the `analyze` step has a session of its own and leaves the
  ticket's report on the change alone.
- **The run records the progress.** Its steps and open requests say how far the
  work got, and the ticket's state follows from them
  (`src/lifecycle/graph/shown.rs`). It is stored on the ticket for the
  scheduler and the page. A job moves the ticket to the state of the step it
  runs. Whoever else moves the run (an answer, an unblock, a publish,
  guidance or feedback during a review) saves the ticket in the state the
  run then says, in one transaction (`go_on`), and a merge or a cancel ends
  both. The run says nothing about a ticket before its first step, one
  blocked for a reason of its own (an error, or a review that makes no
  headway), and one a person took up again after its run ended, until its
  next job starts a new run.
- **Built-in workflows follow the build.** One whose id a person's workflow
  already has is left out. When it starts, the daemon
  compares each built-in workflow's newest published version with its own
  graph (`seed_one` in `src/db/workflows.rs`) and publishes its own as the
  next version when they differ. A graph it cannot read differs too, so
  switching between two such builds publishes one more version at each
  switch, not at each start of the same build. This is a one-way upgrade: an
  older build cannot read a graph with a step it does not know, such as the
  `implement` step of Default, and does not publish its own again if it
  predates this comparison. After such a downgrade, that workflow's page and
  runs fail to load, so go back to a copy of the database from before the
  upgrade.
- **The engine decides.** `src/workflow/plan.rs` computes, as pure
  functions, which steps follow a step that ended. `src/lifecycle/graph.rs`
  runs them in the ticket's job, so steps on parallel branches run one at
  a time and a restart runs an interrupted step again. Each transition is
  one transaction: how the step ended, what follows and what is asked of a
  person.
- **Built-in step bodies.** The checks, self review, publish and address
  review steps (`src/lifecycle/steps.rs`, `review.rs`) return a
  `StepEnd` (checks passed, review passed, branch changed, fix needs a slot,
  published, no feedback), never a next state: system steps turn it into their
  outcome (`src/lifecycle/graph/system.rs`). The operator's guidance is one
  check and one turn (`src/lifecycle/guide.rs`): system steps call them through
  `Job::guide`. On an implement step that already began, that turn is the
  step's own; when it starts from the issue the guidance goes into the prompt.
  An implement step (`Implement issue` in the designer) has no full contract,
  only an optional scope, constraints and criteria, which can name earlier
  outputs as an agent step's contract does. It sends the built-in prompts, with
  those, what earlier steps reported or handed over and what people answered,
  and later steps read what it reported. It continues from where it stopped
  when that was the agent's last step in the run, or in the run before it when
  no agent worked in this one yet. Otherwise it starts from the issue. A self
  review or publish step whose branch the agent changed (guidance, review
  findings, a rebase) runs the checks again before it goes on, in `CHECKING`.
  `Ticket::recheck` remembers that it must, so a step that gave its slot back,
  was unblocked or restarted never pushes that change unchecked.
- **A stacked branch follows its base during the review wait.** When the base
  moved or merged, the poll puts the ticket in `PUBLISHING` and records that
  the branch owes a refresh (`Ticket::refresh`). The step that waits for the
  review then does what a publish step does (rebase, checks after a conflict,
  push) and waits again: the run takes no edge and adds no review round. A
  refresh that stops blocks the ticket like a publish step, and unblocking
  tries it again. Requests that parallel branches wait for stay open.
- **Agent steps run under a contract.** The step's objective, scope,
  constraints, criteria, stop conditions and output fields go into the
  prompt, with what earlier steps reported and handed over. A contract can
  also reference an earlier agent step's named output by field, written
  `{{node_id.field}}` (for example `{{analyze.plan}}`), taking the latest
  run of that step when it ran more than once. The agent
  plans, implements, tests and fixes on its own, then writes a result with
  `"contract": 2` (`src/contract.rs`). The engine checks the outputs and
  any handover target against the step, and asks again
  (`prompts/step_challenge.md`) before it fails the step.
  The optional `complete` says whether the issue may close when the pull
  request merges. A step that says `false` makes the pull request say
  `Part of`, until a later step or turn of the run, which is told so,
  reports `true` (`Ticket::partial_in`). When no step says anything, a
  completed step counts as complete. The implement step sets it from its own
  report; the other built-in turns, such as a check fix, only lift it for
  later steps. After the last agent step, what such a turn reports still
  decides the pull request's wording.
- **People step in through requests.** An approval, a form, an agent's
  essential question or a stopped step opens an intervention: the ticket
  blocks with its reason on the issue, and the answer on the web page
  resumes the run (`src/lifecycle/graph/human.rs`). The blocked
  ticket records the state of the step that waits (`blocked_from`), so that
  skipping the checks works. An approval or a form with required fields is
  answered only there: guidance, a reviewer's comment, `amaru unblock` or
  removing the label never approve it, and guidance given meanwhile waits
  for the next agent step; the block's comment on the issue says so. How
  far the reviewers' comments were read is kept apart from the ticket
  (`Store::comment_cursor`), so taking one moves neither `blocked_at` (the
  worktree retention clock) nor the ticket's version. This holds while the
  run is suspended for such requests only; a ticket blocked for
  another reason (an error) unblocks as usual and the approval stays
  open. A question, a stopped step or a form with nothing required also
  resumes when the ticket is unblocked in any of those ways, in the same
  save: the run asks nobody while the ticket waits for a worker slot.
  Publishing a blocked ticket (`src/lifecycle/graph/publish.rs`) counts the
  stopped agent or implement step as done, with what it reported, and owes
  the branch a check run (`Ticket::recheck`); a stopped system step runs
  again. The run then goes on to its publish step with no further agent step
  and no self review; an approval or a form on the way still asks, before the
  checks when it comes before the step that runs them. It is refused, with the
  reason, when another agent step comes before a publish step, when a
  condition before it reads a required output the stopped step left out,
  when the branch has no work on it, when a parallel branch is not finished,
  and when the run has ended.
  A rejected approval takes the step's `failed` edge; with no such edge
  the run is cancelled and the ticket stays blocked, with the rejection
  and its comment as the reason. Unblocking or guiding it then starts a
  new run of the workflow: the person's "no" is never asked again on the
  same run, and the workflow does not start over by itself.
  A run ends together with its ticket, in one save (`Job::end_ticket`):
  done, cancelled for a `cancelled` end step, or blocked when the run
  failed. Only two others end one, in the save of the ticket as well: what
  happened outside it (`end_review`: a merge, a closed pull request or
  issue, a cancel) and the rejection of a step while the ticket is blocked.
  Any other answer that leads to the end of the workflow leaves the
  answered step ready to run, with its outcome: nothing else follows on the
  run, and the ticket's job settles that step first.
  Non-essential questions are posted on the issue and the run goes on.

The web page draws a workflow with React Flow: a designer under the
project's Workflows tab, and a live monitor for each run.

## Runtime and safety

- One process; polling (60 seconds by default), no webhooks.
- Each state transition is stored before its side effect, and side effects
  are idempotent, so a restart resumes where it stopped. Check results are
  saved per commit, so neither a restart nor a review round that ends without
  a new commit runs again the checks that passed.
- A ticket row has a version that every save counts up. A save of a copy
  read at an older version fails with `Conflict` (`src/db.rs`) instead of
  undoing what someone else saved: a job that holds the ticket ends with
  the operator's state (a cancel stands) and keeps its own progress, such
  as a pull request it opened, and an operator's action fails with "try
  again" (HTTP 409 on the web page). A job told to stop cancels the
  ticket only when the stored ticket is cancelled. A ticket, its event and
  what the change means for its workflow run are saved in one transaction
  (`Store::save_with`), as are the calls made in `Store::together`: a person's
  answer, or the start of a run. A crash or a failed write leaves none of it.
- Transient errors retry with backoff and do not consume fix budgets.
- No merges. Pushes only to branches the daemon created; a rebased branch
  is pushed with `--force-with-lease`.
- Worktrees separate changes but are not a sandbox: the agent and the checks
  run with the daemon user's permissions. Run the daemon in a container or a
  VM.
- Provider accounts can be kept apart per project. An account, or a
  runtime's default sign-in (`default:<runtime>`), may be limited to
  projects (table `account_projects`; none: any project), and a project may
  set `own_accounts_only` to refuse accounts open to any project. Every
  agent turn checks this before it starts (`Job::allowed` in
  `src/lifecycle/turn.rs`, `Services::account_refusal`): a refused account
  blocks the ticket with the event `ACCOUNT_NOT_ALLOWED` and nothing runs.
  Cron agent jobs check it too, and a second opinion skips an agent the
  project refuses. Saving a project's fallback or reviewer agent (the
  agent chosen for the project included, unless the same save changes the
  fallback agent and so drops it), a ticket's agent, a claim's agent, a
  project workflow whose step names an agent, and an account's projects
  are refused when they would break the rule; an account's projects are
  checked against the same agents a project save checks
  (`Services::account_agents`). A project removed
  since keeps its place in an account's list until someone takes it out.
  Limitation: a default sign-in is keyed by runtime name, not by the login
  the CLI keeps. Two runtimes of the same driver share that login unless
  one sets its own config directory in `env` (`CLAUDE_CONFIG_DIR`,
  `CODEX_HOME`, …), so limiting `default:claude` does not limit
  `default:claude-opus`. Keep a project's account apart with a stored
  account (a profile), which has a directory of its own.

## Modules

| Module | Role |
| --- | --- |
| `bin/amaru.rs`, `app.rs` | Command line and wiring |
| `actions.rs` | What a person can do to tickets, shared by the CLI and the web interface |
| `scheduler.rs`, `scheduler/` | Intake of issues and of pull requests to review, the run loop, keeping tickets in step with GitHub, taking work only for signed-in agents |
| `lifecycle/` | Steps, turns, review rounds, analysis, reviews of other people's pull requests, guidance, screening |
| `workflow/`, `db/workflows.rs`, `lifecycle/graph.rs`, `lifecycle/graph/` | Workflow graphs, their checks and planning; versions, runs and requests in the store; running a ticket through its workflow |
| `agent/` | Claude Code, Codex, IBM Bob and OpenCode drivers |
| `contract.rs`, `prompts.rs` | The result file and the prompts |
| `worktree.rs`, `cleanup.rs` | Mirror clone, worktrees, disk retention and `amaru clean` |
| `checks.rs` | Project checks |
| `db.rs`, `ticket.rs`, `settings.rs` | State, ticket states and configuration |
| `settings/stored.rs`, `db/config.rs`, `configure.rs`, `live.rs` | Settings set on the web page: provenance, storage, validated changes and the live snapshot |
| `diagnostics.rs` | The checks `amaru doctor` prints and the setup shows |
| `access.rs` | A project's access check: reads the repository, pushes to the fork (or the repository), acts as `bot_login`, signs in to Jira with the client the daemon claims with. The page runs it after a project is saved and from "Test connection" (`POST /api/projects/{owner}/{name}/access`), never per turn; `live.rs` keeps the last report until a restart, only while the project's settings and the bot account are the ones checked, and drops it when the project is saved or removed or a secret changes |
| `guard.rs` | Running the prompt guard on untrusted text |
| `agents.rs`, `db/agents.rs`, `lifecycle/profile.rs` | Roles, versioned resources, agent profiles and accounts; what a profile adds to a turn |
| `mcp.rs`, `mcp/`, `db/mcp.rs`, `agent/mcp.rs`, `lifecycle/mcp.rs`, `wanaku.rs` | MCP servers: the spec and secret references, the catalog, the test, the store, each CLI's configuration, the servers of a turn, and the Wanaku forwards and gateway |
| `web/` | The web page and its JSON API: the setup (`/api/setup`), projects, runtimes, policy, secrets, accounts, roles, resources, profiles, MCP servers and their catalog, workflows, runs and requests under `/api/...`, the disk page; the first-start token (`web/token.rs`) |
| `login.rs`, `setup.rs`, `install.rs` | Signing agent CLIs in, running their setup steps, installing them |
| `init.rs` | Process 1 in a container: reaping orphaned processes |
| `testing.rs` | Test doubles: an in-memory forge, a scripted agent CLI and local Git remotes |
| `forge/` (crate `amaru-forge`) | GitHub issues and pull requests through `gh`, Jira issues through `HttpClient`, their wiki markup turned into Markdown; the issue providers. It knows nothing of the daemon, which uses it as `crate::forge` |
| `support/` (crate `amaru-support`) | What the crates share: child processes (`process.rs`), HTTP through `curl` (`http.rs`: Jira, Wanaku and the test of an MCP server), the log line and locks |
| `guard/` (crate `amaru-guard`) | The prompt guard: model download and ONNX inference |
| `bot/` (crate `amaru-bot`) | A host command that runs coding bots in Podman or Docker containers (one container, volume and host port each) and writes new bot folders from `bot/templates/` |

The prompts in `prompts/` are compiled into the binary. An installation can
override one by putting a file with the same name in a `prompts/` directory
next to the daemon file (or in the daemon's home directory when there is no
file). One that cannot be read is logged, and the built-in prompt is used.

Configuration lives in `src/settings.rs`; `examples/amaru.yaml`,
`examples/daemon.yaml` and `examples/project.yaml` are loaded by the tests, so
they stay valid.
