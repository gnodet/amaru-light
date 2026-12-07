# Web interface

`amaru serve` also serves a small web interface, at
<http://127.0.0.1:8765> by default. It shows what the daemon is doing and
offers the same actions as the command line:

- **Tickets**: every ticket with its state, pull request and last change.
  The counters filter the list: in progress, awaiting review, needing you,
  finished, counted over every ticket. Search by id, issue, title, branch
  or blocked reason, filter by state, project, agent, origin and goal, and
  sort by id, title, state or last change. The daemon searches, sorts and
  pages the tickets, 25, 50 or 100 at a time, so every ticket is reachable,
  however many there are. The filters, the page and the order are kept in
  the page's address, so a list can be bookmarked or shared. **Claim issue** (in the top bar, on every page)
  takes an issue (`owner/name#42`, its URL, or a Jira key such as
  `CAMEL-12345`) and claims it, as `amaru claim` does; it can pick the agent
  for that ticket instead of the project's default, and **Analyze only**
  claims it as `amaru claim --analyze` does.
- **A ticket**: its links (issue, pull request, branch), the reason it is
  blocked, and a timeline of everything the daemon and the agent did: state
  changes, the agent's messages and commands, failed checks, errors. The
  timeline follows new events as they arrive. **Unblock** and **Cancel** do
  what `amaru unblock` and `amaru cancel` do. **Guide the agent** sends it
  free-form directions, as `amaru guide` does (Ctrl+Enter or Cmd+Enter
  sends); the timeline shows them and when the agent received them.
  **Skip checks** lets the ticket go on as if its checks passed, once, as
  `amaru skip-checks` does: it shows while checks are ahead, and on a ticket
  blocked on failing checks.
  **Publish** appears on a ticket that stopped after the agent committed its
  work but before the pull request (for example, the agent reported
  "blocked" because it could not push): as `amaru publish` does, it runs the
  checks, then pushes the branch and opens or updates the pull request,
  without another agent turn or a self-review.
  **Agent** switches the ticket to another agent, as `amaru agent` does; see
  [Switching agents](../README.md#switching-agents).
  **Waiting for the agent** lists the guidance and check skips the agent has
  not received yet, and **Review round in progress** the review comments,
  line comments and failed checks the agent is addressing, with the threads
  it has replied to.
- **A project** (open it from **Projects** or with Ctrl+K) has three tabs:
  - **Overview**: the counters (each opens Tasks filtered to it); the
    agents in use, that is the one new tickets get, the reviewer and the
    agents tickets were switched to, each with whether it is signed in and
    its unfinished tickets; the project's main settings at a glance; its
    worktrees on disk; and the latest events of all its tickets, with
    **Load older events**.
  - **Tasks**: the project's tickets, paged and filtered as on the
    Tickets page.
  - **Settings**: every setting of the project file, defaults included, in
    the file's sections (agent, repository, Jira, intake, checks, review,
    workspace), each with its key in the file, such as `intake.skip_labels`.
    For a Jira project it also says whether the token's environment variable
    is set. **Agent** picks the agent profile or runtime that new tickets of
    the project get, as `amaru default-agent` does, and shows the profile's
    role, runtime, model and account; the rest is read only: edit the files
    and restart the daemon to change it.
- **Projects**: one row per project with where its tickets come from, how
  many are in progress, awaiting review or finished, a badge for those that
  need you, and the **Default agent** new tickets start with, which can be
  changed in place. Search by repository, fork or Jira project, filter by
  agent and page through them 10, 25 or 50 at a time; all of it is kept in
  the address. A row opens the project.
- **Agents** has four tabs; see [Agents](#agents).
- **Disk**: how long each project keeps the worktrees of blocked tickets
  (`workspace.keep_blocked`), and every ticket worktree with its size, its ticket and whether it is
  still in use, and the free disk space. **Delete** removes the left-over
  worktrees, build output included, as `amaru clean` does; tick the box to
  also delete the worktrees of blocked tickets. Branches stay. The daemon
  deletes left-over worktrees on every poll anyway; this is for when the
  disk is full now. The dialog lists the worktrees it will delete first.
- **Settings**: the theme (light, dark, or the system's), the token the page
  sends, and every setting of the daemon file with its key: the daemon, the
  prompt guard, and each agent with whether it is signed in. An agent's
  `env` shows the names of its variables only, never their values.

**Ctrl+K** (Cmd+K on a Mac) opens a palette that jumps to any ticket or
page, claims an issue or changes the theme.

The page is built into the `amaru` binary; there is nothing else to install
or run. `amaru drain` and `amaru claim --now` do not start it.

## Building the page

The page lives in `web/`: React, TypeScript, TanStack Router, Query, Table
and Form, Tailwind CSS and Radix UI, with the design tokens of the Amaru
website (`web/src/styles/foundations.css`). `make web` (Node.js 22 or later)
builds it into `web/dist`, and the next `cargo build` embeds that folder.
`make install`, `make package` and the container image build it first. A
binary built without `web/dist` serves a short note in its place; the API
works either way.

To work on the page, start a daemon (`make serve CONFIG=...`) and run
`make web-dev`: the page reloads on every change and sends its API requests
to the daemon on `127.0.0.1:8765` (set `AMARU_URL` for another address). A
debug build of the daemon reads `web/dist` from disk, so `npm run build` is
enough to see a change there too. `make web-check` runs the type check,
lint, format check, tests and build that CI runs.

The daemon sends a strict content security policy: scripts and styles only
from the page itself, plus a `<style>` element that carries a nonce, new on
every load, which the dialogs need.

## Settings

```yaml
web:
  enabled: true          # set to false to run without the web interface
  listen: 127.0.0.1:8765
```

The daemon fails at startup when it cannot listen on that address, for
example when another daemon already uses the port. Give each daemon its own
port.

In a container, listen on all interfaces inside the container and publish
the port on the host's loopback:

```yaml
web:
  listen: 0.0.0.0:8765
```

```sh
podman run ... -p 127.0.0.1:8765:8765 ...
```

## Access and the token

Anyone who can reach the port can claim, unblock and cancel tickets, and
sign the agent CLIs in. With the default `127.0.0.1`, that is only the
users of the same machine.

To reach the page from elsewhere, prefer an SSH tunnel
(`ssh -L 8765:127.0.0.1:8765 my-server`) over opening the port. If you do
open it, set a token in the daemon's environment:

```sh
export AMARU_WEB_TOKEN="$(openssl rand -hex 24)"
```

The page then asks for the token once and keeps it in the browser's local
storage. API clients send it as `Authorization: Bearer <token>`. The daemon
logs a warning when it listens on a non-loopback address without a token.

The page does not use HTTPS itself; put a reverse proxy in front of it if
the token has to cross a network you do not trust.

## Agents

The Agents page keeps apart what an agent is responsible for and what runs
it:

- **Roles** (`#/agents`): what an agent is responsible for. Amaru seeds a
  few built-in roles, which can be edited but not deleted. A role's page
  (`#/agents/roles/<id>`) has its overview (responsibilities, outcomes,
  decision boundaries), instructions, linked skills, playbooks and
  knowledge bases, capabilities and permissions, evaluation criteria, and
  its agent profiles.
- **Agent profiles**, made on a role's page: the role on a runtime, with a
  model and an account, and which of the role's resources are on, plus
  extra resources for all projects or one. Projects, the claim dialog and a
  ticket's **Agent** switch choose a profile (`profile:<id>`) or a bare
  runtime. A running session keeps the runtime, account and model it
  started with; the next session uses the profile as it is then.
- **Runtimes** (`#/agents/runtimes`): the agent CLIs of the daemon file,
  each with its version, path, who uses it, **Install** or **Update**,
  **Uninstall** and, when an install fails, what went wrong and what to do
  (no permission, no network, npm missing, not on the `PATH`).
  **Check again** looks for the CLIs again. Known CLIs missing from the
  daemon file are listed with the lines to add.
- **Accounts** (`#/agents/accounts`): each runtime's default sign-in, plus
  accounts you add, several per provider. See
  [Signing agents in](#signing-agents-in).
- **Resources** (`#/agents/resources`): skills, agent instructions,
  playbooks and knowledge bases, shared by the roles and profiles that link
  them. Each change of content is a new version, with a note.

When a ticket runs on a profile, the agent gets, before the task: Amaru's
own rules, then the role, its active agent instructions and playbooks.
Active skills and knowledge bases are written to `.amaru/context/` in the
worktree (kept out of commits), with an `INDEX.md` the prompt points to.
The repository's `AGENTS.md` or `CLAUDE.md` and the runtime's user-wide
instructions are read by the CLI as before. The ticket's timeline records the
profile it ran with: role, runtime, model, account and the resource
versions used.

Deleting a role, resource, account or profile that something still uses
is refused, and the page says what uses it.

## Installing agents

Amaru does not ship the agent CLIs: their licenses differ, and IBM Bob's
grants no right to redistribute it. The Agents page installs them instead.
An agent whose `command` is not on the `PATH` shows **not installed**;
**Install** (or **Update**, once it is there) runs the agent's `install`
command line as the user that runs the daemon, and shows its output.

- By default that is `npm install --global <package>`, into `~/.local`, so
  the CLI lands in the home directory: on a container's home volume it
  survives a new image. The base image has Node.js and npm, and puts
  `~/.local/bin` first on the `PATH`. Outside a container, make sure
  `~/.local/bin` is on the `PATH` of the daemon.
- Once the install finishes, the agent's `instructions` file and `setup`
  steps run, as they do when the daemon starts, since a CLI that was
  missing at the start could not be set up then. Their lines follow the
  install's output.
- Before installing Claude Code or IBM Bob, the page shows whose terms
  apply and asks to go on. Installing Bob accepts IBM's license for you; do
  not publish an image that contains it.
- **Stop** ends an install; one still running after 15 minutes is stopped.
- `install: []` turns the button off, for example when the image already
  has the CLI.
- **Uninstall** runs the agent's `uninstall` command line, by default
  `npm uninstall --global <package>`, after asking. It is refused while an
  unfinished ticket uses the agent. Accounts are kept.

## Signing agents in

Amaru does not ship the agent CLIs or their accounts. The Agents page runs
each CLI's own sign-in command as the user that runs the daemon, so the
login lands where the agent will look for it: in that user's home
directory, or in the directory that `CODEX_HOME` or `CLAUDE_CONFIG_DIR`
point to, set through the agent's `env`.

The Accounts tab lists each runtime's default sign-in and the accounts
you add. **New account** asks for a name, the runtime and how to sign in.
Each added account has its own directory, `<state_dir>/accounts/<id>`,
which the CLI gets as `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or `HOME`, so two
accounts of one provider never share a login. **Sign out** runs the CLI's
sign-out in that directory.

For each account, the page shows:

- **Signed in** or **not signed in**, from the CLI's status command. **Check again**
  runs it again; **Status output** shows what it printed. While an agent is
  not signed in, the daemon claims no work for the projects that use it, and
  the Tickets page says so.
- **Sign in** starts the sign-in command and shows its output as it comes.
  Open the link it prints in any browser, on any device.
  - Codex (`codex login --device-auth`) prints a link and a one-time code.
    Enter the code on that page; the sign-in finishes by itself. Device
    login must be enabled for the ChatGPT account or workspace.
  - Claude Code (`claude auth login`) prints a link. After you approve, the
    page shows a code: paste it into the field under the output and press
    **Send**.
- **Use an API key** signs in with a key instead, where the CLI supports
  it. It runs `codex login --with-api-key` for Codex, writes the key to
  its input and closes it, as `echo "$KEY" | codex login --with-api-key`
  would. The key field is masked. Amaru does not store, log or show the
  key; the CLI keeps its login as usual. Claude Code has no such command:
  give it `ANTHROPIC_API_KEY` through the agent's `env` or the container's
  environment instead.
  IBM Bob has neither: its headless runs read `BOB_API_KEY` from the
  container's environment, so the page shows no sign-in and no status for
  it. See [Bob](configuration.md#agents).
- **Stop** ends a sign-in that is no longer needed. A sign-in still running
  after 15 minutes is stopped.

Other CLIs, or other ways to sign in, are a matter of settings: `login`,
`login_with_key` and `login_status` hold the arguments given to the
agent's `command`; `login_with_key` fits any CLI that reads a key on
stdin until the end of input. For example:

```yaml
agents:
  claude:
    driver: claude
    command: claude
    login: [auth, login, --console]     # Anthropic Console instead of a subscription
  codex:
    driver: codex
    command: codex
    env:
      CODEX_HOME: /home/mini-amaru/.codex-bot
    login: []                           # no Sign in button for this one
```

The status command counts as signed in when it exits with code 0. The
output of a sign-in is kept in the daemon's memory only, and only for the
latest sign-in of each agent.

In a container, keep the home directory on a volume (see
[Build a project container](building-project-containers.md)), or the login
is lost when the container is recreated.

## The API

The page uses a JSON API that scripts can use too. Requests that change
something (`POST`, `PUT`, `PATCH`, `DELETE`) must carry an `X-Amaru-Action` header
(any value), which a page on another site cannot send.

| Request | Does |
| --- | --- |
| `GET /api/health` | `{"ok": true}`, without a token. |
| `GET /api/info` | The version, the ticket states, the projects (`settings` holds each project file with its defaults, durations as the files write them) and the daemon file (`daemon`; agents' `env` by name only). |
| `GET /api/tickets?limit=200` | Tickets, newest first. |
| `GET /api/tickets?page=1&per_page=25` | One page of tickets: `{tickets, total, page, per_page}`. Filters: `repo`, `state` (names separated by commas), `origin`, `goal`, `agent`, `q` (text in the reference, title, branch or reason; a number matches the id or the issue number); order: `sort` (`id`, `updated`, `state`, `title`) and `dir` (`asc`, `desc`). `per_page` is at most 100. With `agent`, the daemon reads every ticket the other filters find. |
| `GET /api/tickets/counts?repo=owner/name` | Tickets by state (`by_state`, `total`) and unfinished tickets by agent (`by_agent`), of one project or, without `repo`, of all. |
| `GET /api/projects/events?repo=owner/name&before={event id}&limit=50` | The newest events of a project's tickets, with each ticket's id, reference and title; `next_before` asks for older ones. |
| `POST /api/tickets` `{"issue": "owner/name#42", "agent": "claude", "analyze": false}` | Claim an issue; `agent` (a runtime or `profile:<id>`) and `analyze` are optional. |
| `GET /api/tickets/{id}` | One ticket. |
| `GET /api/tickets/{id}/events?after={event id}` | Its events, oldest first; at most 1000, ask again with the last id. |
| `GET /api/tickets/{id}/pending` | The guidance and check skips its agent has not received yet. |
| `POST /api/tickets/{id}/unblock` | Let a blocked ticket continue. |
| `POST /api/tickets/{id}/guide` `{"text": "..."}` | Give the ticket's agent directions; see `amaru guide`. |
| `POST /api/tickets/{id}/skip-checks` | Skip the ticket's next checks; see `amaru skip-checks`. |
| `POST /api/tickets/{id}/publish` | Run the checks, push the branch and open or update the pull request of a blocked ticket; see `amaru publish`. |
| `POST /api/tickets/{id}/cancel` | Cancel a ticket. |
| `POST /api/tickets/{id}/agent` `{"agent": "claude"}` | Switch the ticket to another agent; see `amaru agent`. |
| `POST /api/projects/agent` `{"repo": "owner/name", "agent": "claude"}` | Choose the agent new tickets of the project get; without `agent`, the project file's again. |
| `GET /api/runtimes` | The runtimes of the daemon file, with version, path, users and the latest install, and known CLIs missing from it. |
| `GET /api/runtimes/{name}` | One runtime. |
| `POST /api/runtimes/{name}/install` | Install or update the CLI. |
| `GET /api/runtimes/{name}/install` | The install's output, outcome and diagnosis. |
| `POST /api/runtimes/{name}/install/cancel` | Stop the install. |
| `POST /api/runtimes/{name}/uninstall` | Uninstall the CLI; 409 while an unfinished ticket uses it. |
| `GET /api/accounts`, `POST /api/accounts` `{"name", "driver", "method"}` | The accounts, default sign-ins included (`default:<runtime>`); add one. |
| `GET`, `PATCH` `{"name"}`, `DELETE /api/accounts/{id}` | One account; rename it; delete it (409 while a profile uses it). |
| `GET /api/accounts/{id}/status` | Run the CLI's status command for the account. |
| `POST /api/accounts/{id}/login` | Start a sign-in. With `{"key": "..."}`, the API-key sign-in. |
| `GET /api/accounts/{id}/login` | The sign-in's output and outcome. |
| `POST /api/accounts/{id}/login/input` `{"text": "..."}` | Send a line to the sign-in. |
| `POST /api/accounts/{id}/login/cancel` | Stop the sign-in. |
| `POST /api/accounts/{id}/logout` | Sign the account out. |
| `GET /api/roles`, `POST /api/roles` | The roles; add one. |
| `GET`, `PUT`, `DELETE /api/roles/{id}` | One role; replace it; delete it (409 while a profile uses it, refused for a built-in role). |
| `PUT /api/roles/{id}/resources` `{"resources": [...]}` | The resources the role links. |
| `GET /api/resources?kind=skill`, `POST /api/resources` | The resources, of one kind or all (`skill`, `instructions`, `playbook`, `knowledge`); add one. |
| `GET`, `PUT`, `DELETE /api/resources/{id}` | One resource; save it (a change of content is a new version); delete it (409 while linked). |
| `GET /api/resources/{id}/versions` | Its versions, newest first. |
| `GET /api/profiles`, `POST /api/profiles` | The agent profiles; add one. |
| `GET`, `PUT`, `DELETE /api/profiles/{id}` | One profile; replace it; delete it (409 while a project or an unfinished ticket uses it). |
| `GET /api/worktrees` | Every worktree with its size, ticket and use (`active`, `blocked`, `leftover`), their total, and the disk's size and free space. |
| `POST /api/worktrees/clean` `{"blocked": false}` | Delete the left-over worktrees, and with `blocked` those of blocked tickets too; see `amaru clean`. |

```sh
curl -s -X POST -H 'X-Amaru-Action: 1' -H 'Content-Type: application/json' \
  -d '{"issue": "my-user/my-project#42"}' http://127.0.0.1:8765/api/tickets
```
