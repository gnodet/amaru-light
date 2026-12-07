# Guidelines

Practical rules for new screens and components. Each rule follows what the
code already does (**Observed** patterns are referenced); where the code is
inconsistent, the rule names the canonical choice and the
[audit](audit.md) records the conflict.

Before adding anything, check [components](components.md). If a primitive or
composite exists, use it. If none fits, extend the closest one with a variant
before writing a new component.

## Choosing components

### Buttons

| Situation | Variant | Example |
| --- | --- | --- |
| The one action the view exists for | `primary` | **Claim issue**, **Send guidance**, dialog submit |
| Any other action, link out, menu trigger | `outline` (default) | **Unblock**, **Issue**, **PR**, filters |
| A quiet filled action next to a primary | `secondary` | Rare |
| Icon-only toolbar action | `ghost` + `size="icon"` + `aria-label` | Menu button, theme toggle |
| Starts a destructive flow | `destructive` (outlined) | **Cancel** ticket, delete worktrees |
| Confirms a destructive flow, inside the confirm dialog | `AlertDialogAction destructive` (solid) | **Cancel ticket** in the dialog |
| An action inside running text | `link` | "Try again" within a sentence |

- Navigation that looks like a button uses `<Button asChild><Link …/></Button>`
  or `<Button asChild><a …/></Button>`, so it stays a link.
- External links open in a new tab with `rel="noopener noreferrer"` and carry an
  external-link icon or are obviously external (Issue, PR, Repository).
- Use `size="sm"` in dense rows (filters, card headers, ErrorState).

### Status and labels

| Need | Use |
| --- | --- |
| A ticket's state | `StateBadge` |
| A worktree usage, agent status or other enum | `Badge` with a tone and an icon |
| A tag or count | `Badge tone="neutral"` or `"muted"` |
| A condition the user should know about on this view | `Callout` with a tone |
| A failed load | `ErrorState` with `retry` |
| The result of an action the user just took | `toast.success` / `toast.error` / `toast.info` |
| A field error | Inline text with `role="alert"` |

### Overlays

| Need | Use |
| --- | --- |
| A short task that needs input (claim an issue) | `Dialog` |
| A yes/no decision before something hard to undo | `Confirm` (AlertDialog) |
| Navigation on small screens | `Sheet` (only this use today) |
| A list of actions or choices from a trigger | `DropdownMenu` |
| A choice inside a form | `Select` |
| Extra detail on hover or focus | `Tooltip` (never the only label) |
| Search across pages, tickets and actions | The command palette; do not build a second one |

`Popover` exists but is unused. Prefer a Dialog or DropdownMenu unless the
content is a small non-modal form.

## Layout and composition

- Start every page with `PageHeader`. Give child pages `crumbs`. Give pages
  whose title is not plain text a `documentTitle`.
- Put page content directly in `main`'s `gap-6` stack. Do not add another
  max-width or gutter; `AppShell` already applies `max-w-content` and
  `--layout-gutter`.
- Group content in `Card`s. Use `CardHeader` + `CardTitle` (`h2`) for a titled
  block, `CardContent` (`p-5`) for the body, `CardFooter` for actions that
  belong to the card.
- Card grids: one column, `xl:grid-cols-2`.
- Detail pages: `grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_22rem]`.
  Use `minmax(0,1fr)`, not `1fr`, so long mono text cannot push the side column
  off screen (`features/tickets/ticket-page.tsx:145`; `:49` uses `1fr` in the
  skeleton and should match).
- Label/value lists use `SettingsList` (`Setting` rows). **Canonical label
  column: `11rem`** (`components/app/settings-list.tsx:15`). Do not create new
  widths.
- Spacing inside components: `gap-1`–`gap-3`. Between components: `gap-4`–`gap-6`.
  Avoid odd steps (`gap-2.5`, `gap-5`) unless matching an existing component.

## Forms and validation

Forms use TanStack Form (`web/src/features/tickets/claim-dialog.tsx`,
`guide-form.tsx`, `components/app/token-gate.tsx`).

- **Structure:** `Label` above the field, linked with `htmlFor`/`id`. Optional
  hint below in `text-label font-normal text-muted-foreground`. Switches and
  checkboxes put the label beside the control.
- **Fields:** `Input`, `Textarea`, `Select`, `Switch`, `Checkbox`. Fields are full
  width inside their container.
- **Validation:** validate on submit; show errors under the field as
  `<p id="{name}-error" role="alert" className="text-label text-destructive">`;
  set `aria-invalid` on the field and `aria-describedby` to the error id
  (`token-gate.tsx:67-68`). The field border turns destructive through
  `aria-invalid`.
- **Submit:** a `primary` submit button, disabled with a spinning `LoaderCircle`
  while the request runs. Multi-line inputs submit with Ctrl/Cmd+Enter and say so
  in the hint.
- **Server errors:** show the daemon's message (`errorText(e)`) inline when the
  form stays open, or in `toast.error` when it closes.
- **Defaults:** offer the safe default first ("Project default" agent; analyze
  only off).
- **Select has no invalid style yet.** Until it does, put an inline error under
  it as for any field (see the [audit](audit.md#inconsistencies)).

## Tables and data

- Use `Table` inside a `Card` with no padding; first and last cells line up with
  card padding.
- **Server-side** sorting and paging for anything that can grow (tickets,
  worktrees). Sort and page live in the address.
- **Pagination:** `Pagination` under the table, sizes 25, 50, 100.
- **Responsive:** hide secondary columns below `md` with `hidden md:table-cell`.
  Keep the identifying column and the state.
- **Row links:** make the main cell's link cover the row (`after:absolute
  after:inset-0`) on a `relative` row, and raise secondary links with `relative z-10`
  (`features/tickets/tickets-table.tsx:53,89,191`). Keep focus visible: if the
  link drops its own outline, the row must show one (for example
  `has-[a:focus-visible]:outline-2 has-[a:focus-visible]:outline-ring`). The
  ticket table removes the outline today and shows nothing instead; see the
  [audit](audit.md#inconsistencies).
- **Identifiers** (repo, reference, branch, path) are `font-mono`.
- **Times** are relative ("3 min ago") with the absolute time in a `title` or
  tooltip (`web/src/lib/format.ts`).
- **Numbers and sizes** use the formatters in `web/src/lib/format.ts`; do not format
  inline.

## Dialogs and confirmation flows

- Every dialog has a `DialogTitle`, and a `DialogDescription` that says what
  happens.
- Footer: `DialogFooter`. Cancel first, then the main action; on mobile the
  order reverses so the main action is on top.
- **Confirm** anything that cannot be undone or that stops work: cancel a ticket,
  install over an agent, delete worktrees.
  - Title: the action as a question or statement ("Cancel ticket 42?").
  - Description: the consequence, in plain words.
  - Confirm label: the verb ("Cancel ticket", "Delete 3 worktrees"), not "OK".
  - Cancel label: **Keep it** (the `Confirm` default) or another phrase that
    names keeping things as they are.
  - Set `destructive` for deletion and cancellation.
- **Preview before bulk deletion:** the disk clean-up lists what will go before
  the user confirms (`features/disk/disk-page.tsx`). Follow this for any bulk
  action.

## Notifications and feedback

- **Toast** only for the outcome of an action the user started. Title: what
  happened ("Ticket queued"). Description: the detail or the error text. Use
  `toast.error(title, errorText(e))` for failures.
- Do not toast for background changes; the page updates in place.
- **Callout** for conditions that last while the view is open: blocked, waiting,
  guard rejection, paused projects, retention policy.
- **Connection** problems are shown once, in the header indicator and in
  `ErrorState`'s "The daemon is not reachable" message. Do not add more.

## Empty, loading, error and success states

Every data view handles all four.

| State | Pattern |
| --- | --- |
| Loading (first load) | `Skeleton` blocks shaped like the content. For lists, reuse row skeletons (`features/tickets/ticket-list.tsx:19-24`). |
| Refreshing | Keep showing data. Optionally spin the refresh icon. Never blank the view. |
| Empty, nothing yet | `EmptyState` with an icon, a title that says what is missing ("No tickets yet"), and the action that fills it (**Claim issue**). |
| Empty, filtered out | `EmptyState` with `SearchX`, "No tickets match", and a way to clear filters. |
| Error | `ErrorState` with `retry`. 401 goes to the token gate. |
| Success | Toast for actions. Persistent success uses `Callout tone="success"` or a success Badge. |

## Responsive behaviour

- Write base classes for small screens, then add `sm:`, `md:`, `lg:`, `xl:`.
- Test at 375px, 768px, 1024px and 1440px.
- Page header: actions wrap below the title until `sm` (or `2xl` with `stackActions`).
- Hide or shorten, in this order: secondary table columns, button labels
  (keep the icon and `aria-label`), descriptions. Never hide the main action.
- Dialogs fit the viewport: the panel caps at `100dvh - 2rem` and scrolls inside.

## Accessibility checklist

- One `h1` per page (from `PageHeader`); card titles are `h2`; settings sections `h3`.
- Every control has a visible label or an `aria-label`.
- Decorative icons have `aria-hidden="true"`.
- State is never shown by colour alone.
- Text meets 4.5:1, control boundaries and focus 3:1. Use the token pairs; do not
  put status colours on tinted fills other than the Badge pattern.
- Do not remove the focus outline. If a component clips it, use an inset outline
  as `Tabs` does.
- Changes the user did not trigger are announced (`aria-live`, toast types).
- Do not add motion that the global reduced-motion rule cannot stop (for example
  JavaScript animation).

## Naming conventions

- **Files:** kebab-case (`ticket-actions.tsx`). Primitives in
  `components/ui`, shared composites in `components/app`, page code in
  `features/<area>`.
- **Components:** PascalCase, named for what they are (`StateBadge`,
  `EmptyState`), not where they appear.
- **Variant helpers:** `<name>Variants` from `cva` (`buttonVariants`,
  `badgeVariants`, `toggleVariants`). Shared class strings: `<name>Class`
  (`fieldClass`, `menuClass`, `itemClass`, `overlayClass`, `panelClass`).
- **Variant props:** `variant` for visual style, `size` for size, `tone` for
  semantic colour (Badge, Callout).
- **`data-slot`:** set it on new primitives (`data-slot="button"`).
- **Tokens:** semantic names only (`success`, not `green`).
- **Copy:** sentence case. Plain verbs on buttons ("Claim issue", "Try again").
  Name the daemon "the daemon". No exclamation marks or emoji. Follow
  `../website/docs/writing/writing-guidelines.md`.

## Anti-patterns

| Do not | Do instead |
| --- | --- |
| Use `--amaru-*`, hex, `rgb()`, or default palette colours (`text-red-500`) | Semantic utilities (`text-destructive`) |
| Use default text sizes (`text-sm`) | Type roles (`text-body-sm`) |
| Add arbitrary values (`rounded-[4px]`, `z-[100]`, `text-[13px]`) | The nearest token; propose a token if none fits |
| Use `dark:` to recolour | Semantic tokens, which already switch |
| Hand-roll a badge (`rounded-sm bg-warning/15 px-1.5`) | `Badge` |
| Re-declare state colours in a feature (`RING`, `TEXT` maps) | Import `GROUP_STYLE` |
| Re-implement a dialog footer | `DialogFooter` |
| Write a new label/value grid with its own column width | `SettingsList` |
| Show raw error objects | `errorText(e)` |
| Toast on page load or for background polling | Update in place |
| Put the only description of a control in a tooltip | A visible label or `aria-label` |
| Animate layout properties | Animate colour, opacity or transform |
| Nest cards | Sections inside one card, or separate cards |
