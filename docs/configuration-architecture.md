# Amaru Light — Configuration Architecture Review & Installation Wizard Proposal

> Investigation and proposal. Implemented on branch `feat/configuration-wizard`; see §12 for the
> decisions taken and how the implementation differs from the proposal.
> Legend: **[C]** confirmed in code · **[R]** recommendation · **[A]** assumption.
---

## 1. Executive summary

**Today.** Amaru reads two kinds of YAML: one daemon file (`amaru.yaml`, `-c/--config`, default
`./amaru.yaml`) and one file per project listed under `projects:`. `Settings::load`
(`src/settings.rs:779`) parses them once into an immutable `Arc<Settings>` (`src/app.rs:21-45`).
Nothing reloads them and nothing writes them [C]. The web UI shows both files **read-only** with
"edit the file and restart" (`web/src/features/settings/daemon-settings.tsx`,
`features/projects/project-settings-tab.tsx`) [C].

Meanwhile the SQLite store already owns a large and growing share of *application* config, all
editable live from the UI: roles, resources, profiles, accounts, workflows, workflow versions,
label→workflow mappings and default-agent choices (`src/db.rs:21-117`, `src/db/migrate.rs:16-88`) [C].

**Problems.**
1. Split ownership with cross-references by name: DB profiles name YAML runtimes, DB workflows and
   mappings name YAML projects, and DB `agent_choices` silently overrides YAML `project.agent`.
   Deleting a YAML entry leaves dangling DB rows (some invisible, some failing at run time) [C].
2. Every project/runtime/policy change needs a file edit **and** a daemon restart. In the shipped
   container that means rebuilding a derived image (`docs/coding-bot.md`) [C].
3. No bootstrap path: a fresh install has to copy and hand-edit two example YAMLs before the first
   start (`scripts/package.sh:31-39`, README Quick start). The container needs `state_dir: /data`
   and `web.listen: 0.0.0.0:8765` set in a mounted file [C].
4. Secrets are spread across the process env (`GH_TOKEN`, `JIRA_TOKEN` via `token_env`,
   `AMARU_WEB_TOKEN`), plaintext YAML (`agents.*.env` values) and CLI-owned account dirs [C].
5. Bug: `account_dir` is given the *raw* `daemon.state_dir` (`src/lifecycle/resolve.rs:108`,
   `src/web/accounts.rs:229`), while the DB and worktrees use `base_dir.join(state_dir)`
   (`settings.rs:796`). With the default relative `data`, account dirs land relative to the CWD [C].

**Recommendation (Option C, §9).** Make the store the single owner of application and operational
config. Shrink the daemon file to an optional bootstrap file (state dir, listen address, web on/off,
plus infra paths). Keep YAML as a first-class, **declarative, file-managed** source for IaC:
every entity records its provenance (`file` | `ui`), and file-managed entities are read-only in the
UI. One owner per entity, never a merge. Add a write-only secrets store, a live settings handle,
an installation-state model and a setup wizard that drives existing APIs (runtimes install,
accounts sign-in, workflows).

---

## 2. Current architecture

```
           amaru -c amaru.yaml serve                 (src/bin/amaru.rs:29,143)
                     │
   ┌─────────────────▼───────────────────┐
   │ Settings::load  (settings.rs:779)   │  daemon YAML + projects/*.yaml
   │  serde deny_unknown_fields+validate │  ── hard fail on any error
   └─────────────────┬───────────────────┘
                     │ Arc<Settings> (immutable, process lifetime)
   services() app.rs:20 ──► GitHub(gh) · Trackers(jira/tickets_from per project, built once)
                        ──► Store::open(base_dir/state_dir/amaru.db)  + seed roles/workflows
                        ──► Workspace(state/repos) · Prompts(base_dir/prompts)
   serve: prepare_guard (download; hard fail) → web (if enabled; listen) →
          setup::prepare (agent setup steps; soft fail) → Scheduler::run(poll_interval)

  Web UI ──HTTP /api (AMARU_WEB_TOKEN bearer + x-amaru-action)──► axum (src/web/*)
     reads YAML via GET /api/info (read-only, env values stripped)
     CRUD in DB: roles, resources, profiles, accounts, workflows, mappings, agent choices
     actions: runtime install/uninstall (npm), account sign-in/out (CLI processes)
```

**Loading and validation** [C]
- The path comes only from the `--config` flag. There is no env override and no reload, and SIGHUP
  is only forwarded by the PID-1 supervisor (`src/init.rs`).
- Validation (`settings.rs:830-899`):
  - `max_parallel` must be 1..=2 (hard cap `MAX_PARALLEL`).
  - `web.listen` must parse as a SocketAddr.
  - An agent may not set `model`, setup steps must be non-empty, and an `instructions` file must exist.
  - A project needs a valid `owner/name` repo, a defined agent, a reviewer for `other_agent`, and a
    valid Jira key/URL. Non-Jira projects need `intake.labels` or `intake.assignee`.
- `agents:` and `projects:` are required keys, but both may be empty. So a near-empty file already
  starts a daemon [C].
- `doctor` (`amaru.rs:394-424`) checks git, `gh auth status`, each agent's version and sign-in,
  Jira and the guard. It is CLI-only and is not exposed to the UI [C].

**Persistence** [C]
- SQLite at `<state>/amaru.db`. The base `SCHEMA` uses `CREATE TABLE IF NOT EXISTS`; migrations are
  counted by `PRAGMA user_version` (currently 1).
- There is no key/value settings table. Built-in roles and workflows are seeded at open.
- DB data survives restarts and upgrades; YAML is the operator's responsibility.

**Readiness** [C]
- Per agent only (`login::Readiness`, `src/login.rs:226`), surfaced as `waiting` in `/api/info`.
- `/api/health` returns `{ok, version}`. There is no install or setup state.

**Environment** [C]
- Read by amaru:
  - `AMARU_WEB_TOKEN`
  - the Jira `token_env` (default `JIRA_TOKEN`)
  - `HOME`, `PATH` and `NPM_CONFIG_PREFIX` for installs
  - `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `OPENCODE_CONFIG_DIR` for instructions
  - `AMARU_RIPWIRE_SKILLS` (entrypoint only)
- Inherited by child CLIs only: `GH_TOKEN`, `ANTHROPIC_API_KEY` and `BOB_API_KEY`.

---

## 3. Configuration inventory

Abbreviations:
- **Restart**: S = read once at startup (restart needed); U = read on each use from the Arc (still
  needs a restart today, because the Arc never changes, but would apply live with a live handle).
- **UI**: RO = shown read-only in the UI; — = not shown.
- **Cat**: the category from §4.

### 3.1 Daemon file (`DaemonSettings`)

| Key | Purpose | Default | Consumers | UI | Restart | Cat | Rec. |
|---|---|---|---|---|---|---|---|
| `state_dir` | DB, mirrors, worktrees, accounts | `data` (relative to file) | `app.rs:22`, `worktree.rs:54`, `resolve.rs:108`*, `accounts.rs:229`* | RO | S | A | **Keep**; env `AMARU_STATE_DIR`; fix * bug |
| `web.enabled` | start HTTP UI/API | `true` | `amaru.rs:198` | RO | S | A | **Keep** |
| `web.listen` | bind address | `127.0.0.1:8765` | `web/mod.rs:72` | RO | S | A | **Keep**; env `AMARU_LISTEN`; image default `0.0.0.0:8765` |
| `gh` | path to GitHub CLI | `gh` | `app.rs:23` (`GitHub::new`), doctor | RO | S | B | **Keep** (infra; rarely set) |
| `poll_interval` | scheduler tick | `60s` | `scheduler.rs:98` (start of `run`) | RO | S | D | **Move** to DB, live |
| `max_parallel` | concurrent tickets (1–2) | `2` | `scheduler.rs:85`, `scheduler/run.rs:89` | RO | U | D | **Move** to DB, live |
| `bot_login` | bot identity for review filtering | none | `lifecycle/review.rs:90`, `scheduler/maintain.rs:84` | RO | U | E | **Derive** from `gh api user`; DB override |
| `projects[]` | paths of project files | required | `Settings::load` | RO | S | C | **Move**: DB `projects`; file list stays as *file-managed* source |
| `agents.<name>` | runtime definitions (map) | required | resolve, drivers, setup, install, web runtimes/accounts/profiles | RO | U/S | C | **Move**: DB `runtimes`; file-managed allowed; auto-detect |
| `guard.enabled` | prompt-injection guard on/off | `true` | `guard.rs:69`, `screen.rs:30,39,109`, `amaru.rs:182` | RO | U (download S) | D | **Move** to DB (security policy; audit event) |
| `guard.inputs` | which texts are screened | `[issue, review]` | `settings.rs:374` → `screen.rs` | RO | U | C | **Move** to DB |
| `guard.on_error` | block/allow on guard failure | `block` | `screen.rs:79` | RO | U | D | **Move** to DB |
| `guard.timeout` | check/download limit | `15m` | `guard.rs:60-62` | RO | U | D | **Move** to DB |
| `guard.command` | guard executable | `amaru-guard` | `guard.rs:60`, doctor | RO | U | B | **Keep** in file |
| `guard.config` | guard's own YAML (model, cache dir…) | none | `guard.rs:61` | RO | U | B | **Keep** in file |

### 3.2 Runtime (`agents.<name>`, `AgentSettings`)

| Key | Purpose | Default | Consumers | Cat | Rec. |
|---|---|---|---|---|---|
| `driver` | output parser / CLI family | required | `agent/mod.rs:101`, `resolve.rs`, `agents.rs:420`, `setup.rs:115` | C | Move (DB runtime row) |
| `command` | executable | required | `agent/mod.rs:120`, `install.rs:41`, doctor | E | **Derive** from driver (`claude`, `codex`, `bob`, `opencode`); overridable |
| `args` | extra CLI args (permission mode) | `[]` | `agent/{claude,codex,bob}.rs` | C | Move; wizard proposes the documented unattended flag per driver |
| `model` | — | must be unset | rejected by `validate_agent` | — | **Remove** (already lives on profiles) |
| `env` | extra env for agent process | `{}` | `agent/mod.rs:118`, `install.rs`, `setup.rs` | C+F | Move. Values that are secrets go to the secrets store; the rest stay plain |
| `login`, `login_with_key`, `login_status`, `logout` | sign-in commands | per-driver | `login.rs:119`, `web/accounts.rs` | E | **Keep as code defaults**; expose only as an advanced override |
| `install`, `uninstall` | npm install commands | per-driver | `install.rs`, `web/runtimes.rs:194,224` | E | Code defaults; advanced override |
| `setup[][]` | commands run at every start (plugins) | `[]` | `setup.rs:59` (S), `install.rs:54` | D | Move; run on change + on start |
| `instructions` | file copied into the CLI's global instructions | none | `setup.rs:45`, `install.rs:54` | C | **Move** to DB `resources` (kind `instructions`), which already exist and are versioned |

### 3.3 Project file (`ProjectSettings`) — all read on each use via `Job.project` except where noted

| Key | Purpose | Default | Consumers | UI | Cat | Rec. |
|---|---|---|---|---|---|---|
| `repo` | `owner/name`; identity key | required | everywhere; `Job::new` (`lifecycle/mod.rs:173`) | RO | C | Move (DB primary key) |
| `base_branch` | target branch | `main` | `lifecycle/steps.rs:80,445` | RO | E | **Derive** default from `gh repo view` when adding |
| `fork` | push to fork, PR upstream | none | `lifecycle/mod.rs:211`, `steps.rs:435` | RO | C | Move |
| `branch_prefix` | branch naming | `amaru/` | `steps.rs:72` | RO | C | Move |
| `jira.url`, `jira.project`, `jira.user`, `jira.jql`, `jira.comment` | Jira ticket source | — | `app.rs:28` (tracker built at **S**), `forge/jira.rs` | RO | C | Move; tracker rebuilt on change |
| `jira.token_env` | env var name holding the token | `JIRA_TOKEN` | `forge/jira.rs:248` | RO (`jira_token_set`) | F | **Replace** with a secret ref (env still accepted) |
| `tickets_from` | take tickets from another repo | none | `app.rs:32` (**S**), `tests_for()` → many | RO | C | Move; tracker rebuilt on change |
| `intake.labels`, `intake.assignee`, `intake.skip_labels`, `intake.priority_labels`, `intake.analyze_label` | which issues to claim | `[]`, none, `[amaru:hold, needs-human]`, `[]`, none | `scheduler/intake.rs`, `steps.rs:46` | RO | C | Move; `assignee` defaults to the derived `bot_login` |
| `agent` | default agent/runtime | required | `lifecycle/mod.rs:69,82` (fallback) | RO + **editable override** via `agent_choices` | C | **Merge into one owner**: DB project row's `default_agent` (profile or runtime). Retire the `agent_choices` `project:` scope |
| `step_timeout` | agent turn limit | `45m` | `lifecycle/turn.rs:76,256,275` | RO | D | Move |
| `idle_timeout` | stop a silent turn | `30m` | `turn.rs:77,283` | RO | D | Move |
| `checks[]` (`name`, `run`, `timeout` 30m, `remote`) | verification commands | `[]` | `steps.rs:206-302` | RO | C | Move (affects code execution → audit) |
| `max_fix_rounds` | check-fix loops | `3` | `steps.rs:173`, `opinion.rs` | RO | D | Move |
| `review.self`, `review.reviewer_agent` | self-review mode | `off`, none | `steps.rs:163,342`, `graph/system.rs:64` | RO | C | Move. Long term superseded by workflows (review step) |
| `review.respond`, `review.reviewers`, `review.max_rounds` (5), `review.fix_ci` (true), `review.reaction` (thumbs_up) | PR feedback handling | see code | `lifecycle/review.rs`, `maintain.rs:80` | RO | C | Move |
| `workspace.keep_blocked` | worktree retention | `7d` | `scheduler/maintain.rs:175` | RO | D | Move |

### 3.4 Outside the YAML

| Item | Where today | Cat | Rec. |
|---|---|---|---|
| `--config` path | CLI flag only | A | Keep; add `AMARU_CONFIG`; a missing file is OK (defaults) |
| `AMARU_WEB_TOKEN` | env | F/A | Keep env; if unset → generate and persist a token in `<state>/` on first start (see §6 security) |
| `GH_TOKEN` | env, read by `gh` | F | Accept env (wins) **or** stored secret injected into the `gh` child env |
| Jira token | env named by `token_env` | F | Secret store; env fallback |
| Agent credentials | `<state>/accounts/<id>` (CLI-owned files) | F | Unchanged; already isolated, never in DB/API [C] |
| `prompts/` overrides | `base_dir/prompts` | B | Keep file-based (operator customisation) |
| Guard model and cache | guard's own YAML | B | Keep |
| `AMARU_RIPWIRE_SKILLS` | entrypoint env | B | Keep |

---

## 4. Classification rationale

- **A. Bootstrap** — `state_dir`, `web.enabled`, `web.listen`, config path. These are needed before
  the store can open or the UI can be reached, so they cannot live in the store.
- **B. Infrastructure** — `gh`, `guard.command`, `guard.config`, `prompts/`, entrypoint env,
  container volumes. They describe the host or image, not Amaru's behaviour. A wizard user never
  needs them; image defaults cover them.
- **C. Application** — projects (repo, intake, checks, review, Jira, fork), runtimes, guard inputs.
  These describe *what Amaru does*. Users change them over the installation's life. The DB already
  owns the neighbouring entities (profiles, workflows), so they belong there too.
- **D. Operational** — `poll_interval`, `max_parallel`, timeouts, retention, `guard.on_error`, fix
  rounds. Runtime knobs: editable, but with validation and audit, and some need component nudges
  (scheduler tick).
- **E. Derived** — `bot_login` (`gh api user`), `base_branch` (repo default branch), `command` and
  `login/install/…` (driver defaults), `intake.assignee` (bot). Users should only see these as
  overrides.
- **F. Secrets** — GitHub token, Jira token, runtime env secrets, web token, agent credentials.
  Write-only, never returned by any API.

---

## 5. Architectural problems found

| # | Problem | Evidence | Severity |
|---|---|---|---|
| P1 | Two sources for a project's default agent; the DB silently wins, and the UI shows the YAML value as "settings" | `lifecycle/mod.rs:63-85`, `agent_choices` | Medium |
| P2 | Dangling cross-store references: profiles → YAML runtime; workflows/mappings → YAML repo; published graphs → agent keys | `profiles.rs:48-59`, `workflows.rs:88-94,182`, `resolve.rs:84-131` | Medium |
| P3 | Everything needs a restart; container users must rebuild the image | `Arc<Settings>`, `docs/coding-bot.md` | High (UX) |
| P4 | Startup-built state can't follow changes: trackers per project (`app.rs:27-36`), `GitHub(gh)`, scheduler `poll_interval` | `app.rs`, `scheduler.rs:98` | Blocks live config |
| P5 | No bootstrap: a fresh install requires two hand-written files; the container requires a mounted file with non-default `state_dir`/`listen` | `Containerfile`, `package.sh` | High (UX) |
| P6 | `account_dir` uses the unresolved `state_dir` | `resolve.rs:108`, `accounts.rs:229` | Bug |
| P7 | Secrets in plaintext YAML (`agents.*.env`) and scattered env vars; no UI to set them | `settings.rs:128`, `api.rs:171-181` | Medium |
| P8 | Validation couples unrelated failures: one bad project file or missing `instructions` file prevents the whole daemon (and UI) from starting | `settings.rs:830-899` | Medium — a UI can't help fix what prevents the UI from starting |
| P9 | Guard model download failure is a hard startup failure (UI unreachable) | `amaru.rs:181-196` | Medium |
| P10 | `doctor` checks exist but are CLI-only | `amaru.rs:394-424` | Low (reuse opportunity) |
| P11 | Base `SCHEMA` is unversioned (`IF NOT EXISTS`) beside `user_version` migrations | `db.rs:213`, `migrate.rs` | Low |
| P12 | Legacy per-project review/self-review config overlaps the workflow engine (review steps) | `ReviewSettings` vs `src/lifecycle/graph` | Low (future cleanup) |

**The four layers the brief asks to separate:**

| Layer | Needed for | Settings |
|---|---|---|
| Start the daemon | open DB, bind port | config path, `state_dir`, `web.*` |
| Initialize Amaru | have something to work on | ≥1 ready runtime, GitHub access, ≥1 project |
| Operate Amaru | run tickets | projects, runtimes, profiles, workflows, policies |
| Lifecycle-managed by users | change over time | everything in "Operate" except infra |

Today the first two are conflated: missing project config prevents the daemon from starting at
all.

---

## 6. Proposed target architecture

```
 ┌───────────── Bootstrap (file/env, optional) ─────────────┐
 │ amaru.yaml (or none) + env AMARU_CONFIG / AMARU_STATE_DIR │
 │ / AMARU_LISTEN / AMARU_WEB_TOKEN ; infra: gh, guard.*,    │
 │ prompts/   → validated before the store opens             │
 └──────────────────────────┬───────────────────────────────┘
                            ▼
 ┌──────────── Store (SQLite, single owner of config) ──────────────┐
 │ projects(repo, settings JSON, source, version)                   │
 │ runtimes(name, settings JSON, source)                            │
 │ settings(key, value JSON, source)  ← daemon policy (poll, ...)   │
 │ secrets(name, value, set_at)  ← write-only, values never read    │
 │ install_state(singleton)                                         │
 │ existing: roles, resources, profiles, accounts, workflows, …     │
 └──────────────────────────┬───────────────────────────────────────┘
            declarative sync│(start + `amaru config apply`)
   file-managed entities ───┘   source='file' → UI read-only
                            ▼
 ┌──────────── Runtime: ConfigHandle ────────────────┐
 │ tokio::sync::watch<Arc<Settings>> (no new deps)   │
 │ write = validate → tx commit → rebuild snapshot   │
 │ → send → subscribers (scheduler, trackers, guard) │
 └────────────────────────────────────────────────────┘
```

### 6.1 Bootstrap configuration
- The file becomes **optional**. If it is absent, defaults apply (`state_dir` defaults to
  `$XDG_DATA_HOME/amaru` or `/data` in the image).
- Env overrides take precedence over the file for the bootstrap keys only.
- The image sets `AMARU_STATE_DIR=/data` and `AMARU_LISTEN=0.0.0.0:8765`. A container then runs
  with **zero files**: `podman run -v amaru:/data -p 8765:8765 ghcr.io/amaru-oss/amaru-light`.

### 6.2 Persistent application configuration
- Reuse the existing serde types as the schema:
  - `ProjectSettings` already derives `Serialize + Deserialize` and is stored as JSON per project.
  - `AgentSettings` needs `Serialize` added.
  - This keeps `deny_unknown_fields`, defaults and `Settings::validate` as **the one validator**
    for both file and UI input.
- Store JSON with a `schema` integer, so stored rows can be upgraded in a `migrate.rs` migration the
  same way the stored workflow JSON already is.
- `Settings` (in-memory) is assembled from bootstrap + store. Consumers keep their current API
  (`settings.project(repo)`, `settings.agent(name)`), which minimises churn.

### 6.3 Runtime configuration
- Replace `Services.settings: Arc<Settings>` with a `ConfigHandle` (`watch::Receiver<Arc<Settings>>`
  plus a writer).
  - Per-use readers keep calling `svc.settings()`, which returns the current snapshot.
  - A `Job` pins its snapshot at creation, so one turn never sees a mixed config.
- Startup-built components subscribe to it:
  - scheduler: tick interval and `max_parallel`
  - `Trackers`: rebuilt when a project's Jira or `tickets_from` changes
  - guard: re-download if the guard is enabled later
- An update is: validate the whole candidate `Settings`, then commit one DB transaction, then
  publish. The update is atomic: either all of it applies or none does.
- **Restart still required**: the bootstrap keys (`state_dir`, `web.*`) and `gh`. The UI labels
  these.

### 6.4 Installation state
- A singleton row `install_state(phase, setup_version, completed_at, updated_at)`. `phase` is one
  of `fresh` | `in_progress` | `complete`.
- **Readiness** is *computed*, not stored: `GET /api/setup/status` returns these checks:
  - store writable
  - git present
  - GitHub auth ok and bot login
  - ≥1 runtime installed and signed in (reuse `login::readiness`)
  - ≥1 project valid
  - guard ready or explicitly off
  - pending migrations
- "Needs attention" is any failing check after `complete`. No extra states are needed.
- The checks are lifted from `doctor` (`amaru.rs:394-424`) into a shared `diagnostics` module used
  by both the CLI and the API.

### 6.5 Secrets
- A `secrets` table holds values plus a `<state>/secret.key`.
  - [R] Encrypt values only if the user wants it (open question Q1). Otherwise store plaintext in a
    0600 DB under a 0700 `state_dir`, the same trust boundary as the account dirs that already hold
    CLI credentials.
- API: `PUT /api/secrets/{name}` (set), `DELETE` (clear), `GET /api/secrets` → `[{name, set, set_at}]`.
  No endpoint returns a value.
- References:
  - runtime env values may be `secret:NAME`
  - Jira uses `token: secret:jira-acme`
  - the GitHub token is the secret `github` and is injected as `GH_TOKEN` into `gh` children
- Precedence: a real process env var wins over a stored secret, so IaC keeps control.
- Never logged; every change is recorded as an event.

### 6.6 Precedence and ownership (single source of truth)
1. **Bootstrap keys**: env > file > default.
2. **Entities (project, runtime, setting key)**: exactly **one owner**, recorded in `source`.
   - `file`: the entity is declared in YAML. It is applied to the store at start and on
     `amaru config apply`, and is **read-only in the UI** with a "managed by amaru.yaml" badge.
   - `ui`: created or edited in the UI. The file doesn't mention it.
   - If an entity is removed from the file while it is `source=file`, it is **disabled, not deleted**,
     and flagged for attention. This avoids silently orphaning workflows and profiles (fixes P2).
   - "Detach" turns a `file` entity into a `ui` entity: the UI asks for confirmation, and the
     operator then removes it from the YAML.
3. Never field-level merging between file and DB.

---

## 7. Installation & configuration wizard

Adapted to Amaru's actual capabilities:
- The store is local SQLite and needs no setup, so there is no "storage" step beyond showing the
  path and checking it is writable.
- No database server, no worker or executor fleet (`max_parallel` ≤ 2).

| Step | What it does | Backend (reuse) |
|---|---|---|
| 1. Welcome & check | fresh vs resume; store path writable; git, gh, guard present; version | new `GET /api/setup/status` (doctor logic) |
| 2. GitHub access | paste token (or "using `GH_TOKEN` from env"); validate; show derived bot login | secrets API; `gh auth status`, `gh api user` |
| 3. Agent runtime | detect installed CLIs; install one; sign in an account | **existing** `/api/runtimes/*/install`, `/api/accounts/*/login`; new `POST /api/runtimes` |
| 4. First project | repo picker (repos the token can see); base branch auto; intake labels / assignee (default bot); checks (optional, "e.g. `make check`") | new `POST /api/projects` (validated by `Settings::validate`); `gh repo view` |
| 5. Policies (optional, collapsed) | guard on/off and inputs; parallel 1/2; poll interval; review behaviour; default workflow mapping | settings API; existing workflows mapping |
| 6. Review & finish | summary and live checks; `phase=complete`; redirect to project | `POST /api/setup/complete` |

**Behaviour**
- **Not mandatory.**
  - The UI redirects to `/setup` only while `phase != complete` **and** no project is configured.
  - A headless install (file-managed projects present) marks itself `complete` automatically at
    start.
  - The "Skip" option is always visible.
- **Incomplete install.** The scheduler simply has nothing to run without a project and a ready
  runtime. This is already the case today (agents waiting for sign-in, `scheduler/sign_in.rs`).
  No extra gate is needed.
- **Interruption and resume.** Each step persists immediately (it is a normal entity write).
  Resume = recompute the status and open the first failing step. There is no wizard-scoped draft
  state.
- **Validation failure.** Inline errors from `Settings::validate` messages; nothing is committed.
- **Concurrency.**
  - Single daemon process. Writes are serialized in SQLite transactions.
  - `POST /api/setup/complete` is idempotent (`UPDATE … WHERE phase != 'complete'`).
  - Two browsers can't corrupt state; the worst case is last-write-wins on the same entity, as
    for roles today. [R] Add a `version` column for optimistic concurrency on projects and runtimes.
- **Security on first start (critical).**
  - A fresh daemon listening on `0.0.0.0` without `AMARU_WEB_TOKEN` must not expose an
    unauthenticated setup that accepts a GitHub token and runs `npm install`.
  - [R] When no token is configured and the bind is non-loopback, generate a one-time setup token,
    print it to the log (as Jupyter does), and require it. Store a persistent API token in
    `<state>/web-token` (0600).
- **Upgrades.**
  - Store migrations run at open, as today.
  - If a new release adds a required decision, bump `setup_version`. The UI then shows a
    "Review new settings" banner (not a blocking wizard).
- **Non-interactive installs.**
  - YAML + env remain fully supported (file-managed).
  - `amaru config apply -c file` and `amaru config export` (DB → YAML) let IaC users round-trip.
  - `amaru setup --check` (doctor) exits non-zero when not ready, for k8s readiness probes.
  - `/api/health` gains `ready: bool`.

**New API surface** (all under the existing token and `x-amaru-action` guard):
- `GET /api/setup/status`
- `POST /api/setup/complete`
- `GET|POST /api/projects`, `GET|PUT|DELETE /api/projects/{owner}/{name}`, `POST /api/projects/{…}/detach`
- `POST|PUT|DELETE /api/runtimes[/{name}]`, `GET /api/runtimes/detect`
- `GET|PUT /api/settings` (daemon policy)
- `GET /api/secrets`, `PUT|DELETE /api/secrets/{name}`

---

## 8. Configuration lifecycle

| Stage | Mechanism |
|---|---|
| Initialize | bootstrap defaults/env → store opens → migrations → seed built-ins → apply file-managed entities → compute readiness |
| Validate | one path: build the candidate `Settings` → `Settings::validate` (per entity, so one bad entity no longer blocks the daemon — it is disabled and flagged, fixing P8) |
| Persist | single SQLite transaction per change; event row (who, what, which keys; never secret values) |
| Load | at start, plus a snapshot republished on every committed change |
| Update | API → validate → commit → `watch` publish → subscribers rebuild (scheduler tick, trackers, guard) |
| Migrate | `migrate.rs` migrations upgrade stored JSON (`schema` field). File YAML stays parsed by the current structs; deprecated keys get a **warning plus an ignore window of one release**, then an error (replacing the immediate hard failure that `deny_unknown_fields` causes for *removed* keys only) |

---

## 9. Trade-off analysis

| | A: Minimal YAML + Dashboard config | B: Fully generated (env bootstrap, everything else internal) | **C (recommended): A + declarative file-managed provenance** |
|---|---|---|---|
| Simplicity | high | highest for users; lowest for IaC | medium-high |
| Ops / IaC | weak: YAML projects become a one-time import, and IaC loses control | weak: config must be scripted through the API | **strong**: the same YAML keeps working, now live via `config apply` |
| DX | good | tests must seed the DB | good: example YAMLs still load in tests (`settings.rs:1070`) |
| UX | good | best | good: the wizard plus read-only badges for managed items |
| Deployment | ok | good | good: zero-file container *or* GitOps |
| Security | same | same | same plus an explicit ownership audit |
| Testability | ok | API-only | `Settings::validate` stays the one validator; provenance logic is small and testable |
| Upgrade | requires a one-shot import of every existing install | same, harder | **no forced import**: existing files keep working unchanged; per-entity "detach" when ready |
| Maintainability | 2 paths over time | 1 path | 1 store, 1 validator, a thin sync layer |

**Why C.** Amaru's operators today are file-first (packaging, coding-bot image), and the DB already
owns half the config. C removes the restart and edit pain without breaking a single existing
install, and without introducing competing sources (ownership is per entity, never merged). It
needs no new dependency: `tokio::sync::watch`, serde, SQLite and the existing structs are enough.

---

## 10. Implementation roadmap

Each phase ships independently and leaves the product working.

**Phase 0 — Fixes and groundwork**
- Scope:
  - resolve `account_dir` against `Settings::state_dir()` (P6)
  - extract doctor checks into a `diagnostics` module
  - `GET /api/setup/status` (read-only)
  - `ready` in `/api/health`
- Files: `lifecycle/resolve.rs`, `web/accounts.rs`, `bin/amaru.rs`, `web/api.rs`.
- Risks: existing installs launched from another CWD have account dirs in the "wrong" place.
  Detect the old path and move it, or warn.
- Acceptance: account dirs are created under the DB's state dir; the status endpoint lists the
  doctor checks; tests cover a relative `state_dir`.

**Phase 1 — Optional bootstrap**
- Scope:
  - missing config file → defaults
  - env `AMARU_CONFIG`, `AMARU_STATE_DIR`, `AMARU_LISTEN`
  - image defaults
  - guard download failure degrades (guard "not ready", tickets that need screening wait) instead
    of aborting
  - first-start web token (generated, logged once, stored 0600)
- Files: `settings.rs`, `bin/amaru.rs`, `web/mod.rs`, `Containerfile`, `packaging/*`.
- Dependencies: P0.
- Risks: changing the guard from hard fail to degraded must keep "no unchecked text reaches the
  agent" (`on_error: block` semantics).
- Acceptance: `podman run -v x:/data -p 8765:8765 image` starts and the UI is reachable with the
  token; the example YAML still loads.

**Phase 2 — Live settings handle**
- Scope: `ConfigHandle` (`watch`); `Services::settings()`; scheduler, trackers and guard subscribe.
  No user-visible change yet. A file change still needs a restart; an internal reload is triggered
  from tests.
- Files: `app.rs`, `lifecycle/mod.rs` (`Job` pins its snapshot), `scheduler.rs`, `forge/*`.
- Risk: a ticket observing a config change mid-turn (mitigated by the pinned snapshot).
- Acceptance: a test swaps the settings and the scheduler and trackers pick them up without a restart.

**Phase 3 — Projects in the store**
- Scope:
  - migration 2: a `projects` table (`repo` PK, JSON, `source`, `version`, `disabled`)
  - file-managed sync at start
  - the CRUD API
  - an editable Project Settings tab (Pencil design first)
  - fold `agent_choices` `project:` into `projects.default_agent`
  - disable instead of orphaning (P1, P2)
- Files: `db/migrate.rs`, new `db/projects.rs`, `web/projects.rs`, `features/projects/*`.
- Dependencies: P2.
- Risks: data migration of `agent_choices`; keeping intake validation.
- Acceptance: add, edit and remove a project in the UI without a restart; a file-declared project
  shows as read-only; removing it from the file disables it and keeps its workflows.

**Phase 4 — Runtimes in the store**
- Scope:
  - a `runtimes` table plus provenance
  - `GET /api/runtimes/detect` (PATH probe)
  - an "Add runtime" button on the Runtimes page
  - `instructions` → resources
  - setup steps re-run on change
- Files: `settings.rs` (`Serialize` for `AgentSettings`), `web/runtimes.rs`, `setup.rs`,
  `features/agents/runtimes-*`.
- Dependencies: P2.
- Acceptance: a fresh install adds a Claude runtime from the UI, installs it, signs in and runs a
  ticket.

**Phase 5 — Daemon policy settings and secrets**
- Scope:
  - a `settings` key/value table (poll, parallel, bot_login override, guard policy, timeouts)
  - a `secrets` table and API
  - `secret:` refs in runtime env and Jira
  - `GH_TOKEN` injection
  - audit events
- Dependencies: P2.
- Risks: secrets at rest (Q1); env precedence must be documented.
- Acceptance: no API response contains a secret value (test); env beats a stored secret (test);
  changing the poll interval applies on the next tick.

**Phase 6 — Wizard**
- Scope:
  - `install_state`
  - a `/setup` route with the 6 steps (Pencil design first, sections per memory)
  - redirect rule and Skip
  - `setup_version` banner
- Dependencies: P1, P3, P4, P5.
- Acceptance: from an empty volume to a first claimed ticket without touching a file; interrupting
  at any step and reloading resumes; headless installs never see the wizard.

**Phase 7 — IaC round-trip and deprecation**
- Scope: `amaru config apply|export`; deprecation warnings for keys that moved; docs
  (`architecture.md`, README, INSTALL, examples showing the minimal bootstrap); later, retire
  `review.self` in favour of workflows (P12).
- Acceptance: export → apply on a new state dir reproduces the config; old full YAML installs
  upgrade with zero edits.

---

## 11. Open questions

1. **Secrets at rest**: plaintext in a 0600 DB (the same boundary as CLI credential dirs), or
   encrypted with a key file (adds a crypto dependency, and protects only against DB-file leaks)?
2. **GitHub token**: is storing it in Amaru acceptable, or must it remain env/`gh auth`-only?
   (The `gh` keyring may already hold it in some setups.)
3. **Auth model**: one shared API token today. Does the wizard era need user accounts or roles
   (who may edit checks, which execute code)? This affects the audit design.
4. **File-managed entities**: strictly read-only in the UI (recommended), or allow UI overrides
   that the next `apply` reverts?
5. **Long-term YAML**: keep per-project YAML files forever as a supported format, or converge on a
   single `amaru config export` format?
6. **`max_parallel` cap of 2**: still a product limit, or should the wizard expose more?
7. **Guard default in the wizard**: keep on by default (300 MB download) or ask?
8. **Legacy `review.*` vs workflows**: is the fixed state machine planned for removal? If so, skip
   migrating `review.*` into UI editors.

---

## 12. Decisions and implementation status

The open questions were decided as follows.

1. **Secrets at rest**: plaintext in the SQLite file, which is created `0600`. No crypto
   dependency; the boundary is the state directory, as for the CLI credential directories.
2. **GitHub token**: may be stored, as the secret `GH_TOKEN`. A `GH_TOKEN` in the daemon's own
   environment wins, and `gh auth login` on the host keeps working without any secret.
3. **Auth model**: unchanged, one shared web token. A daemon listening beyond loopback without
   `AMARU_WEB_TOKEN` generates one at its first start, keeps it in `<state>/web-token` (`0600`)
   and logs where it is.
4. **File-managed entities**: strictly read only on the web page. "Detach" is deferred.
5. **Long-term YAML**: per-project files stay supported. `amaru config export|apply` is deferred.
6. **`max_parallel`**: stays capped at 2.
7. **Guard default**: on. A guard that cannot start no longer stops the daemon: it warns, and
   tickets that need screening block as `on_error` says.
8. **`review.*`**: not given editors; the project editor covers repository, intake, agent and
   checks, and keeps every other key as stored.

How the implementation differs from §6–§10:

| Proposal | Implemented |
| --- | --- |
| `watch` channel (`ConfigHandle`) | `Live` (`src/live.rs`): an `RwLock<Arc<Services>>` snapshot. The scheduler and every request take the current one; a job keeps the snapshot it started with. |
| Sync file entities into the store with a `source` column | No sync. Settings are composed at load: file entries first, then stored ones (`Settings::compose`). A stored entry that clashes with the file is left out and reported in `sources.problems`. Ownership is computed (`Sources`), not stored. |
| `install_state` table | Key `setup` in the `settings` table: `completed_at` and `how` (`finished`, `skipped` or `existing`). |
| `secret:NAME` references | Secrets are environment variables given to every child process (`process::share_env`); the daemon's environment wins. Reserved names (`PATH`, `HOME`, `AMARU_*`…) are refused. |
| `GET /api/setup/status` | `GET /api/setup`, `GET /api/setup/checks` (the `doctor` checks, from `src/diagnostics.rs`), `POST /api/setup/complete`, `GET /api/setup/repo?name=`. |
| `GET|PUT /api/settings` | `GET|PUT /api/settings/policy`, answering `{effective, stored, file_keys}`. |
| Runtime edits replace the whole runtime | `PUT /api/runtimes/{name}` without `env` or `setup` keeps the stored ones, so the page can change a runtime's command and extra arguments without ever seeing its variable values. The runtime card edits the arguments in place. |
| Reload from the file only at restart | `SIGHUP` reads the daemon file and the stored settings again; `state_dir` and `web.listen` keep their values until a restart. |

Migration 2 adds the tables `runtimes`, `projects`, `settings` and `secrets`. The daemon file is
optional: without `-c`/`AMARU_CONFIG` the daemon reads `./amaru.yaml` when it exists, else starts
empty; `AMARU_STATE_DIR` and `AMARU_LISTEN` override the file. The container image starts with no
file at all (state in `/data`, listening on `0.0.0.0:8765`).

Deferred: detaching file entities, `amaru config export|apply`, `GET /api/runtimes/detect`,
moving runtime `instructions` into resources, a `setup_version` banner, and folding the
`agent_choices` project scope into stored projects.
