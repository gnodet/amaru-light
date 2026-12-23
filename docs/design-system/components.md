# Components

Two folders make up the component set:

- **Primitives**, `web/src/components/ui/*`: shadcn components (`new-york` style,
  `web/components.json`) on the single `radix-ui` package, with Command on
  `cmdk`. They were restyled with the Amaru tokens. Every primitive merges
  classes with `cn()` (`web/src/lib/utils.ts`), and most set `data-slot`.
- **App composites**, `web/src/components/app/*`: page-level building blocks
  shared by every feature.

Feature folders (`web/src/features/*`) build pages from these two. A pattern
that repeats across features is listed at the end as a
[candidate](#candidate-patterns), not as a component.

Every entry below is **Observed** unless it is tagged. "Uses" counts the files
that import the component at the time of writing.

Focus for every primitive comes from the global rule
`:focus-visible { outline: 2px solid var(--ring); outline-offset: 2px }`
(`web/src/styles/foundations.css:245-248`). A primitive mentions focus only when
it changes this.

---

## Primitives

### Button

- **Purpose:** trigger an action or, with `asChild`, style a link as a button.
- **File:** `web/src/components/ui/button.tsx`. Uses: 19.
- **Anatomy:** optional leading icon + label. An icon-only button uses size `icon` or `icon-sm` and must have `aria-label`.
- **Variants** (`button.tsx:12-21`):

  | Variant | Classes | Use |
  | --- | --- | --- |
  | `primary` | `bg-primary text-primary-foreground hover:bg-primary/90 active:bg-primary/80` | The one main action of a view: **Claim issue**, submit |
  | `outline` (default) | `border border-border bg-card hover:bg-secondary active:bg-secondary/80 aria-expanded:bg-secondary` | Everything else: secondary actions, link buttons, menu triggers |
  | `secondary` | `bg-secondary text-secondary-foreground hover:bg-secondary/70` | Filled but quiet action |
  | `ghost` | `hover:bg-secondary hover:text-secondary-foreground aria-expanded:bg-secondary` | Toolbar icons, the mobile menu button |
  | `destructive` | `border border-destructive/40 bg-card text-destructive hover:bg-destructive hover:text-canvas active:bg-destructive/90` | Opens a destructive flow (Cancel ticket, Delete worktrees) |
  | `link` | `h-auto px-0 text-primary underline-offset-4 hover:underline` | Inline action that reads as text |

- **Sizes** (`:22-28`): `sm` `h-8 px-3`, `md` `h-9 px-4` (default), `lg` `h-10 px-5`, `icon` `size-9`, `icon-sm` `size-8`.
- **Base** (`:9`): `inline-flex gap-2 rounded-md text-control whitespace-nowrap transition-colors duration-(--duration-fast) ease-standard`. Icons without a size class get `size-4`.
- **States:** hover and active per variant; `aria-expanded` for menu triggers; `disabled:opacity-50 disabled:pointer-events-none`; global focus ring.
- **Busy state:** none built in. Callers swap the leading icon for `<LoaderCircle className="animate-spin" />` and disable the button.
- **Accessibility:** renders `<button type="button">` unless a type is given (`:43`), so a button never submits a form by accident. `asChild` (Radix `Slot`) keeps link semantics for navigation.
- **Composition:** at most one `primary` per view region. Put the main action last in a row; dialog footers reverse the order on mobile (see [Dialog](#dialog)).

### Badge

- **Purpose:** a short, static label: state, count, tag.
- **File:** `web/src/components/ui/badge.tsx`. Uses: 10.
- **Anatomy:** optional `size-3` icon + text, `rounded-sm px-2 py-0.5 text-label` (`:8`).
- **Tones** (`:11-20`): `neutral` (default, `bg-secondary`), `highlight` (`bg-accent text-accent-foreground`), `info`, `primary`, `success`, `warning`, `destructive` (all `border-<tone>/40 bg-<tone>/10 text-<tone>`), `muted` (`border-border text-muted-foreground`).
- **States:** none. A badge is not interactive.
- **Accessibility:** the file comment (`:5-6`) requires status badges to pair a symbol with the colour. Colour alone never carries meaning.
- **Composition:** for ticket states use [StateBadge](#statebadge), not a raw Badge.

### Input and Textarea

- **Purpose:** single- and multi-line text entry.
- **File:** `web/src/components/ui/input.tsx`. Uses: 6.
- **Shared field style** `fieldClass` (`:4-5`): `rounded-md border border-input bg-card px-3 text-body-sm placeholder:text-muted-foreground focus-visible:border-ring disabled:opacity-50 aria-invalid:border-destructive`.
- **Sizes:** Input `h-9 py-2`; Textarea `min-h-20 resize-y py-2`.
- **States:** placeholder, focus (border turns `ring` as well as the outline), disabled, invalid (`aria-invalid` turns the border destructive).
- **Accessibility:** always pair with a [Label](#label) through `htmlFor`/`id`. Link error text with `aria-describedby` (as `web/src/components/app/token-gate.tsx` does).

### Label

- **File:** `web/src/components/ui/label.tsx` (Radix Label). Uses: 6.
- **Style:** `flex items-center gap-2 text-label select-none peer-disabled:opacity-50`.
- **Composition:** above the field, or beside a Checkbox or Switch (the `peer` class dims the label when the control is disabled).

### Select

- **File:** `web/src/components/ui/select.tsx` (Radix Select). Uses: 3.
- **Anatomy:** trigger (`h-9 rounded-md border-input bg-card px-3 text-body-sm`, chevron icon) → content (`menuClass`, `position="popper"`) → items (`itemClass pr-8` with a check indicator).
- **States:** `data-placeholder:text-muted-foreground`, focus border `ring`, disabled.
- **Gap:** no `aria-invalid` style and no `ease-standard`, unlike `fieldClass`. See the [audit](audit.md#inconsistencies).

### Checkbox

- **File:** `web/src/components/ui/checkbox.tsx` (Radix Checkbox). Uses: 1.
- **Style:** `size-4 rounded-[4px] border-input bg-card`; checked `bg-primary border-primary text-primary-foreground`; tick `size-3.5 strokeWidth={3}`.
- **Note:** `rounded-[4px]` is off the radius scale.

### Switch

- **File:** `web/src/components/ui/switch.tsx` (Radix Switch). Uses: 2.
- **Style:** track `h-5 w-9 rounded-full`, `bg-primary` on, `bg-input` off; thumb `size-4 bg-canvas shadow-sm`, moving with `translate-x-4`/`translate-x-0.5`.
- **Use:** an on/off setting that applies at once or within a form: **Analyze only** in the claim dialog, **Follow new events** on the timeline.

### Toggle and ToggleGroup

- **Files:** `web/src/components/ui/toggle.tsx`, `toggle-group.tsx` (Radix). Toggle is used only through ToggleGroup (1 use: theme choice on Settings).
- **Variants** (`toggle.tsx:10-13`): `default` (transparent), `outline` (`border-border bg-card`, `data-[state=on]:border-primary`).
- **Sizes** (`:14-19`): `sm` `h-8 px-2.5`, `md` `h-9 px-3` (default), `lg` `h-10 px-4`, `tile` `h-auto p-4`.
- **States:** `data-[state=on]:bg-primary/5 data-[state=on]:text-primary`, hover `bg-secondary`, disabled.
- **Note:** horizontal padding is one step smaller than Button at every size.

### Card

- **File:** `web/src/components/ui/card.tsx`. Uses: 14.
- **Anatomy:** `Card` (`rounded-lg border border-border bg-card text-card-foreground shadow-sm`) → `CardHeader` (`flex flex-col gap-1 px-5 pt-5`) → `CardTitle` (an `h2`, `text-subheading`) → `CardDescription` → `CardContent` (`p-5`) → `CardFooter` (`border-t px-5 py-3`).
- **Use:** a self-contained block of content on a page: project, agent, disk clean-up, settings section.
- **Accessibility:** `CardTitle` is an `h2`, under the page `h1` from [PageHeader](#pageheader). Do not nest cards in cards.

### Table

- **File:** `web/src/components/ui/table.tsx`. Plain HTML elements. Uses: 2 (tickets, worktrees).
- **Anatomy:** scroll wrapper (`relative w-full overflow-x-auto`) → `table` (`text-body-sm`) → head cells (`h-10 px-3 text-label text-muted-foreground`) → rows (`border-b`, `hover:bg-muted/60`) → cells (`px-3 py-3`). The first and last cells get `pl-5`/`pr-5` to line up with Card padding.
- **Composition:** tables sit inside a Card with no padding of their own. See [guidelines](guidelines.md#tables-and-data).

### Tabs

- **File:** `web/src/components/ui/tabs.tsx` (Radix Tabs). Uses: the Agents, Project and Role pages, and the workflow step drawers.
- **Style:** underline tabs. List `overflow-x-auto` with hidden scrollbar, in a frame with `border-b border-border`. Trigger `h-10 px-3 text-control text-muted-foreground border-b-2 border-transparent`, active `border-primary text-foreground`.
- **Focus:** its own inset outline `focus-visible:outline-offset-[-2px]`, so the ring is not clipped by the scrolling list.
- **Overflow:** when the tabs do not fit, an edge that hides tabs shows a chevron over a fade (`from-background`, or `--tabs-edge` where the surface differs: a side Sheet sets it to `--color-popover`); clicking it scrolls most of a view. The chevrons are mouse-only (`aria-hidden`, `tabIndex={-1}`): keyboard users move with the arrow keys and the browser scrolls the focused tab into view. The selected tab is scrolled into view at mount, when the selection changes, when the list narrows and when the selected tab grows (a count badge arriving), so a tab opened from the address (`?tab=profiles`) is not left off-screen; a tab already in view keeps the position the user scrolled to. Each list has a `data-scroll-restoration-id` used only once, which keeps it out of the router's scroll restoration: otherwise the router would put one page's list position onto the next page's list.
- **Composition:** in Light, tab triggers are router `Link`s (`asChild`), so every tab has its own URL. See [navigation](navigation.md#secondary-navigation-project-tabs).

### Dialog

- **File:** `web/src/components/ui/dialog.tsx` (Radix Dialog). Uses: 4.
- **Anatomy:** overlay (`overlayClass`, `bg-black/40 backdrop-blur-[1px]`) → panel (`panelClass`: centred, `max-w-lg`, `rounded-xl border bg-popover p-6 shadow-lg`, scrolls inside `max-h-[calc(100dvh-2rem)]`) → `DialogHeader` (`gap-1.5`) with `DialogTitle` (`text-subheading`) and `DialogDescription` (`text-body-sm text-muted-foreground`) → body → `DialogFooter` (`flex flex-col-reverse gap-2 sm:flex-row sm:justify-end`).
- **Motion:** fade plus `zoom-in-[0.98]` over `--duration-slow`.
- **Accessibility:** Radix traps focus and closes on Esc; the close button has `aria-label="Close"` (`:30`). Every dialog needs a title; hide it with `sr-only` only when the content makes it obvious.

### AlertDialog

- **File:** `web/src/components/ui/alert-dialog.tsx`. Uses: 2 (through [Confirm](#confirm)).
- **Anatomy:** the Dialog overlay and panel at `max-w-md` (`:17`), title, description (keeps line breaks), Cancel (`buttonVariants()`, outline), Action (`primary`).
- **Destructive action:** `destructive` makes the Action a solid `bg-destructive text-canvas` button (`:56-57`). This differs from the outlined Button `destructive` variant. See the [audit](audit.md#inconsistencies).
- **Accessibility:** Radix AlertDialog does not close on an outside click; the user must choose.

### Sheet

- **File:** `web/src/components/ui/sheet.tsx` (Radix Dialog). Uses: 1 (mobile navigation).
- **Style:** left side only. `w-72 max-w-[85vw] bg-sidebar border-r shadow-lg`, slides from the left over `--duration-slow`. Close button `aria-label="Close navigation"`.

### DropdownMenu

- **File:** `web/src/components/ui/dropdown-menu.tsx` (Radix DropdownMenu). Uses: 3.
- **Shared classes:** `menuClass` (`:10-11`: `min-w-44 rounded-md border bg-popover p-1 shadow-md`, fade and `zoom-in-95` over `--duration-standard`) and `itemClass` (`:13-14`: `rounded-sm px-2 py-1.5 text-body-sm`, `data-highlighted:bg-secondary`, `data-disabled:opacity-50`). Select and Popover reuse them.
- **Parts:** Item (with a `destructive` prop), RadioGroup/RadioItem (check indicator), Label (`text-label text-muted-foreground`), Separator (`h-px bg-border`). No CheckboxItem or submenus.

### Popover

- **File:** `web/src/components/ui/popover.tsx`. `menuClass` + `w-72 p-4`. **Uses: 0.**

### Tooltip

- **File:** `web/src/components/ui/tooltip.tsx` (Radix Tooltip). Uses: 2. Provider delay 300ms (`web/src/main.tsx`).
- **API:** a single `content` prop.
- **Style:** inverted: `bg-foreground text-background rounded-sm px-2.5 py-1.5 text-label shadow-md max-w-xs`; fades on `delayed-open`.
- **Rule (Inferred):** a tooltip adds detail; it never holds the only label of a control. Icon-only buttons still need `aria-label`.

### Command

- **File:** `web/src/components/ui/command.tsx` (`cmdk`). Uses: 1 (command palette).
- **Anatomy:** input row (`h-12 text-body`, `aria-hidden` search icon) → list (`max-h-[min(60vh,24rem)]`) → groups with `text-label` headings → items (`rounded-sm px-2 py-2 text-body-sm`, `data-[selected=true]:bg-secondary`) → empty text.
- **Note:** items use `py-2`; menu items use `py-1.5`.

### Toast

- **File:** `web/src/components/ui/toast.tsx` (Radix Toast with a small module store). Uses: 8.
- **API:** `toast.success(title, description?)`, `toast.error(...)`, `toast.info(...)`. At most 4 toasts are kept (`slice(-4)`).
- **Anatomy:** tone icon (`CircleCheck` success, `CircleAlert` destructive, `Info` info) + title (`text-control`) + description (`text-body-sm text-muted-foreground`) + close button. Panel `rounded-lg border bg-popover p-4 shadow-lg`.
- **Timing:** 6s; errors 10s.
- **Accessibility:** errors use `type="foreground"` (assertive), others `background` (polite). Swipe right to dismiss.
- **Position:** bottom right, full width on mobile, `sm:max-w-sm`, `z-[100]`.

### Skeleton

- **File:** `web/src/components/ui/skeleton.tsx`. Uses: 11.
- **Style:** `animate-pulse rounded-md bg-muted`, `aria-hidden`.
- **Use:** stand-in for content while the first request runs. Heights are chosen per page; the ticket list has row skeletons (`web/src/features/tickets/ticket-list.tsx:19-24`).

### Kbd

- **File:** `web/src/components/ui/kbd.tsx`. Uses: 3.
- **Style:** `h-5 min-w-5 rounded-sm border bg-muted px-1 font-mono text-caption text-muted-foreground`.
- **Use:** shortcut hints (Ctrl K in the header, the keyboard list on Settings).

### Separator

- **File:** `web/src/components/ui/separator.tsx` (Radix). `bg-border`, 1px. **Uses: 0.** Layouts separate with `border-t`/`border-b` or gaps instead.

### Collapsible

- **File:** `web/src/components/ui/collapsible.tsx` (Radix). Unstyled. Uses: 2.

### Typography

Typography has no wrapper component. Text uses the role utilities directly. See
[type roles](tokens.md#type-roles). Recurring combinations:

| Pattern | Classes | Where |
| --- | --- | --- |
| Page title | `text-heading sm:text-title` on `h1` | `PageHeader` (`web/src/components/app/page.tsx:66`) |
| Section/card title | `text-subheading` | `CardTitle`, `DialogTitle` |
| Description | `text-body-sm text-muted-foreground` | Page, card and dialog descriptions |
| Hint | `text-label font-normal text-muted-foreground` | Field hints, secondary table text (9 places) |
| Eyebrow | `text-label` or `text-caption` + `tracking-wide uppercase` | `settings-list.tsx:31`, `timeline.tsx:78`, `project-activity.tsx:38` |
| Identifier | `font-mono text-code` or `font-mono text-label` | Repo names, ticket references, branches, paths |

---

## App composites

### AppShell

- **File:** `web/src/components/app/app-shell.tsx`.
- **Anatomy:** skip link → sidebar (`w-64 bg-sidebar`, from `lg`) or Sheet (below `lg`) → sticky header (`h-14 z-30 bg-background/85 backdrop-blur`) with menu button, search button, ConnectionIndicator, **Claim issue**, ThemeToggle → `main#main` (`w-full px-(--layout-gutter) py-8 gap-6`).
- **Sidebar:** brand block (logo, "Amaru Light", "Issues to pull requests"), nav (`aria-label="Main"`), footer facts (version, poll interval, parallel tickets) in `text-caption`.
- **Nav item states:** `text-sidebar-foreground/80`, hover `bg-sidebar-accent`, active `data-[status=active]:bg-sidebar-accent data-[status=active]:text-sidebar-primary` (`:60`).
- **Nav badges:** a warning pill with the blocked count on Tickets (`:39`, hand-rolled rather than a Badge) and a destructive dot on Agents when a project waits for a sign-in (`:47`).
- Details: [navigation](navigation.md#primary-navigation).

### PageHeader

- **File:** `web/src/components/app/page.tsx:16-80`.
- **Anatomy:** optional breadcrumbs (`nav aria-label="Breadcrumb"`, last crumb `aria-current="page"`) → `h1` title + description (`max-w-prose-content`) → actions (wrap, `gap-2`) → optional children (for example tabs).
- **Props:** `documentTitle` sets the tab title as `"{title} · Amaru Light"`; `stackActions` keeps actions under the title until `2xl`.
- **Rule:** every page starts with exactly one PageHeader.

### EmptyState

- **File:** `page.tsx:82-107`. Uses: 10.
- **Anatomy:** `size-11` muted circle with a `size-5` icon → title (`text-control text-foreground`) → optional body (`text-body-sm`, `max-w-sm`), which may hold an action. Centred, `py-14`.

### ErrorState

- **File:** `page.tsx:115-152`. Uses: 10.
- **Anatomy:** `role="alert"`, `rounded-lg border border-l-4 border-l-destructive bg-card p-4`, warning icon, title, message, optional **Try again** button.
- **Behaviour:** when the daemon cannot be reached it says "The daemon is not reachable" and "Is `amaru serve` running? The page tries again on its own." A 401 never reaches it; the [token gate](navigation.md#access-and-visibility) takes over.

### Callout

- **File:** `page.tsx:155-195`.
- **Tones:** `info` (default), `warning`, `destructive`, `success`; each sets `border-l-4` and the icon/title colour.
- **Anatomy:** `rounded-md border border-l-4 bg-card p-3 text-body-sm`, optional icon, optional `text-control` title, body.
- **Use:** a persistent note about the current view: blocked ticket, waiting ticket, guard rejection, paused projects, retention.
- **Note:** no ARIA role. It is static page content, not an announcement.

### Confirm

- **File:** `web/src/components/app/confirm-button.tsx:13-49`. Uses: 2 (agent install, ticket cancel).
- **API:** `trigger`, `title`, `description`, `confirm`, `cancel` (default **Keep it**), `destructive`, `onConfirm`.
- **Note:** re-implements the dialog footer markup (`:40`) instead of using `DialogFooter`.

### StateBadge

- **File:** `web/src/components/app/state-badge.tsx`.
- **Mapping** (`GROUP_STYLE`, `:10-19`):

  | Group | Tone | Icon | Name |
  | --- | --- | --- | --- |
  | `active` | info | `LoaderCircle` (spins at 2.4s, except QUEUED and WAITING) | In progress |
  | `review` | primary | `Eye` | Awaiting review |
  | `blocked` | warning | `Hand` | Needs you |
  | `done` | success | `CircleCheck` | Finished |
  | `cancelled` | muted | `CircleSlash` | Cancelled |

- **Label:** the state name, humanized by `stateLabel` (`SELF_REVIEW` → "self review").
- **Rule:** the single source for ticket state styling. Import `GROUP_STYLE` rather than re-declaring tones.

### ConnectionIndicator

- **File:** `web/src/components/app/connection.tsx`.
- **States:** `up` (success dot that pings, "Live"), `down` (destructive, "Offline"), `unknown` ("…").
- **Accessibility:** an `<output>` element; the text is `sr-only` below `sm` and visible above.

### ThemeToggle

- **File:** `web/src/components/app/theme-toggle.tsx`. A ghost icon button opening a DropdownMenu radio group: Light, Dark, System.

### Pagination

- **File:** `web/src/components/app/pagination.tsx`. `nav` with `aria-label`, a range text in an `aria-live` region, previous/next buttons and a page-size select (25, 50, 100).

### StreamOutput

- **File:** `web/src/components/app/stream-output.tsx`. A `pre` on `bg-canvas` in `text-code`, `max-h-80`, focusable (`tabIndex=0`), `aria-live="polite"`. Shows install and sign-in command output.

### SettingsList

- **File:** `web/src/components/app/settings-list.tsx`.
- **Parts:** `Setting` (label/value row, `sm:grid-cols-[11rem_1fr]`), `Section` (uppercase `h3` eyebrow), `Tags`, `Mono`, `YesNo`.
- **Use:** read-only settings (those a file declares) on the Projects, project Settings and daemon Settings views.

### TokenGate

- **File:** `web/src/components/app/token-gate.tsx`. A centred Card (`p-6`) with a password field for `AMARU_WEB_TOKEN`; error text tied with `aria-invalid` and `aria-describedby`.

### CommandPalette

- **File:** `web/src/components/app/command-palette.tsx`. Radix Dialog + Command, positioned `top-[12vh]`. It does not reuse `DialogContent` because it needs its own position and size. Details: [navigation](navigation.md#command-palette).

### ShellContext

- **File:** `web/src/components/app/shell-context.tsx`. `useShell()` returns `openPalette` and `openClaim`, so any page can open the command palette or the claim dialog (for example the **Claim issue** button in the empty Tickets state) without its own copy.

### Linkified

- **File:** `web/src/components/app/linkified.tsx`. Turns URLs in plain text (reasons, summaries) into links.

---

## Candidate patterns

These repeat inside features but are not shared components yet. **Recommended**
direction is in the [audit](audit.md#components-to-standardize).

| Pattern | Where | Note |
| --- | --- | --- |
| Group counters | `web/src/features/tickets/group-counters.tsx` | Toggle tiles that filter by group. Re-declare the StateBadge tones in `RING` and `TEXT` (`:11-23`) |
| Event timeline | `web/src/features/tickets/timeline.tsx`, `web/src/features/projects/project-activity.tsx` | Dot + eyebrow + text. Tone map `DOT`/`TEXT` (`timeline.tsx:17-34`) |
| Project section | `web/src/features/projects/section.tsx` | Requires an icon. Differs from `Section` in `settings-list.tsx` |
| Detail facts | `web/src/features/tickets/ticket-details.tsx:14` | Label/value grid with a `7.5rem` column |
| Fork → upstream | `web/src/features/tickets/ticket-details.tsx` (`ForkFlow`) | Detail facts for a fork-first ticket: each place a link once it exists, else muted text saying what makes it |
| Shown outputs | `web/src/features/workflows/intervention-form.tsx` (`Shown`) | Earlier outputs an approval shows (`request.shown`), read-only, each in a muted box under a caption |
| Stat tiles | `web/src/features/disk/disk-page.tsx` | Free space, total, left over, blocked |
| Pairs editor | `web/src/features/agents/mcp-spec-form.tsx` (`PairsEditor`) | Name and value rows for variables and headers; a plain credential shows a warning with **Move to secrets**. The key-value sibling of `ListEditor` |
| Link search and table | `web/src/features/agents/role-resources.tsx`, `role-mcp-servers.tsx` | Search to link, a filtered table to review or unlink |
