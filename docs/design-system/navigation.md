# Navigation

This page maps every way to move around the web page to the route it reaches.
Everything is **Observed** unless tagged.

## Routing model

- **Hash URLs:** the router uses `createHashHistory()` (`web/src/main.tsx:38-44`),
  so addresses look like `#/tickets/7`. Links saved from the previous page
  still work, and the daemon serves a single `index.html`.
- **File routes:** `web/src/routes/*`, compiled to `web/src/routeTree.gen.ts`.
- **Root:** `AppShell` → `TokenGate` → `Outlet` (`web/src/routes/__root.tsx:20-29`).
  Unknown addresses render "Page not found" with a link back to the tickets
  (`__root.tsx:7-18`).

## Route hierarchy

| URL | Route file | Page | Parameters |
| --- | --- | --- | --- |
| `/` | `routes/index.tsx` | `TicketsPage` | Ticket search (below) |
| `/tickets/$id` | `routes/tickets/$id.tsx` | `TicketPage` | `id`: whole number ≥ 1, otherwise not found (`:6-9`) |
| `/projects` | `routes/projects.tsx` | `ProjectsPage` | none |
| `/projects/$owner/$name` | `routes/projects_.$owner.$name.tsx` | `ProjectTabs` layout | `owner`, `name` (compared in lower case) |
| `/projects/$owner/$name/` | `routes/projects_.$owner.$name.index.tsx` | `ProjectOverview` | none |
| `/projects/$owner/$name/tasks` | `routes/projects_.$owner.$name.tasks.tsx` | `ProjectTasksTab` | Ticket search, with `repo` fixed to `owner/name` |
| `/projects/$owner/$name/settings` | `routes/projects_.$owner.$name.settings.tsx` | `ProjectSettingsTab` | none |
| `/agents` | `routes/agents.tsx` | `AgentsLayout` (tabs Roles · Runtimes · Accounts · Resources) | none |
| `/agents/` | `routes/agents.index.tsx` | `RolesPage` | none |
| `/agents/roles/$id` | `routes/agents.roles.$id.tsx` | `RolePage` | `tab`: `instructions`, `skills`, `playbooks`, `knowledge`, `permissions`, `evaluation`, `profiles`; anything else shows Overview |
| `/agents/runtimes` | `routes/agents.runtimes.tsx` | `RuntimesPage` | none |
| `/agents/accounts` | `routes/agents.accounts.tsx` | `AccountsPage` | none |
| `/agents/resources/` | `routes/agents.resources.index.tsx` | `ResourcesPage` | `kind`: `skill`, `instructions`, `playbook`, `knowledge`; `q`: name search |
| `/agents/resources/$id` | `routes/agents.resources.$id.tsx` | `ResourcePage` | none |
| `/disk` | `routes/disk.tsx` | `DiskPage` | none |
| `/settings` | `routes/settings.tsx` | `SettingsPage` | none |
| `/setup` | `routes/setup.tsx` | `SetupPage`, drawn over the app shell | none; the page goes there once per visit while `info.setup_needed` |

### Ticket search parameters

`ticketSearch` validates the address of both ticket lists
(`web/src/lib/ticket-search.ts:24-38`):

| Parameter | Values |
| --- | --- |
| `q` | Free text |
| `group` | `open`, `active`, `review`, `blocked`, `done`, `cancelled` |
| `repo`, `agent` | Free text (exact names) |
| `origin` | `manual`, `milestone`, `autonomous` |
| `goal` | `implement`, `analyze` |
| `page` | Whole number above 1 (page 1 is left out of the address) |
| `per_page` | 25, 50, 100 |
| `sort` | `id`, `updated`, `state`, `title` |
| `dir` | `asc`, `desc` |

**History rules** (`routes/index.tsx:19-35`):

- Changing a filter **replaces** the history entry. Changing the page **pushes**
  one, so Back returns to the previous page of results.
- The last group filter is saved in `localStorage['amaru-filter']` and restored
  once, with `replace`, when `/` is opened with no filters.

**Note:** the comment on `count()` says "at least 1" but the code keeps values
above 1 (`ticket-search.ts:18-22`). The effect is intended (page 1 drops out of
the address); the comment is wrong.

## Primary navigation

Defined once in `web/src/components/app/nav.ts:10-21` and rendered by the
sidebar, the mobile sheet and the command palette.

| Label | Icon | Route | Description (palette) | Indicator |
| --- | --- | --- | --- | --- |
| Tickets | `ListTodo` | `/` | Issues the daemon works on | Warning pill with the blocked count (`app-shell.tsx:37-44`) |
| Projects | `FolderGit2` | `/projects` | Repositories and their agent | none |
| Agents | `Bot` | `/agents` | Roles, profiles, runtimes, accounts, resources | Destructive dot when a project waits for a sign-in (`:45-50`) |
| Disk | `HardDrive` | `/disk` | Worktrees and free space | none |
| Settings | `Settings` | `/settings` | Theme, token and daemon | none |

**States** (`app-shell.tsx:60`):

| State | Style |
| --- | --- |
| Default | `text-sidebar-foreground/80` |
| Hover | `bg-sidebar-accent text-sidebar-accent-foreground` |
| Active | `data-[status=active]`: `bg-sidebar-accent text-sidebar-primary` |
| Focus | Global ring |

Tickets is active only on an exact match of `/`, and search parameters are
ignored, so a filtered list keeps Tickets active (`app-shell.tsx:59-60`). A
ticket page (`/tickets/$id`) does not mark Tickets active.

## Secondary navigation: project tabs

`web/src/features/projects/project-tabs.tsx:15-19`. Tabs are router links
inside Radix Tabs, so each tab has its own address and Back works between them.

| Tab | Icon | Route | Badge |
| --- | --- | --- | --- |
| Overview | `LayoutDashboard` | `/projects/$owner/$name` | none |
| Tasks | `ListTodo` | `/projects/$owner/$name/tasks` | Total ticket count |
| Settings | `Settings2` | `/projects/$owner/$name/settings` | none |

The active tab comes from the fourth path segment (`project-tabs.tsx:24-27`).
The tab bar sits under the project header, which also holds the external links
(Repository, Fork, Issues, Jira) and the paused-project notice.

An unknown repository shows an empty state, "{repo} is not a project of this
daemon", with a link to the project list (`project-tabs.tsx:79`).

## Contextual navigation

**Breadcrumbs** (`web/src/components/app/page.tsx:37-56`) appear only on child pages:

| Page | Crumbs |
| --- | --- |
| Ticket | Tickets › Ticket N (`features/tickets/ticket-page.tsx:86`) |
| Project | Projects › owner/name (`project-tabs.tsx:67`) |

Top-level pages have none; the sidebar already says where you are.

**In-page links:**

- Ticket rows link to the ticket; the whole row is the hit area, with the
  reference link raised above it (`features/tickets/tickets-table.tsx:89`).
- Project Overview counters open Tasks filtered by group; "Agents in use" opens
  Tasks with `?agent=`; "Every setting" opens the Settings tab; Worktrees links
  to `/disk`.
- The paused-projects notice links to `/agents` (`features/tickets/paused-projects.tsx:26`).
- Ticket header buttons open the issue, PR and branch on GitHub (or Jira) in a new tab.

## Command palette

`web/src/components/app/command-palette.tsx`. Opened with Ctrl/Cmd+K
(`app-shell.tsx:113-122`) or the header search button.

| Group | Items | Effect |
| --- | --- | --- |
| Actions | Claim an issue… | Opens the claim dialog |
| Pages | The five `NAV` entries | Navigates |
| Projects | Every project | Opens `/projects/$owner/$name` |
| Recent tickets / Tickets found | Recent tickets, or up to 8 matches from the daemon after a 200ms pause (`:36-42`) | Opens the ticket |
| Theme | Light, Dark, System | Sets the theme |

Placeholder: "Type a ticket, page or action…".

## Keyboard shortcuts

Listed for the user on Settings → Keyboard (`features/settings/settings-page.tsx:146-167`).

| Keys | Action | Source |
| --- | --- | --- |
| Ctrl/Cmd+K | Open or close the command palette | `app-shell.tsx:113-122` |
| Ctrl/Cmd+Enter | Send guidance | `features/tickets/guide-form.tsx:68-72` |
| Esc | Close a dialog, sheet or menu | Radix |

## Access and visibility

- **Token gate** (`web/src/components/app/token-gate.tsx`): when any request
  returns 401 (`web/src/lib/api/client.ts:72-74`), the page content is replaced
  by a **Sign in** card asking for the `AMARU_WEB_TOKEN` value. The token is kept
  in `localStorage` and sent as a Bearer token. The shell and navigation stay
  visible.
- **Changes** (POST requests) also send `X-Amaru-Action: 1` (`client.ts:51-58`).
- Settings → Access saves, replaces or forgets the token.
- **Visibility rules in the UI:**
  - Agent filters and the agent switch appear only with two or more agents.
  - Ticket actions appear only when `lib/tickets.ts` allows them.
  - The guidance form appears only on open tickets.
  - There are no user roles: the daemon is single-user. (Agent roles, under `/agents`, describe what an agent does, not who may use the page.)

## Connection status

`web/src/components/app/connection.tsx`. The header shows whether the last
request reached the daemon (`client.ts:33-40`, `:67-70`):

| State | Dot | Text |
| --- | --- | --- |
| `up` | Success, pinging | Live |
| `down` | Destructive | Offline |
| `unknown` | Muted | … |

Poll intervals: lists 5s, ticket 3s, streamed output 1.5s (`web/src/lib/api/queries.ts:30-34`).

## Document titles

`useDocumentTitle` sets `"{title} · Amaru Light"` (`web/src/lib/use-document-title.ts:4-7`),
from `PageHeader`'s `documentTitle` or its plain-text title. The ticket page uses
"{reference} {state}", the project page the repo name, the token gate "Sign in".

## Responsive navigation

| Width | Navigation |
| --- | --- |
| From `lg` (1024px) | Fixed `w-64` sidebar (`app-shell.tsx:137`) |
| Below `lg` | Hamburger button (`aria-label="Open navigation"`) and logo in the header; the sidebar opens in a left Sheet, which closes on any route change (`:104-107`) |
| Below `sm` (640px) | **Claim issue** becomes an icon button; the Ctrl K hint and connection text hide |
| Any | Project tabs scroll horizontally when they do not fit |
