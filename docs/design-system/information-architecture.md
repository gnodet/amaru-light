# Information architecture

This page maps what the web page contains, how its content is organized and
which workflows it supports. It is built from the routes
(`web/src/routes/*`), the features (`web/src/features/*`) and the API types
(`web/src/lib/api/types.ts`). Everything here is **Observed** unless tagged.

## Product areas

| Area | Route | Question it answers | Feature folder |
| --- | --- | --- | --- |
| **Tickets** (home) | `/` | What is the daemon working on, and what needs me? | `features/tickets` |
| **Ticket** | `/tickets/$id` | What happened on this ticket, and what can I do? | `features/tickets` |
| **Projects** | `/projects` | Which repositories does the daemon serve, and how? | `features/projects` |
| **Project** | `/projects/$owner/$name` (Overview, Tasks, Settings) | How is this one repository doing? | `features/projects` |
| **Agents** | `/agents` (Roles), `/agents/runtimes`, `/agents/accounts`, `/agents/resources` | Who does the work, on what, signed in as whom, with which know-how? | `features/agents` |
| **Role** | `/agents/roles/$id` | What is this role responsible for, and which profiles run it? | `features/agents` |
| **Resource** | `/agents/resources/$id` | What does this skill, playbook or knowledge base say, and who uses it? | `features/agents` |
| **Disk** | `/disk` | How much space do worktrees take, and what can go? | `features/disk` |
| **Settings** | `/settings` | Theme, token, shortcuts and the daemon file | `features/settings` |

**Inferred: functional domains.** The areas group into three domains:

- **Work:** Tickets, Ticket, Project Overview and Tasks. Daily use.
- **Configuration:** Projects, Project Settings, Settings. Mostly read-only views of the daemon and project files.
- **Infrastructure:** Agents and Disk. The resources the daemon depends on.

## Page hierarchy

```
App shell
├── Tickets                       /
│   └── Ticket                    /tickets/$id
├── Projects                      /projects
│   └── Project                   /projects/$owner/$name
│       ├── Overview              (index)
│       ├── Tasks                 /tasks
│       └── Settings              /settings
├── Agents                        /agents (layout with tabs)
│   ├── Roles                     (index)
│   │   └── Role                  /agents/roles/$id?tab= (own header; sections Overview, Instructions,
│   │                             Skills, Playbooks, Knowledge bases, Capabilities and permissions,
│   │                             Evaluation criteria, Agent profiles)
│   ├── Runtimes                  /runtimes
│   ├── Accounts                  /accounts
│   └── Resources                 /resources?kind=
│       └── Resource              /agents/resources/$id (own header, no tabs)
├── Disk                          /disk
├── Settings                      /settings
├── Claim dialog                  (from the header, palette and empty Tickets page)
├── Command palette               (Ctrl/Cmd+K)
├── Sign in (token gate)          (replaces any page on a 401)
└── Page not found                (any unknown address)
```

The project page is a child of Projects in the breadcrumbs, but not in the
router: the `projects_` prefix keeps it out of the `/projects` layout
(`web/src/routes/projects_.$owner.$name.tsx`).

## Entities

### Ticket

The central entity (`types.ts:46-83`). A ticket is one issue the daemon works on.

- **Identity:** `id`, `repo`, `number`, Jira `key`, `reference` (display form), `issue_url`.
- **Intent:** `origin` (manual, milestone, autonomous), `goal` (implement, analyze).
- **Progress:** `state`, `reason`, `blocked_from`, `blocked_at`, `fix_rounds`, `review_rounds`, `review`, `self_reviewed`, `complete`, `summary`.
- **Workspace:** `branch`, `base`, `stacked_on` (another ticket), `worktree`, `session_id`, `session_agent`, `agent`.
- **Output:** `pr_number`, `pr_url`, `branch_url`.
- **Safety:** `guard_rejected`, `guard_allowed`, `checks_skipped_by`.

**States and groups.** The daemon has 13 states (`types.ts:4-18`). The page shows
them in 5 groups (`web/src/lib/tickets.ts:13-42`):

| Group | Label | States |
| --- | --- | --- |
| `active` | In progress | QUEUED, WAITING, PREPARING, ANALYZING, IMPLEMENTING, CHECKING, SELF_REVIEW, PUBLISHING, ADDRESSING_REVIEW |
| `review` | Awaiting review | AWAITING_REVIEW |
| `blocked` | Needs you | BLOCKED |
| `done` | Finished | DONE |
| `cancelled` | Cancelled | CANCELLED |

The daemon's own state list from `/api/info` takes precedence when it is loaded;
the table above is the fallback (`tickets.ts:15-42`). WAITING always counts as in
progress (`:34-36`). The ticket filter adds a sixth value, `open`, for every group
that is not finished (`web/src/lib/ticket-search.ts:5`).

**Related records:** `TicketEvent` (timeline entries), `Guidance` (operator
messages), `CheckSkip`, `Pending` (what the agent waits on), `Feedback` (review,
line comment, comment, failed check, conflict), `ReviewRound`, `Reply`.

### Project

A repository the daemon serves (`types.ts:196-214`): `repo`, `fork`, `jira`,
`tickets_from`, `base_branch`, `agent` (default) and `configured_agent`,
`labels`, `analyze_label`, `assignee`, `checks`, `self_review`, `reviewers`,
`waiting_for_sign_in`, `jira_token_set`, and the full `ProjectSettings`.

### Agents (issue #70)

Five separate concepts, stored in the daemon's SQLite database except the
runtimes, which stay in the daemon file:

- **Role:** what an agent is responsible for: responsibilities, outcomes,
  boundaries, instructions, guidelines, principles, capabilities,
  permissions, constraints, approvals, evaluation criteria. Built-in roles
  are seeded and cannot be deleted.
- **Resource:** a skill, agent instructions, playbook or knowledge base.
  Versioned; linked to roles; reused by many.
- **Agent profile:** a role on a runtime with a model and an account, plus
  per-profile resource switches and extras (all projects or one). Its key
  is `profile:<id>`.
- **Runtime:** an agent CLI of the daemon file: install, update,
  uninstall, version, path, diagnosis.
- **Account:** a sign-in of a runtime's provider, in its own config
  directory. Each runtime also has its default sign-in.

An **agent key** is a runtime name or `profile:<id>`; projects, claims and
ticket switches take either. A ticket's session keeps the runtime, model,
account, role text and resource versions it started with: editing a role or
a resource changes new sessions only. An account a running session uses
cannot be deleted (409).

### Worktree

A git worktree on disk, with usage `active`, `blocked` or `leftover`
(`types.ts:278-288`).

### Daemon

`Info` (`types.ts:228-238`): version, poll interval, parallel tickets, state list.
`DaemonSettings` and `GuardSettings` describe the daemon file.

### Relationships

```mermaid
erDiagram
  PROJECT ||--o{ TICKET : "has"
  ROLE ||--o{ PROFILE : "is run by"
  ROLE }o--o{ RESOURCE : "links"
  PROFILE }o--o{ RESOURCE : "switches or adds"
  RUNTIME ||--o{ PROFILE : "runs"
  ACCOUNT |o--o{ PROFILE : "signs in"
  RUNTIME ||--o{ ACCOUNT : "has"
  PROFILE ||--o{ PROJECT : "is default for"
  PROFILE ||--o{ TICKET : "works"
  RUNTIME ||--o{ TICKET : "works (no profile)"
  TICKET ||--o| WORKTREE : "uses"
  TICKET ||--o| TICKET : "stacked on"
  TICKET ||--o{ TICKET_EVENT : "logs"
  TICKET ||--o{ GUIDANCE : "receives"
  TICKET ||--o{ FEEDBACK : "receives"
  TICKET ||--o| PENDING : "waits on"
```

**Inferred:** there is no separate "task" or "run" entity. The project's
**Tasks** tab is the ticket list filtered to that repo, and events stand in for
runs.

## User goals and workflows

| Goal | Workflow | Where |
| --- | --- | --- |
| Hand the daemon an issue | **Claim issue** → enter `owner/name#42`, a URL or a Jira key → optional agent and **Analyze only** → toast → ticket page | Header, palette, empty Tickets page (`features/tickets/claim-dialog.tsx`) |
| See what needs me | **Needs you** counter or nav pill → blocked tickets → ticket | Tickets page, nav |
| Unblock a ticket | Read the Blocked callout → send guidance (Ctrl/Cmd+Enter) and/or **Unblock**, **Publish**, **Skip checks**, or **Cancel** (confirmed) | Ticket page (`features/tickets/ticket-actions.tsx`, `guide-form.tsx`) |
| Follow progress | Ticket timeline with **Follow new events**; pending and feedback panels | Ticket page |
| Change who works | Switch a ticket's agent; change a project's default profile or runtime | Ticket page; Projects page |
| Define who works | Create a role → link resources → create a profile (runtime, model, account) → choose it on a project | Agents: Roles, Role page |
| Keep agents working | Install, update or uninstall a runtime, with a diagnosis on failure; add accounts and sign them in | Agents: Runtimes, Accounts |
| Manage know-how | Create and edit resources; every content change is a version with a note | Agents: Resources, Resource page |
| Free disk space | Review worktrees → clean, with a preview and the option to include blocked ones | Disk page |
| Set up the page | Enter or forget the token; choose a theme; learn shortcuts | Settings page, token gate |

The rules for which ticket actions appear live in `web/src/lib/tickets.ts`
(`canPublish`, `canSkipChecks`, `canUnblock`, `guideHint`). The daemon enforces the
same rules; the page only hides what would be refused.

## Content organization

- **Lists before details.** Each area opens on a list (tickets, projects, agents,
  worktrees). Details open on their own page (ticket, project), never in a side panel.
- **Counters filter.** Group counters on Tickets and project Overview act as
  filters; selecting one updates the address.
- **Filters live in the address.** Search, group, project, agent, origin, goal,
  page, page size and sort are URL search parameters, so a filtered view can be
  bookmarked and shared (`ticket-search.ts`).
- **Ticket page:** header with state and links → actions → callouts → guidance →
  main column (pending, feedback, timeline) + side column (facts, agent summary).
- **Settings are read-only** except the default agent, the token and the theme.
  The page shows the project and daemon files; the files are edited on disk.
  Roles, resources, profiles and accounts are not file settings: they live
  in the database and are edited on the Agents pages (#70).

## Implemented and incomplete

**Observed.** There are no TODO markers, stubs or "coming soon" placeholders in
`web/src`. All seven areas are implemented. Loose ends:

| Item | Where | Note |
| --- | --- | --- |
| Project settings shown twice | `features/projects/project-card.tsx` and `project-settings-tab.tsx` | The Projects list and the project Settings tab both show the settings |
| Two `Section` components | `features/projects/section.tsx`, `components/app/settings-list.tsx:28` | Different props and style |
| Orphan doc comments | `features/projects/section.tsx:32`, `features/projects/project-worktrees.tsx:88` | Comments left at the end of the files |
| Unused prop | `ActivityList` `limit` in `features/projects/project-activity.tsx` | Never passed |
| Editing settings | Projects, Settings | **Product decision:** of the files, only the default agent can be changed from the page; the Agents entities (#70) are edited on the page |
