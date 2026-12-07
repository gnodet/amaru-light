# Principles

These principles describe how Amaru Light looks and behaves. Each one names the
code it comes from. Most are **Inferred**: the code follows them consistently
without writing them down. Where a principle is a proposal, it says
**Recommended**.

## What the page is for

Amaru Light is a personal daemon that turns GitHub (or Jira) issues into pull
requests and keeps fixing them until a human merges (`docs/design.md`). The web
page is its control room for one person. They check what the daemon is doing,
step in when it needs them, and change a few settings. They do not use it to
write code or review diffs. GitHub stays the place for that, and the page links
out to it.

Three consequences follow, and they shape everything below:

1. **Status first.** The most important question on any screen is "does
   anything need me?". The answer is surfaced on the nav (blocked-count pill),
   the Tickets page (**Needs you** counter) and the ticket page (Blocked callout).
2. **Operational density.** The page is a tool, not a marketing site. It packs
   information at `text-body-sm` and `text-control` sizes.
3. **Calm by default.** The daemon runs for days. The page should not shout
   while nothing is wrong: no animated hero, no saturated fills, colour saved
   for state.

## Visual identity

- **Brand:** Amaru, the Andean feathered serpent coiled around a star
  (`../website/app/(home)/about/page.tsx:130-131`). The emblem appears as the
  logo in the sidebar and mobile header (`web/src/components/app/app-shell.tsx:22,159`).
- **Colour:** deep teal and emerald (`--amaru-teal`, `--amaru-emerald`) as the
  primary colour, gold (`--amaru-gold`, `--amaru-pale-gold`) as accent and dark
  focus ring, on warm off-white (`#f8f7f3`) or near-black blue-green (`#0b1215`)
  backgrounds. **Observed** in `web/src/styles/foundations.css:16-116`.
- **Type:** Inter for everything; JetBrains Mono for anything a user might copy
  or type. The website's display face, Cinzel, stays on marketing pages
  (**Inferred** from its absence in Light and from the website rule "Display
  only... Never in documentation", `../website/lib/design-tokens.ts:68-72`).
- **Voice:** plain and factual, the same as the website's writing guidelines
  (`../website/docs/writing/writing-guidelines.md:36-58`): no marketing words, no
  exclamation marks, no emoji. UI copy names what happens: "Claim issue",
  "Keep it", "Needs you", "The daemon is not reachable".

## Layout

- **One shell.** Every page renders inside `AppShell`: sidebar, sticky header,
  then `main` capped at `max-w-content` (72rem) and padded by `--layout-gutter`.
- **One header per page.** `PageHeader` comes first: breadcrumbs when the page
  is a child, then the `h1`, a short description, and actions on the right.
- **Vertical stack.** Page sections stack with `gap-6`. Card grids go to two
  columns at `xl`. Detail pages use a main column plus a 22rem side column from
  `lg` (`web/src/features/tickets/ticket-page.tsx:145`).
- **Long text is capped.** Descriptions stay within `max-w-prose-content` (45rem).

## Density and spacing

- **Reading text is 14px** (`text-body-sm`); controls are 13px medium
  (`text-control`); labels 12px (`text-label`). 16px body text is reserved for
  the command palette input.
- **Small steps inside, larger steps between.** Inside a component the gaps are
  `gap-1` to `gap-3`; between components on a page `gap-4` to `gap-6`. Cards pad
  `p-5`; dense containers (callout, toast) `p-3` or `p-4`.
- **Control height is 36px** (`h-9`) by default, 32px (`h-8`) in dense rows.

## Hierarchy and emphasis

- **One `h1` per page,** `text-heading` rising to `text-title` at `sm`. Cards and
  dialogs use `text-subheading`. Below that, emphasis comes from weight and colour
  (`text-control`, `text-foreground`), not from more heading sizes.
- **Two levels of text colour:** `text-foreground` for content, `text-muted-foreground`
  for everything around it (`text-muted-foreground` is the most used colour class).
- **One primary button per region.** Most buttons are `outline`. `primary` marks
  the action the view exists for.

## Colour usage

- **Semantic tokens only.** Components use `primary`, `muted`, `destructive`,
  ... never `--amaru-*` or hex values (`foundations.css:5`; `../website/AGENTS.md:61-72`).
- **Colour means state.** `info` = working, `primary` = waiting for a human
  review, `warning` = needs you, `success` = finished or live, `destructive` =
  failed or dangerous, `muted` = cancelled or inactive.
- **Never colour alone.** A state always pairs its colour with an icon and a word
  (`web/src/components/app/state-badge.tsx:8-9`, `web/src/components/ui/badge.tsx:5-6`).
- **Tints, not fills.** Status appears as a 10% tint with a 40% border and
  coloured text. Solid status fills are limited to the solid destructive confirm
  action and small dots.
- **Contrast is a requirement:** 4.5:1 for text, 3:1 for control boundaries and
  focus (`../website/AGENTS.md`). The token file records each correction made
  for it.

## Surfaces and containers

| Surface | Token | Shadow | Use |
| --- | --- | --- | --- |
| Page | `background` | none | Behind everything |
| Sidebar | `sidebar` | none | Navigation, slightly darker than the page |
| Card | `card` | `shadow-sm` | Content blocks, fields, outline buttons |
| Raised | `popover` | `shadow-md` / `shadow-lg` | Menus, tooltips, dialogs, toasts |
| Sunken | `canvas` | none | Command output, raw text |

Containers are outlined with a 1px `border` and rounded by role: `rounded-md`
for controls, `rounded-lg` for cards, `rounded-xl` for dialogs.

## Interaction feedback

- **Every control answers hover and press** with a colour change over
  `--duration-fast` (120ms).
- **Focus is always visible:** a 2px `ring` outline with a 2px offset, globally.
- **Work in progress shows where it happens:** the button that started it gets a
  spinning `LoaderCircle` and is disabled.
- **Results of an action are toasts.** Success and info disappear after 6s;
  errors stay 10s and are announced assertively.
- **Problems with the current view stay on the view:** `ErrorState` with
  **Try again** for failed loads, `Callout` for conditions, inline `role="alert"`
  text for form errors.
- **Destructive actions ask first,** with a dialog that names the consequence and
  offers a safe default (**Keep it**).
- **The page stays live** without a reload: lists poll every 5s, a ticket every
  3s, streamed output every 1.5s (`web/src/lib/api/queries.ts:30-34`). The header's
  **Live** / **Offline** indicator says whether polling reaches the daemon.

## Responsive behaviour

- **Mobile first.** Base classes target small screens; `sm`, `md`, `lg`, `xl`
  add space and columns.
- **Navigation collapses at `lg`** into a sheet opened from the header.
- **Actions shrink before they disappear:** **Claim issue** becomes an icon
  button below `sm`.
- **Tables drop secondary columns** below `md` instead of scrolling sideways.
- **Gutters grow** from 16px to 24px to 32px.

## Accessibility

- A **skip link** to `#main` is the first focusable element (`app-shell.tsx:126-135`).
- **Landmarks:** `nav aria-label="Main"`, `nav aria-label="Breadcrumb"`,
  `main#main`, one `h1` per page.
- **Radix primitives** handle focus trapping, Esc, roving focus and ARIA states
  for menus, dialogs, tabs, selects, switches and checkboxes.
- **Live regions** announce changes the user did not trigger: toasts, pagination
  range, streamed output, connection status.
- **Icons:** decorative icons are `aria-hidden`; icon-only buttons have an
  `aria-label`.
- **Reduced motion** turns every animation and transition off globally.
- **Keyboard:** everything is reachable by Tab; Ctrl/Cmd+K opens the palette;
  Ctrl/Cmd+Enter sends guidance.
