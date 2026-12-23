# Configuration architecture

Who owns each setting, where it is stored and how a change reaches the
running daemon. For the components around it, see
[architecture.md](architecture.md).

The design began as a proposal, "Configuration Architecture Review &
Installation Wizard Proposal", and is implemented. The proposal and the
state of the code before it are in the history of this file; this page
describes the code as it is.

## Layers

| Layer | Needed for | Settings |
| --- | --- | --- |
| Start the daemon | Open the database, bind the port | The config path, `state_dir`, `web.*` |
| Initialize Amaru | Have something to work on | At least one ready runtime, GitHub access, at least one project |
| Operate Amaru | Run tickets | Projects, runtimes, profiles, workflows, the policy |
| Lifecycle-managed by users | Change over time | Everything in "Operate" except infrastructure |

A daemon with no projects and no runtimes starts, and the web page's setup
helps with the rest. The scheduler has nothing to run until a project and a
signed-in runtime exist.

## Where a setting lives

| Kind | Examples | Owner |
| --- | --- | --- |
| Bootstrap | `state_dir`, `web.enabled`, `web.listen`, `github_host`, the config path | The optional daemon file and the environment: `AMARU_CONFIG`, `AMARU_STATE_DIR`, `AMARU_LISTEN`, `AMARU_GITHUB_HOST`; environment over file over default |
| Gateway | `wanaku.enabled`, `wanaku.api_url`, `wanaku.mcp_url`, `wanaku.ui_port`, `wanaku.ui_url`, `wanaku.namespace` | The daemon file and the environment: `AMARU_WANAKU` (set by the container's entrypoint, `0` turns Wanaku off) `AMARU_WANAKU_UI_PORT` and `AMARU_WANAKU_UI_URL`; environment over file over default (off) |
| Infrastructure | `gh`, `guard.command`, `guard.config`, `prompts/` | The daemon file, or the image's defaults |
| Application | Projects (repository, intake, checks, review, Jira, fork), runtimes, `guard` inputs | The daemon and project files, or the store, never both for one entity |
| Operational | `poll_interval`, `max_parallel`, timeouts, retention, `guard.on_error`, fix rounds | The daemon and project files, or the policy on the web page |
| Defaults | `base_branch`, `branch_prefix`, timeouts, a runtime's install and uninstall commands | Code defaults in `src/settings.rs`; a setting overrides them, and the setup prefills `base_branch` from the repository's default branch |
| Secrets | The GitHub token, the Jira token, a runtime's secret variables, the web token | The environment or the secrets table; write only, never returned by an API |
| Agent credentials | `<state>/accounts/<id>` | The agent CLI's own files; never in the database or an API |

Roles, resources, profiles, accounts, workflows and their label mappings
are not file settings. They live in the store and are edited on the web
page. Which projects an account may run on is stored with it
(`account_projects`); a project's `own_accounts_only` is a project setting.

Without `-c` or `AMARU_CONFIG`, the daemon reads `./amaru.yaml` when it
exists and otherwise starts empty. `AMARU_STATE_DIR`, `AMARU_LISTEN` and
`AMARU_GITHUB_HOST` override the file. The container image starts with no file at all, with its
state in `/data` and the page on `0.0.0.0:8765`.

## Composition

Settings have one owner each, never a field-level merge.

- The daemon file and its project files are optional, declarative and read
  only on the web page.
- Runtimes, projects, the policy and secrets set on the page are stored in
  SQLite (migration 2: the tables `runtimes`, `projects`, `settings` and
  `secrets`).
- `Settings::compose` (`src/settings/stored.rs`) builds the effective
  settings at load: file entries first, then stored ones. A stored entry that
  clashes with a file entry is left out and reported in `sources.problems`.
  Ownership is computed (`Sources`), not stored.
- The same serde types and `Settings::validate` check input from the files
  and from the page, so there is one validator.
- Stored values are JSON, upgraded by migrations (`src/db/migrate.rs`, counted
  by `PRAGMA user_version`) in the way the stored workflow JSON is.

## Live changes

`Live` (`src/live.rs`) holds the current services snapshot behind an
`RwLock<Arc<Services>>`.

- A change from the page is validated, committed in one transaction, and
  then rebuilds the snapshot (`src/configure.rs`).
- The scheduler and every request take the current snapshot. A job keeps the
  snapshot it started with, so one turn never sees a mixed configuration.
- `SIGHUP` reads the daemon file and the stored settings again. `state_dir`
  and `web.listen` keep their values until a restart.

## Secrets

- Values are stored in plaintext in the SQLite file, which is created
  `0600`, inside the state directory. That is the same boundary as the
  agent CLIs' credential directories. There is no crypto dependency.
- The API lists names and whether each is set (`GET /api/secrets`), and sets
  or clears one (`PUT` and `DELETE /api/secrets/{name}`). No endpoint returns
  a value.
- Secrets are environment variables given to every child process
  (`process::share_env`). A variable in the daemon's own environment wins.
  Reserved names (`PATH`, `HOME`, `AMARU_*` and the like) are refused.
- The GitHub token may be stored as the secret `GH_TOKEN`. `gh auth login` on
  the host keeps working with no secret.
- A daemon listening beyond loopback without `AMARU_WEB_TOKEN` generates a
  token at its first start, keeps it in `<state>/web-token` (`0600`) and logs
  where it is (`src/web/token.rs`).

## Setup

The setup on the web page checks the machine, stores the bot's GitHub token,
installs and signs in a runtime, adds the first project and sets the
policy. Each step is a normal write to the store.

| Endpoint | Does |
| --- | --- |
| `GET /api/setup` | The setup state |
| `GET /api/setup/checks` | The `amaru doctor` checks (`src/diagnostics.rs`) |
| `POST /api/setup/complete` | Marks the setup done |
| `GET /api/setup/repo?name=` | Reads a repository to prefill a project |

The state is the key `setup` in the `settings` table: `completed_at` and
`how` (`finished`, `skipped` or `existing`). A daemon that already has
projects when it starts is marked `existing`.

Other endpoints for settings: `GET|PUT /api/settings/policy`, answering
`{effective, stored, file_keys}`; `POST /api/projects`; and
`GET|POST /api/runtimes`. `PUT /api/runtimes/{name}` without `env` or
`setup` keeps the stored ones, so the page can change a runtime's command
and extra arguments without ever seeing its variable values.

## Decisions

- **File-managed entities** are strictly read only on the web page.
- **Per-project YAML files** stay a supported format.
- **`max_parallel`** stays capped at 4 (`MAX_PARALLEL`).
- **The guard** is on by default. A guard that cannot start no longer stops
  the daemon: it warns, and tickets that need screening block as `on_error`
  says.
- **`review.*`** has no editors on the page. The project editor covers the
  repository, intake, agent and checks, and keeps every other key as stored.
- **One shared web token.** There are no user accounts or roles.

## Deferred

- Detaching a file-managed entity so the page owns it.
- `amaru config export` and `amaru config apply`.
- `GET /api/runtimes/detect`.
- Moving a runtime's `instructions` into resources.
- A `setup_version` banner for decisions a new release adds.
- Folding the `agent_choices` project scope into stored projects.
- Retiring the per-project `review.self` in favour of workflows.
