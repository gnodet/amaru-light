# Architecture

How Amaru Light is built: its principles, components, modules and the
ticket lifecycle in the code. For using and operating it, see the
[documentation](../README.md#documentation). For the target Runtime deployment/execution model, see
[distributed execution](distributed-execution.md); cross-product ownership and ADR reconciliation are being tracked in
[Amaru PR #587](https://github.com/amaru-oss/amaru/pull/587) until that work is merged.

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

Non-goals for the standalone product remain team features (multi-tenancy,
RBAC), auto-merge, agent SDKs and a general-purpose workflow engine. The
separate target Runtime deployment model may integrate optionally with
Platform for cross-Runtime governance; this does not make Platform or team
features prerequisites for standalone operation. Projects can shape how
their tickets run with [project workflows](#project-workflows), but those
run on the same lifecycle, one ticket at a time.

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
| Forge | Push branches, open pull requests, read reviews and checks (through ETag-conditional GETs), reply and resolve review threads, re-request reviews | GitHub through `gh` (`src/forge/github.rs`) |
| Agent drivers | Start and resume sessions, stream events, cancel | Claude Code, Codex, IBM Bob, OpenCode and oh-my-pi (`src/agent/`) |
| Workspace | Mirror clone, one worktree per ticket, retention | Git worktrees (`src/worktree.rs`, `src/cleanup.rs`) |
| Checks | The project's commands, with timeouts | `sh -c` (`src/checks.rs`) |
| Store | Tickets, states, session IDs, the event log, and the settings set on the web page | SQLite (`src/db.rs`) |
| Settings | The optional daemon file composed with stored runtimes, projects, policy and secrets; rebuilt live | `src/settings.rs`, `src/settings/stored.rs`, `src/live.rs`, `src/configure.rs` |
| Web interface | The pages and JSON API served by `amaru serve` | `src/web/`, assets in `web/` |
| Prompt guard | Screens untrusted text before the agent reads it | `src/guard.rs`, `src/lifecycle/screen.rs`, crate `guard/` |
| Bot runner | Runs coding bot images on a host and scaffolds new ones; not part of the daemon | crate `bot/` (`amaru-bot`) |
| Remote hosts | Run agent turns and checks on other machines; the server keeps the database and the forge | `src/host/`, `src/site.rs`, `src/scheduler/hosts.rs` |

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
reviews, checks and conflicts are still read every tick, as before. The ETag
cache stores each response as its raw JSON text and is bounded by both a fixed
entry cap and a byte budget (least-recently-used eviction), and a pull request's
gate entry is dropped once it is seen closed or merged, so a long-running daemon
stays flat.

Settings have one owner each. The daemon file (optional) declares bootstrap
keys and, for installations managed as code, runtimes, projects and policy
keys; those are read only on the web page. Everything else is set on the web
page, stored in SQLite and applied at once: a change rebuilds the services
snapshot (`Live`), which the scheduler and requests take afresh while a
running job keeps the one it started with. `SIGHUP` reads the file again. See
[configuration-architecture.md](configuration-architecture.md).

### Distributed execution (target)

The current daemon spawns agent CLI child processes locally; the target keeps Runtime as the coordinator and migrates each Assignment to container execution, extending the same provider/strategy contract to optional remote Environment Workers. Podman is preferred and Docker is supported as an alternative. A container is an execution strategy, not a Host. Remote Workers are added only when a workload needs capabilities unavailable locally; they do not own scheduling or ticket lifecycle. This is a target architecture, not a claim that distributed Workers are already shipped. See [distributed execution](distributed-execution.md) and [Epic #270](https://github.com/amaru-oss/amaru-light/issues/270).

Terminology: the existing configuration/schema field `runtime` refers to an agent CLI/backend; call that an **Agent Runtime** or **Agent Driver** in architecture prose. The `amaru-bot` setting `runtime = podman|docker` refers to the **container runtime/provider**. Reserve **Amaru Runtime** / **Runtime** for the daemon/execution product. Existing persisted names and API fields remain unchanged until an explicit compatibility migration is approved.

### Agent drivers

| Driver | New session | Resume |
| --- | --- | --- |
| `claude` | `claude -p --output-format stream-json --verbose` | `--resume <session>` |
| `codex` | `codex exec --json` | `codex exec --json resume <session>` |
| `bob` | `bob run --format stream-json --trust` | `--resume <session>` |
| `opencode` | `opencode run --standalone --format json` | `--session <session>` |
| `omp` | `omp --mode json` | `--resume <session>` |

Each turn saves its cost, tokens and API time as one row of
`session_costs`, which the Costs page and the ticket's Costs card sum.
Claude Code reports a resumed session's cost and API time as running
totals for the whole session (`TurnResult::session_totals`), so the row
also keeps the session and those totals, and the next turn that resumes
the session records the difference (`Job::turn_cost`). A new session, or
a total smaller than the last one, records the total as it is.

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
longer gets the servers of the account's own Claude settings; omp likewise
gets exactly the profile's through `--only-mcp`; Codex and OpenCode merge
them over their own configuration. A turn of a runtime name keeps the CLI's
own configuration. Each turn takes the servers as they are when it starts,
also in a running ticket.

| Driver | How the turn gets its servers |
| --- | --- |
| `claude` | `.amaru/mcp.json` (Git-ignored, mode 0600, removed after the turn) through `--mcp-config` and `--strict-mcp-config`; `${NAME}` stays as written |
| `codex` | `-c mcp_servers.<id>={...}`; secrets by name (`env_vars`, `env_http_headers`, `bearer_token_env_var`) |
| `opencode` | `OPENCODE_CONFIG_CONTENT`, with `{env:NAME}` |
| `omp` | `.omp/mcp.json` (Git-ignored, mode 0600, removed after the turn) through `--only-mcp`; `${NAME}` stays as written |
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

### Remote hosts

With `hosts: {enabled: true}`, remote hosts (`amaru host`) are capacity
beside the daemon's machine: a new ticket runs on a host when one can take
it, and on the daemon's machine when that machine has a slot of its own
(`max_parallel`). `max_parallel: 0` makes the daemon an orchestrator — it
still polls, talks to the forge and serves the web page, but every ticket
runs on a host. The `Site` trait
(`src/site.rs`) abstracts where processes and file access run:
`LocalSite` for the daemon, `RemoteSite` (`src/host/remote.rs`) for a
host. The hub (`src/host/hub.rs`) tracks connected hosts and dispatches
calls; the client (`src/host/client.rs`) is the host-side loop.

A place is the daemon's machine (when `max_parallel` is not 0) or an
online host. `Scheduler::ready_somewhere` asks each in turn, so an agent
signed out in one place does not stop the work: `can_work` and
`Place::Any` (`src/scheduler/hosts.rs`) only give up when every place is
out, and the web page shows them one by one (`agent_places` in
`/api/info`). The scheduler assigns each ticket to a free host and records
it (`ticket.host`). `Services::for_ticket` builds a `Services` with the
right workspace and site for the ticket's host, and returns `HostGone`
when the host is offline — never the server. The host pushes through
Git bundles that the server imports and pushes to GitHub; the token
never leaves the server.

The daemon file's runtimes name paths and variables of the daemon's own
machine. A host that keeps the CLI elsewhere, or reaches a different
endpoint, overrides them under `hosts.hosts.<name>.agents.<runtime>`;
`Services::resolve_at` and `resolve_pinned` apply it, so the sign-in check
and the turn agree on what a host runs.

See [remote-host-poc.md](remote-host-poc.md) for setup and operation.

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
                   merged, or one on an integration branch whose issue's
                   dependencies changed: freshen rebuilds its integration
                   branch, if it has one, rebases, or retargets onto the
                   base, and pushes; `src/lifecycle/review.rs`; the workflow
                   step that waits does it, if the ticket has a run, see
                   "Workflows")
QUEUED -> WAITING (a dependency has no pull request yet, or the dependencies'
                   pull requests conflict and the agent's merge did not
                   resolve it) -> QUEUED
any state -> BLOCKED (reason posted on the issue) | CANCELLED (issue closed)
```

`PLANNING` runs only when a project opts into the plan phase (`plan` or the
effort agents); a project that does not keeps `PREPARING -> IMPLEMENTING`.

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

With `review.resolve_threads` on, a line comment the agent leaves unanswered is
not marked handled: it is offered once more, in a new round, until the agent
answers it or a person resolves its thread on GitHub. If it is skipped that
second time it is handled and a `FEEDBACK_LEFT_OPEN` event records it, so a
stubborn nit can neither loop nor use up `max_rounds` — a round made only of
comments offered again does not count against `max_rounds`, so one skipped nit
per reviewer round never blocks the ticket. A thread whose resolving was refused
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
come in before the base moves on. It is skipped only for stacked tickets,
whose branch is the daemon's alone and which keep themselves on their parents
with their own `--onto` rebase (`freshen`); a push to such a branch is not
caught up: after one rejected push, the daemon forces over it.

A ticket whose issue depends on others that are tickets with a pull request
is stacked on them (`src/lifecycle/stack.rs`). On one parent, its branch
starts from the parent's and its pull request targets it. On several, the
daemon builds an integration branch, the ticket's branch with `-base`
appended: the project's base with each parent's branch merged in, in the
order of the dependencies, pushed to `origin`. The ticket's branch starts
from it and its pull request targets it, so that its diff is its own; a pull
request from the fork to upstream targets the base branch and says so, while
one inside the fork targets the integration branch, which is in the fork too.
A dependency is looked up among issues of the ticket's own kind
(`Kind::siblings`): a fork issue's are the fork's, never upstream's with the
same number. A ticket on a host merges its parents there, in the host's clone,
and the server pushes the result and deletes it. The integration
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
request's base closes it; a pull request from the fork to upstream
targets the base branch, so there it always goes. A delete that fails is tried again by
later polls, up to three times in all (`Integration::failures`). A ticket
that comes back from a terminal state builds the branch again if it is
gone before its worktree is made, and rebases its branch `--onto` the new
tip from the old one at once.

Parents that merge cleanly are merged in the clone, without a worktree.
When one conflicts with an earlier one, the daemon makes a temporary
worktree (under `merges/`, beside the tickets' worktrees, which the sweep
never lists) at the commit built so far and runs a real `git merge` there.
The clone has `git rerere` on (`src/worktree.rs`), so Git replays a
resolution recorded at an earlier build, and the daemon commits the merge
without an agent turn. What is left goes to one agent turn in that worktree
(`prompts/merge_parents.md`), in a session of its own; the merge counts only
when it is finished, is a merge of the two expected commits and leaves no
conflict markers, and Git records its resolution when it is committed. The
daemon gives the merge commit its own message, without Git's `# Conflicts:`
lines. A merge turn that would block the ticket (a timeout, no result file)
leaves the merge unresolved instead, with a `MERGE_TURN_FAILED` event. A
`PARENTS_MERGED` event names the parents, the files and whether the merge
was resolved from memory or by the agent. The temporary worktree is removed
whatever the outcome, and one a stopped daemon left is removed when the same
ticket builds again or ends. Parents the agent left unresolved, and a parent
that conflicts with the base alone (for its own ticket to rebase, with no
turn), leave a ticket without a worktree `WAITING`, and a published one with
its pull request as it is and a `STACK_CONFLICT` event; neither is tried
again until one of their tips moves. A ticket back from a terminal state
blocks on such a conflict, since its worktree cannot be made without its
base. Since every worktree shares the clone's rerere cache, a rebase that
conflicts the way an earlier one did gets its resolution staged too, but Git
still stops: the daemon's own rebases give up as before, and the agent's
rebase turn finds the resolution in place. The daemon's cherry-picks
(`cherry_pick_range`) run without rerere, so that a replayed resolution is
never mistaken for an empty commit. A ticket is stacked when it is
prepared, and on a workflow the step that waits for the review runs this
refresh (see "Project workflows").

A ticket on an integration branch follows its issue's dependencies as they
change. Each review poll compares them ("Blocked by" and "Depends on" lines
in the body, and GitHub's own dependencies) with the ticket's parents, read
from the issue the poll already fetched, so it costs no forge call; the
ticket keeps them as `dependencies`. A dependency added with a pull request
to stack on, one removed from the issue, or one whose ticket was cancelled
sends the ticket back to `PUBLISHING`; its own job takes the new list
(`Job::follow_dependencies`, a `PARENTS_CHANGED` event names the parents
added and removed), and the integration branch is rebuilt from the base and
that list, with the old tip as the fork point, as when a parent merges. A
conflict recorded for the old list does not hold the rebuild back, and
reordering the dependencies alone rebuilds nothing. A dependency without a
pull request yet is left out until it has one, and holds nothing back;
`Store::dependents` finds the ticket through it, so its publish wakes the
ticket. When the dependencies left are all waiting for their pull request,
the ticket keeps the parents it has until one of them has one, since a
ticket that leaves its integration branch never comes back to it. With no
dependency left the ticket retargets onto the base, as when every parent
merged. A ticket on one parent, or none, keeps the list it started with.
The GitHub source lists only open dependencies, so a parent whose pull
request merged and closed its issue may leave as removed (`PARENTS_CHANGED`)
before its ticket is DONE; the branch is the same either way.

A ticket on an integration branch may also have nothing of its own: merging
its parents can be all its issue asks for. Its agent may then end a turn
with no commit (any other ticket is blocked for it), and its pull request
opens on the project's base, since GitHub refuses one with no commits
against the integration branch; it lists the parents and says it is not
meant to be merged; its body is not rewritten when the parents change. That
choice is kept on the ticket (`Ticket::pr_on_base`), so that a later commit does
not move the pull request's base. A conflict of that pull request with the
base is a parent's, so it is not handed to the agent as review feedback.
Once no parent is left (they merged, or left the dependencies), such a
ticket with still no commit of its own would push the base itself, and
GitHub closes a pull request with no commit ahead of its base: the ticket
blocks instead, without pushing, with its pull request open, for a person
to close the issue or guide it to a change of its own. It never ends by
itself.

A workflow-driven ticket follows its dependencies too: its review poll
reads them, and a change has the step that waits for the review refresh
the branch, as a parent that moves or merges does; its publish applies the
new list. It may end its steps with no commit of its own on an integration
branch, and its pull request then opens on the base, as above.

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

### Fork-first work and promotion

A project with a `fork` and `promote: on_ready` works on its upstream GitHub
issues inside the fork first (`ImplementationData::fork_first`, set when the
ticket is claimed, or with `amaru claim --promote` / `--no-promote`, and fixed
once the ticket starts). Until then the ticket page's "Work on the fork first"
switch changes it: `POST /api/tickets/{id}/fork-first` with
`actions::set_fork_first`, which refuses it once the ticket left `QUEUED` or
`WAITING`, ran a workflow or opened a pull request, for a ticket claimed to
adopt a pull request, and for anything but a GitHub issue of the project. A job
that read the ticket before the switch starts no run for the old choice: a run
starts only while the ticket's row is at the version its job read
(`Store::start_run_at`), so the job gives way and keeps the switch
(`Job::give_way`), and the next job starts the workflow the switch calls for.
The fork itself is pinned in `Ticket::push_to` at claim, so a
later change of the project's `fork` does not move the ticket. Jira, `tickets_from` and adopted tickets refuse it, and an issue
that already has an open pull request is adopted as usual and loses
`fork_first`. Such a ticket always runs a workflow with a Promote step: the one
its labels map to when it has one (else it blocks and says why), or the
built-in Contributor workflow; never the classic pipeline, which blocks it.

```text
implement -> checks -> publish (a pull request inside the fork, "Refs owner/name#N")
  -> await review <-> address review          (feedback and checks on the fork PR)
  -> Promote button -> prepare upstream (agent drafts the texts)
  -> approve promotion (a person; rejecting goes back to the fork, the comment as guidance)
  -> promote (the upstream pull request, "Fixes #N", the fork PR closed)
  -> await review <-> address review -> DONE  (the upstream merge)
```

Publishing a fork-first ticket brings the fork's base branch up to upstream
first (`Forge::sync_fork`), then opens the pull request inside the fork
(`Job::pr_target`); merging it there closes nothing, and the ticket is not
done: it keeps waiting for Promote. The Promote button (`POST
/api/tickets/{id}/promote`, `actions::promote`) ends the review wait with
`promote`; it is refused for a ticket that is not fork-first or is promoted
already, one that is not waiting for review, one stacked on a parent that is
not `DONE`, and one whose workflow has no Promote step or no branch for the
`promote` review result (`Graph::branches_on`). The ticket view carries
all these reasons (`actions::promote_refusal`, with
`lifecycle::promotion_blocked` for the workflow's) (`promote_refusal`, and `fork_first_refusal` for the switch), so
the page disables the button and the switch and says why; it also shows the
fork issue, fork pull request, upstream issue and upstream pull request, each
a link once it exists, and the approval card shows the drafts (`shown`) as
read-only text above Approve and Reject. The Promote step (`src/lifecycle/promote.rs`) pushes the branch
from the worktree's `HEAD`, opens the upstream pull request from the same fork
branch with the approved description, closes the fork one, comments on the
issue and records `PROMOTED`. Each forge call is followed by a save of what it
made (`Promotion`), so a daemon that stops halfway opens one upstream pull
request, closes the fork one once and comments on the issue once (the step run
again after a restart finishes what is missing); a fork pull request left open
is closed at the next review poll, and a close that keeps failing is recorded
once (`FORK_PR_NOT_CLOSED`). Review rounds count afresh on the upstream pull
request, and the drafting step's summary does not replace the work's. A human step the run reaches again says
which round its request is in the issue notice.

### Contributor flow: tickets from the fork's issues

A contributor who keeps notes and experiments in their own fork sets two
things on the project: `promote: on_ready` (above) for upstream issues, and
`intake.fork_issues: true` to take tickets from the fork's issues too (both
need `fork`; neither works with `jira` or `tickets_from`). The autonomous
intake then runs its selector against the fork as well (one more `eligible`
call per poll: on GitHub, one issue list per intake label and one for the
assignee, then the blockers of each issue found) and claims those issues as `Kind::Fork` tickets; a person can
claim one with `owner/fork#N` on the command line or the web page, but not a
pull request inside the fork. The fork cannot also be a configured project:
its issues would then be tickets of both. Milestone intake stays upstream only. Such a
ticket is always fork-first, whatever `promote` says, and nothing clears it:
an open pull request inside the fork that already closes the fork issue
blocks it instead of being adopted. Its comments and labels go on the fork
issue (`Ticket::forge_item`), its branch is `amaru/fork-N-…` so that it
never meets upstream `#N`'s, and its `Depends on #M` names fork issue `#M`:
dependencies and stacking look the parent up with the child's kind
(`Kind::siblings`, `Store::dependents`).

Promoting a fork ticket also opens the upstream issue, from the drafts'
`upstream_title` and `upstream_body`, which it requires until that issue
exists (drafting again after it was opened leaves them out). The issue's
body carries a marker, `<!-- amaru:promoted-from owner/fork#N -->`; the
marker is saved before the issue is asked for, so an attempt after a crash
looks for it (`find_issue`, the search API) instead of opening a second one,
and only such an attempt searches. The upstream pull request fixes the new
issue, and the fork issue is told where the work went. When the upstream pull
request merges, the ticket closes the fork issue with a link to it
(`Kind::stays_open`: no pull request closes it); when it is closed without
merging, the fork issue is told and stays open. `amaru doctor` warns when a
fork whose issues are taken has them turned off, as GitHub does on a new fork.

### Whose move a ticket is

The ticket list says whose move each ticket is: `Ticket::waiting_on`, computed
for the page and never stored (no state is added for it). The first rule that
matches wins:

| # | Situation | `waiting_on` |
| --- | --- | --- |
| 1 | The ticket ended (`State::is_terminal`) | none |
| 2 | Its workflow run has a request open for a person | `you` |
| 3 | `AWAITING_REVIEW` with its pull request still inside the fork (`Ticket::fork_first_unpromoted`) | `you` |
| 4 | `AWAITING_REVIEW`, any other ticket | the project's `review.by` |
| 5 | Anything else, `BLOCKED` and `ADDRESSING_REVIEW` included | none |

`review.by` (`me` or `others`, by default `others`) says who reviews the
project's pull requests once they are in its repository; it only changes what
the page lists as waiting for you, never what the daemon does with a review. A
ticket whose project is gone counts as reviewed by others. A project without a
fork, a Jira project and a `tickets_from` project only reach rows 1, 2, 4 and 5.
The list filters with `waiting_on=you|others` (`waiting=true` still means
`you`), `Store::tickets_page` expresses the same rule in SQL, and
`GET /api/tickets/counts` gives `waiting` (for you) and `waiting_others`.
The page's "Waiting for you" and "Waiting for others" buttons use them, and
the state badge of a ticket awaiting review inside the fork reads "review in
fork". Everything comes from the store and the settings: no forge call.

### Ticket origins

A ticket enters the queue through one of four origins (`Origin` in
`src/ticket.rs`):

| Origin | How it enters |
| --- | --- |
| `Manual` | Claimed by a person from the CLI or the web page |
| `Milestone` | Picked up from a GitHub milestone |
| `Autonomous` | Picked up by label (`intake.labels`), from the fork's issues too with `intake.fork_issues` |
| `Adopted` | An existing pull request the daemon takes over |

When an issue already has an open PR that addresses it, its ticket adopts
that PR in the mode a person chose and switches to the Adopt workflow;
without a choice, it blocks and asks (see above). This holds for every
origin, so a labelled issue with a pull request is not passed over in
silence. Analysis tickets change no code and ignore the pull request.

The search for that PR (`Forge::prs_for_issue`, matched by `pr_addresses` in
`src/forge/mod.rs`) respects the issue's kind: a GitHub issue is found by a
closing keyword and `#N` of its own repository, a `tickets_from` issue by
`Tests for owner/name#N` or a closing keyword and `owner/name#N`, a fork issue
by a closing keyword in a pull request inside the fork (`IssueRef::pr_repo`),
and a Jira issue by its key in the pull request's title or after a closing
keyword — never by a bare `#N`, which would be an unrelated GitHub issue. A
fork issue's ticket blocks instead of adopting what it finds (see the
contributor flow above). Adopting a pull request directly (a PR reference in
the claim dialog or on the CLI) stays a GitHub-only feature: for a Jira or
`tickets_from` project the preview and the claim both refuse it.

### What a ticket works on

A ticket's `number` names what its `kind` says (`Kind` in
`src/ticket.rs`): a GitHub issue of the project, a Jira issue (with its key
in `key`), an issue or pull request of the `tickets_from` repository, an
issue of the project's fork (`fork:owner/name`, with `intake.fork_issues`),
or an adopted pull request. `Ticket::subject()` turns the two into a `Subject`,
which names the item in logs and prompts, links it, and says how the pull
request refers to it (`Closes`, `Fixes`, `Tests for` or `Part of`).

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

A ticket's goal (implement or analyze) is stored once, as the tag of its
payload (`TicketData`), which holds the fields only that goal uses:
`ImplementationData` keeps the adoption mode, the pull request awaiting a
mode, the one a takeover supersedes, and whether the ticket works on the fork
first and how far its promotion got. `Ticket::goal()` reads it.

A ticket's pull request is read through `Ticket::pr`, which gives its number
with the repository it lives in (`Ticket::pr_repo`): the fork pinned at claim
while a fork-first ticket is not promoted (none if it has no pinned fork, never
the upstream repository), the ticket's repository otherwise. The
number changes meaning at promotion, from the fork pull request to the
upstream one, so it is never read without that repository.

An issue claimed for analysis (`intake.analyze_label` or `--analyze`) takes
`PREPARING -> ANALYZING -> DONE`: the agent writes `.amaru/analysis.md`,
the daemon posts it on the issue, and nothing is pushed
(`src/lifecycle/analyze.rs`).

A worker slot (`max_parallel`, at most 4) is held for agent work and for
local checks: a ticket in `AWAITING_REVIEW` does not use one, nor does one
in `CHECKING` when every check of its project is `remote` and none failed
for the agent to fix (waiting on CI costs the machine nothing). A project
with a local check holds the slot for the whole check run, remote checks
included, so that a heavy build cannot run once per ticket at the same
time (`ProjectSettings::ticket_uses_worker`). A job keeps its slot from one
state to the next while the ticket needs one, unless a waiting job outranks
the ticket's new step: then the job stops at the state change, the slot goes
to the waiting job, and the scheduler starts the ticket again at its new
rank (`Job::yield_to`).

The slots are served by step, not by arrival (`src/scheduler/slots.rs`).
When one frees, it goes to the waiting job whose ticket is nearest done:
`PUBLISHING`, then `ADDRESSING_REVIEW`, `SELF_REVIEW`, `CHECKING`,
`IMPLEMENTING`, `ANALYZING`, `PREPARING` and `QUEUED` last. A ticket that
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

The web page shows and edits this: the project settings editor follows the
ticket's lifecycle — a Triage area (`effort.triage`, `effort.default`,
`effort.max`), a Plan area (`plan` and the plan agent row), an Implementation
area (the implement agent row and `effort.escalate`), and the Review area (the
self review, the review agent row and `effort.risk_paths`) — saved whole through
`PUT /api/projects/{owner}/{name}`; a daemon-file project shows the same split
read-only. The claim dialog and the ticket page offer the effort level and the
plan choice (the ticket page's controls disable once implementation starts),
the ticket's Effort block shows the level, its source, the reasons, any
escalation and the plan, and the timeline reads the `EFFORT_ASSESSED` and
`EFFORT_ESCALATED` events. The plan the planner wrote is served, while the
worktree still holds it, from `GET /api/tickets/{id}/plan`.

### The plan phase

When a project opts in (`plan: on`/`adaptive`, or several effort levels),
a ticket runs `Job::plan_phase` (`src/lifecycle/plan.rs`) before
implementing — as the `PLANNING` state on the classic path and the
`SystemAction::Plan` step on the workflow path. It can run a triage turn
(with `effort.triage`) that judges the level and whether a plan is needed,
and a planner turn (with the plan agent) that writes a plan to
`.amaru/plan.md`, kept out of the branch like the analysis file. Later
implement turns carry the plan in their prompt and may hand the work back to
plan once if they hit design the plan missed. Triage clamps to the ceiling
and records an `EFFORT_ASSESSED { phase: "plan" }` event; a triage that
fails falls back to `effort.default` so the work never stops. `plan: adaptive`
and `review.self: adaptive` require a triage agent.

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

### Escalation

With `effort.escalate: true`, a ticket whose implementation struggles at its
level redoes it at the next one instead of blocking (`Job::escalate`,
`src/lifecycle/escalate.rs`). The signals are the ones the engine already
tracks: the fix rounds run out (`steps.rs::fix_checks`, before the second
opinion), the agent is challenged to exhaustion (`settle.rs` on the classic
path, `graph/agent.rs` on the workflow path), a classic implement turn times
out (a `Struggle` from `turn.rs::judge`, handled in `drive`'s `stop`), or an
implement turn hands its work back to plan a second time after the re-plan.
Escalation raises the level through `raise_effort` (recording an
`EFFORT_ESCALATED { from, to, signal, reason }` event), pushes the old level
onto `effort.escalations` so each level is left at most once, and starts a fresh
session — a session cannot change its model or runtime — clearing the session
id, agent and pin and resetting the fix rounds and the second opinion. The
branch and its commits are kept; a handover note of what was tried, the failure
and the plan is written to `.amaru/handover.md` (out of the branch like the
plan) and carried in the next implement, fix or step prompt. The level only
ever rises and never passes `effort.max`, so at the ceiling the second opinion
stays the last resort before the ticket blocks. A ticket whose agent a person
chose, a workflow step with an explicit `agent`, a person's level, and a
terminal ticket are never escalated: the choice wins. The fix-round signal is
shared by both paths (the workflow's `run_checks` fixes through the same
`fix_checks`); the workflow's challenge signal retries the agent step with the
stronger agent.

## Project workflows

The engine owns the lifecycle, the project defines the workflow, and the
agent owns the implementation.

A workflow is a graph of steps (`src/workflow/model.rs`): agent steps,
human steps (an approval or a form), system steps that wrap the built-in
pipeline's work (plan, run checks, self review, publish, await and address
the review, post an analysis, promote fork-first work upstream), conditions,
parallel splits and joins, and ends.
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
- **Runs are ticket-bound.** An issue's first label with a mapping picks
  the workflow, else the project's default mapping; with no mapping the
  ticket takes the built-in pipeline above. A run can also start from the
  web page. The built-in Default workflow (`src/workflow/builtin.rs`)
  reproduces that pipeline as a graph. The built-in Adopt workflow does the
  same for adopted PRs: it runs `run_checks`, review and publish steps,
  skipping `implement` and `self_review` since the code already exists. The
  built-in Contributor workflow runs fork-first tickets: the Default pipeline
  inside the fork, and from its review (`await_review.result` is `promote`) a
  Prepare upstream agent step, an approval that shows its drafts and the
  Promote system step, back into the same review loop (see "Fork-first work
  and promotion"). Built-in workflows are added at each start when missing,
  so a new one reaches existing databases without a migration.
- **The engine decides.** `src/workflow/plan.rs` computes, as pure
  functions, which steps follow a step that ended. `src/lifecycle/graph.rs`
  runs them in the ticket's job, so steps on parallel branches run one at
  a time and a restart runs an interrupted step again. Each transition is
  one transaction.
- **One set of step bodies.** The checks, self review, publish and address
  review steps (`src/lifecycle/steps.rs`, `review.rs`) return a `StepEnd`
  (checks passed, review passed, branch changed, fix needs a slot,
  published, no feedback), never a next state. The built-in pipeline turns
  it into the ticket's next state (`Job::next_state`); system steps turn it
  into their outcome (`src/lifecycle/graph/system.rs`). The operator's
  guidance is one check and one turn (`src/lifecycle/guide.rs`): system
  steps call them through `Job::guide`, the built-in pipeline in
  `Job::drive`. A self review or publish step whose branch the agent changed
  (guidance, review findings, a rebase) runs the checks again before it goes
  on, in `CHECKING`. `Ticket::recheck` remembers that it must, so a step that
  gave its slot back, was unblocked or restarted never pushes that change
  unchecked.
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
  An objective that holds `{{promotion}}` gets the `promote` prompt there,
  with what the project's reviewers (`review.reviewers`, not the bot) said on
  the fork pull request, screened by the guard; a rejected comment is only left
  out there, not answered, since the step runs again on every draft. The agent
  plans, implements, tests and fixes on its own, then writes a result with
  `"contract": 2` (`src/contract.rs`). The engine checks the outputs and
  any handover target against the step, and asks again
  (`prompts/step_challenge.md`) before it fails the step.
- **People step in through requests.** An approval, a form, an agent's
  essential question or a stopped step opens an intervention: the ticket
  blocks with its reason on the issue, and the answer on the web page
  resumes the run (`src/lifecycle/graph/human.rs`). The blocked
  ticket records the state of the step that waits (`blocked_from`), as the
  built-in pipeline records its own, so skipping the checks works on both.
  A human step's `show`
  lists earlier outputs (`node.output`) the request carries under `shown`,
  read-only; a rejection's comment becomes guidance for the steps the
  `failed` connection leads to. An approval or a form
  with required fields is answered only there: guidance, a reviewer's
  comment, `amaru unblock` or removing the label never approve it, and
  guidance given meanwhile waits for the next agent step; the block's
  comment on the issue says so. How far the reviewers' comments were read
  is kept apart from the ticket (`Store::comment_cursor`), so taking one
  moves neither `blocked_at` (the worktree retention clock) nor the
  ticket's version. This holds while
  the run is suspended for such requests only; a ticket blocked for
  another reason (an error) unblocks as usual and the approval stays
  open. A question, a stopped step or a form with nothing required also
  resumes when the ticket is unblocked in any of those ways.
  Publishing a blocked ticket (`src/lifecycle/graph/publish.rs`) counts the
  stopped agent step as done, with what it reported, and owes the branch a
  check run (`Ticket::recheck`); a stopped system step runs again. The run
  then goes on to its publish step with no further agent step and no self
  review; an approval or a form on the way still asks, before the checks
  when it comes before the step that runs them. It is refused, with the
  reason, when another agent step comes before a publish step, when a
  condition before it reads a required output the stopped step left out,
  when the branch has no work on it, when a parallel branch is not finished,
  and when the run has ended.
  A rejected approval takes the step's `failed` edge; with no such edge
  the run is cancelled and the ticket stays blocked, with the rejection
  and its comment as the reason. Unblocking or guiding it then starts a
  new run of the workflow: the person's "no" is never asked again on the
  same run, and the workflow does not start over by itself. More
  generally, a run that ends without success while no job runs it (an
  answer that leads to an end step, or a rejection) is settled by the next
  job as `end_ticket` would settle it (blocked, or cancelled for a
  `cancelled` end step) before any new run starts; the `RUN_FINISHED`
  event and the stop events after it tell the two apart.
  Non-essential questions are posted on the issue and the run goes on.

The web page draws a workflow with React Flow: a designer under the
project's Workflows tab, and a live monitor for each run.

## Runtime and safety

- One process; polling (60 seconds by default), no webhooks.
- Each state transition is stored before its side effect, and side effects
  are idempotent, so a restart resumes where it stopped. Check results are
  saved per commit, so a restart does not run again the checks that passed.
- A ticket row has a version that every save counts up. A save of a copy
  read at an older version fails with `Conflict` (`src/db.rs`) instead of
  undoing what someone else saved: a job that holds the ticket ends with
  the operator's state (a cancel stands) and keeps its own progress, such
  as a pull request it opened, and an operator's action fails with "try
  again" (HTTP 409 on the web page). A job told to stop cancels the
  ticket only when the stored ticket is cancelled. A state change
  and its event are saved in one transaction (`Store::save_with_event`).
- Transient errors retry with backoff and do not consume fix budgets.
- No merges. Pushes only to branches the daemon created; a rebased branch
  is pushed with `--force-with-lease`.
- Worktrees separate changes but are not a sandbox: the agent and the checks
  run with the daemon user's permissions. Run the daemon in a container or a
  VM.
- Disk is freed in two passes (`src/cleanup.rs`), on every poll and on
  request (`amaru clean`, `POST /api/worktrees/clean`, the Disk page).
  `sweep` deletes the worktrees no unfinished ticket uses, and those of
  blocked tickets with `--blocked`. `free_build` keeps the worktrees of
  tickets waiting for a review, and of blocked ones still within
  `workspace.keep_blocked`, and runs the project's `workspace.clean`
  command in them (`cargo clean`, `mvn -q clean`, `rm -rf node_modules
  dist`...): only the project knows where its build output lives. The
  checkout, the branch and uncommitted work stay; the next round builds
  again. A worktree is skipped while a job runs on its ticket, when nothing
  happened on the ticket since its build output was last freed (the time in
  `.amaru/build-cleaned` against the ticket's latest event, its own
  `BUILD_CLEANED` and `BUILD_CLEAN_FAILED` events left out), and, when the
  daemon runs it on its own, until the ticket is untouched for
  `workspace.clean.after`. A command that fails is logged and recorded on
  the ticket, writes no marker, and the other worktrees still go. While a
  ticket's build output is freed its id sits in `Services::cleaning`, which
  the scheduler and the web API share: `dispatch` starts no job on it, and
  the pass reads the ticket again once it holds it, so a review that comes
  in waits for the clean instead of building under it. After the command it reads
  the ticket again and checks the worktree is still there (a merge, the
  blocked retention or a sweep may remove it meanwhile): if not, it writes
  no marker and records nothing, and it never recreates the worktree
  directory, which would make `git worktree add` refuse it later. `amaru clean --build`
  runs outside the daemon and relies on the tickets' states alone. The
  daemon runs this pass beside its loop, one at a time.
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
| `scheduler.rs`, `scheduler/` | Intake, the run loop, keeping tickets in step with GitHub, taking work only for signed-in agents |
| `lifecycle/` | Steps, turns, review rounds, analysis, guidance, screening |
| `workflow/`, `db/workflows.rs`, `lifecycle/graph.rs`, `lifecycle/graph/` | Workflow graphs, their checks and planning; versions, runs and requests in the store; running a ticket through its workflow |
| `agent/` | Claude Code, Codex, IBM Bob, OpenCode and oh-my-pi drivers |
| `forge/` | GitHub issues and pull requests through `gh`, Jira issues through `curl`, their wiki markup turned into Markdown |
| `contract.rs`, `prompts.rs` | The result file and the prompts |
| `host/`, `site.rs` | Remote hosts: the hub, protocol, client and `RemoteSite` |
| `worktree.rs`, `cleanup.rs` | Mirror clone, worktrees, disk retention, freeing build output and `amaru clean` |
| `checks.rs`, `process.rs` | Project checks and child processes |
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
| `guard/` (crate `amaru-guard`) | The prompt guard: model download and ONNX inference |
| `bot/` (crate `amaru-bot`) | A host command that runs coding bots in Podman or Docker containers (one container, volume and host port each) and writes new bot folders from `bot/templates/` |

The prompts in `prompts/` are compiled into the binary. An installation can
override one by putting a file with the same name in a `prompts/` directory
next to the daemon file (or in the daemon's home directory when there is no
file).

Configuration lives in `src/settings.rs`; `examples/amaru.yaml`,
`examples/daemon.yaml` and `examples/project.yaml` are loaded by the tests, so
they stay valid.
