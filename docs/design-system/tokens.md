# Tokens

All tokens live in `web/src/styles/foundations.css`. Base styles that use them
live in `web/src/styles/index.css`. Components use only the Tailwind utilities
these files generate (`bg-primary`, `text-label`, `rounded-md`, `shadow-sm`, ...).
They never use a brand variable, a hex value or a default Tailwind palette
colour. The one exception is listed under [Known exceptions](#known-exceptions).

## Layers

**Observed** (`web/src/styles/foundations.css:1-13`):

1. **Brand:** `--amaru-*` identity colours. Components never use them directly.
2. **Semantic:** `--background`, `--primary`, ... Light and dark values share the same names.
3. **Tailwind:** `@theme inline` and `@theme static` turn the semantic layer into utilities.

The file is a copy of `../website/app/styles/foundations.css`. Its header says
"keep the two in step". See [Website and Light differences](#website-and-light-differences).

## Colour

### Brand colours

**Observed** (`foundations.css:16-25`). None of these has a utility. Only the
semantic layer refers to them.

| Token | Value | Used by |
| --- | --- | --- |
| `--amaru-obsidian` | `#080f12` | Not referenced in CSS. Copied as the `theme-color` meta in `web/index.html:7` |
| `--amaru-forest` | `#103b3a` | Unused |
| `--amaru-teal` | `#176c68` | `--primary` and `--sidebar-primary` (light) |
| `--amaru-emerald` | `#29958a` | `--primary` and `--sidebar-primary` (dark), `--ring` (light) |
| `--amaru-bronze` | `#a87332` | Unused. It was the light warning colour until contrast moved it to `#92642b` (`:50`) |
| `--amaru-gold` | `#d5a653` | `--warning` (dark), `--ring` (dark) |
| `--amaru-pale-gold` | `#ebd3a2` | `--accent-foreground` (dark) |
| `--amaru-ivory` | `#f4ebdd` | Unused |

### Semantic colours

**Observed.** Light values are at `foundations.css:28-72` (`:root, .light`), dark
values at `:75-116` (`.dark`). Utilities are mapped at `:144-174`.

| Token (utility) | Light | Dark | Purpose |
| --- | --- | --- | --- |
| `background` | `#f8f7f3` | `#0b1215` | Page background (`body`, `foundations.css:240`) |
| `foreground` | `#172522` | `#e9e6dc` | Default text |
| `canvas` | `#ffffff` | `#080e10` | Raw output (`StreamOutput`), switch thumb, text on solid destructive |
| `card` / `card-foreground` | `#ffffff` / `#172522` | `#121d20` / `#e9e6dc` | Cards, fields, outline buttons, callouts |
| `popover` / `popover-foreground` | `#ffffff` / `#172522` | `#182629` / `#e9e6dc` | Menus, selects, dialogs, toasts |
| `primary` / `primary-foreground` | teal `#176c68` / `#ffffff` | emerald `#29958a` / `#071513` | Main action, links, selected state |
| `secondary` / `secondary-foreground` | `#e9efeb` / `#294b44` | `#1c302f` / `#c2dad2` | Hover fill, secondary buttons, neutral badges |
| `muted` / `muted-foreground` | `#eeefea` / `#626f69` | `#1b2527` / `#9aa9a1` | Skeletons, kbd, table hover; secondary text |
| `accent` / `accent-foreground` | `#f1e5cc` / `#75501f` | `#3b3020` / pale gold `#ebd3a2` | Highlight badge, operator events in the timeline |
| `destructive` | `#c33d42` | `#e05b60` | Errors, destructive actions |
| `success` | `#26734b` | `#48a879` | Finished, live connection |
| `warning` | `#92642b` | gold `#d5a653` | Needs you, blocked |
| `info` | `#22778a` | `#53a7b8` | In progress, agent events |
| `border` | `#e3e3d9` | `#293735` | Decorative separators, card edges |
| `input` | `#8c8f8b` | `#5c6a67` | Form control boundaries, switch off track |
| `ring` | emerald `#29958a` | gold `#d5a653` | Focus outline, focused field border |
| `sidebar` / `sidebar-foreground` | `#f0f1ea` / `#172522` | `#10191c` / `#e9e6dc` | Sidebar and mobile sheet |
| `sidebar-primary` / `-foreground` | teal / `#ffffff` | emerald / `#071513` | Active nav item text |
| `sidebar-accent` / `-foreground` | `#e9efeb` / `#294b44` | `#1c302f` / `#c2dad2` | Nav hover and active fill |
| `sidebar-border`, `sidebar-ring` | `var(--border)`, `var(--ring)` | same | Sidebar edge |

**Observed: contrast decisions in the file.** These comments record why values
moved, and they bind future changes:

- `--muted-foreground` moved from `#68766F` to `#626f69` to reach 4.5:1 on background, muted and sidebar (`:44`).
- `--warning` moved from bronze to `#92642b` to reach 4.5:1 as text (`:50`).
- `--info` moved from `#247D91` to `#22778a` for 4.5:1 (`:52`).
- `--border` is deliberately below 3:1 because separators carry no information (`:54`).
- `--input` moved from `#DADFD8` to `#8c8f8b` (light, `:56`) and from `#30413D` to `#5c6a67` (dark, `:98`) to reach 3:1 for control boundaries.

**Observed: no foreground pairs for status colours.** `destructive`, `success`,
`warning` and `info` have no `-foreground` token. Status colours are used as text
on card or as a 10% tint behind text of the same colour (Badge). Solid
destructive fills use `text-canvas` (`web/src/components/ui/button.tsx:19`,
`web/src/components/ui/alert-dialog.tsx:57`).

### Text selection

**Observed** (`web/src/styles/index.css:43-45`): `::selection` uses
`color-mix(in srgb, var(--primary) 25%, transparent)`.

## Typography

### Families

**Observed** (`foundations.css:176-178`, `index.css:3-4`):

| Token | Value | Loading | Use |
| --- | --- | --- | --- |
| `--font-sans` | `'Inter Variable', ui-sans-serif, system-ui, sans-serif` | `@fontsource-variable/inter`, self-hosted | All interface text |
| `--font-mono` | `'JetBrains Mono Variable', ui-monospace, SFMono-Regular, Menlo, monospace` | `@fontsource-variable/jetbrains-mono` | Code, paths, commands, repo names, references, output |

- `body` turns on Inter's `cv11` and `ss01` features (`index.css:28-32`).
- `code`, `kbd`, `pre` and `samp` use the mono font with ligatures off, so `->` and `!=` read as typed (`index.css:34-41`). The `font-mono` utility also turns ligatures off (`index.css:7-10`).
- `html` uses antialiased font smoothing and `optimizeLegibility` (`index.css:22-26`).
- **Observed:** the website also defines `--font-display` (Cinzel 600) for display headings. Light does not, so Cinzel is never used in the app.

### Type roles

**Observed** (`foundations.css:186-220`). A `text-<role>` utility sets size, line
height and weight together. Default Tailwind sizes (`text-xs`, `text-sm`, ...)
are never used in `web/src`.

| Role | Size | Line height | Weight | Uses in `.tsx` | Typical use |
| --- | --- | --- | --- | --- | --- |
| `text-display` | 3rem (48px) | 3.5rem | 600 | 0 | Unused in Light |
| `text-title` | 2rem (32px) | 2.5rem | 600 | 2 | Page h1 from `sm` up (`components/app/page.tsx:66`) |
| `text-heading` | 1.5rem (24px) | 2rem | 600 | 2 | Page h1 on small screens |
| `text-subheading` | 1.25rem (20px) | 1.75rem | 600 | 7 | Card titles, dialog titles |
| `text-body-lg` | 1.125rem (18px) | 1.75rem | 400 | 1 | Rare |
| `text-body` | 1rem (16px) | 1.5rem | 400 | 1 | Command palette input |
| `text-body-sm` | 0.875rem (14px) | 1.25rem | 400 | 26 | Default reading text: tables, fields, descriptions, menus |
| `text-control` | 0.8125rem (13px) | 1.125rem | 500 | 16 | Buttons, toggles, nav items, emphasized short text |
| `text-label` | 0.75rem (12px) | 1rem | 500 | 53 | Form labels, badges, table heads, breadcrumbs, hints |
| `text-caption` | 0.6875rem (11px) | 0.875rem | 400 | 12 | Kbd, sidebar footer, timeline eyebrows, timestamps |
| `text-code` | 0.8125rem (13px) | 1.25rem | 400 | 17 | Mono text: output, references, paths |

Counts are occurrences in `web/src/**/*.tsx` at the time of writing.

**Observed: weight overrides.** `font-normal` appears 11 times, 9 of them as
`text-label font-normal` for hint and secondary text (for example
`features/tickets/claim-dialog.tsx`, `features/tickets/guide-form.tsx`,
`features/tickets/tickets-table.tsx`). `font-semibold` and `font-medium` appear
once each. See the [audit](audit.md#missing-foundations).

**Observed: letter-spacing.** There is no tracking token. The eyebrow pattern
`tracking-wide uppercase` appears 3 times (`components/app/settings-list.tsx:31`,
`features/tickets/timeline.tsx:78`, `features/projects/project-activity.tsx:38`).
The website uses the same pattern for its eyebrow labels.

## Spacing

**Observed.** There is no custom spacing scale. Spacing uses Tailwind's 4px
`--spacing` unit. The steps in use, by frequency:

| Utility family | Steps in use (most used first) |
| --- | --- |
| `gap-*` | 2 (55), 3 (28), 1 (20), 4 (19), 1.5 (10), 0.5 (8), 6 (5), 5 (2), 2.5 (1) |
| padding | `px-3` (13), `py-2` (12), `p-4` (9), `px-2` (8), `p-3` (7), `px-5`/`p-5`/`p-1` (6 each), `py-3`, `py-1.5` (5 each) |

**Inferred: the working scale** is 0.5, 1, 1.5, 2, 3, 4, 5, 6 (2–24px), with 8 and
14 for page-level vertical rhythm (`py-8` on `main`, `py-14` in `EmptyState`).
The website documents the steps 1, 2, 3, 4, 6, 8, 10, 12, 16, 20, 24
(`../website/lib/design-tokens.ts:89`).

### Layout variables

**Observed** (`foundations.css:118-141`). These are plain CSS variables with no
Tailwind namespace. Use them as `px-(--layout-gutter)`.

| Variable | Below 40rem | From 40rem | From 64rem | Use |
| --- | --- | --- | --- | --- |
| `--layout-gutter` | 16px (`spacing * 4`) | 24px (`* 6`) | 32px (`* 8`) | Horizontal page padding: header and `main` (`components/app/app-shell.tsx:148,199`) |
| `--layout-section` | 64px (`* 16`) | 64px | 96px (`* 24`) | Unused in Light (marketing sections on the website) |

## Sizing

**Observed.**

| Token / convention | Value | Source |
| --- | --- | --- |
| `max-w-content` (`--container-content`) | 72rem | `foundations.css:231`; `main` width (`app-shell.tsx:199`) |
| `max-w-prose-content` (`--container-prose-content`) | 45rem | `foundations.css:232`; page descriptions (`page.tsx:68`) |
| Control heights | `h-8` (sm), `h-9` (md, default), `h-10` (lg) | Button, Toggle, Input, Select |
| Icon buttons | `size-9`, `size-8` (`icon-sm`) | `button.tsx:26-27` |
| Header bar | `h-14` | `app-shell.tsx:148` |
| Sidebar and sheet | `w-64` desktop, `w-72 max-w-[85vw]` mobile sheet | `app-shell.tsx:137`, `components/ui/sheet.tsx` |
| Dialog widths | `max-w-lg` (Dialog), `max-w-md` (AlertDialog) | `ui/dialog.tsx:14`, `ui/alert-dialog.tsx:17` |
| Detail side column | 22rem | `features/tickets/ticket-page.tsx:49,145` |
| Menu minimum width | `min-w-44` | `ui/dropdown-menu.tsx:11` |

## Borders

**Observed.**

- Every border defaults to `var(--border)` (`index.css:16-20`). Width is 1px (`border`).
- Form controls use `border-input`. A focused field uses `focus-visible:border-ring`, and an invalid one uses `aria-invalid:border-destructive` (`ui/input.tsx:5`).
- Status edges use `border-l-4` with a status colour: `Callout` and `ErrorState` (`components/app/page.tsx:129,183`).
- Active tabs use `border-b-2 border-primary` (`ui/tabs.tsx`).
- Tinted status borders use the colour at 40%: `border-info/40` and siblings (`ui/badge.tsx:14-18`), `border-destructive/40` (`ui/button.tsx:19`).
- All borders are solid. No dashed or dotted styles are used.

## Radii

**Observed** (`foundations.css:222-227`). The website records the intended use in
`../website/lib/design-tokens.ts:91-96`.

| Token | Value | Intended use | Uses | Examples in Light |
| --- | --- | --- | --- | --- |
| `rounded-sm` | 6px | Badges | 9 | Badge, kbd, tooltip, menu items |
| `rounded-md` | 10px | Buttons, inputs | 18 | Button, field, menu panel, callout, nav item |
| `rounded-lg` | 14px | Cards | 4 | Card, ErrorState |
| `rounded-xl` | 20px | Dialogs, code blocks | 2 | Dialog panel |
| `rounded-2xl` | 24px | Continues the scale | 0 | Unused |
| `rounded-full` | Tailwind | Dots, switch, circles | 10 | Switch, connection dot, empty-state circle |

Off-scale: `rounded-[4px]` on the checkbox (`ui/checkbox.tsx:11`).

## Shadows and elevation

**Observed** (`foundations.css:69-71`, `:111-115`, `:180-183`). Dark shadows are
stronger because, as the comment at `:111-112` says, surface steps carry most of
the hierarchy on dark backgrounds.

| Token | Value | Shadow colour light / dark | Use |
| --- | --- | --- | --- |
| `shadow-sm` | `0 1px 3px var(--shadow-color-sm)` | `rgb(0 0 0 / 0.07)` / `0.35` | Card, switch thumb |
| `shadow-md` | `0 4px 12px var(--shadow-color-md)` | `0.1` / `0.45` | Menus, select, popover, tooltip |
| `shadow-lg` | `0 12px 28px var(--shadow-color-lg)` | `0.13` / `0.55` | Dialog, sheet, toast, command palette |

**Inferred: elevation ladder.** Each step pairs a surface with a shadow:
`background` (flat) → `card` + `shadow-sm` → `popover` + `shadow-md` (menus) →
`popover` + `shadow-lg` (modal). `canvas` sits below card for raw output.

### Layering (z-index)

**Observed.** There is no z-index token. The values in use:

| Value | Where |
| --- | --- |
| `z-10` | Reference link above the row link in the ticket table (`features/tickets/tickets-table.tsx:89`) |
| `z-30` | Sticky header (`app-shell.tsx:148`) |
| `z-50` | All overlays: dialog, sheet, menus, popover, tooltip, select; skip link |
| `z-[100]` | Toast viewport (`ui/toast.tsx:91`) |

## Opacity

**Observed.** There is no opacity token. Opacity appears as colour modifiers and
as `opacity-*`:

- **Disabled:** `disabled:opacity-50` on every control, `peer-disabled:opacity-50` on Label, `data-disabled:opacity-50` on menu items.
- **Hover and press on solid fills:** `/90` hover, `/80` active (`button.tsx:13`).
- **Status tints:** `/10` background, `/40` border (Badge). `/15` for the blocked-count pill (`app-shell.tsx:39`).
- **Selected toggle:** `bg-primary/5`.
- **Translucent header:** `bg-background/85`, or `/70` when `backdrop-filter` is supported (`app-shell.tsx:148`).
- **Other:** `/20`, `/30`, `/60`, `/70` in single places.

That is 11 distinct steps (5, 10, 15, 20, 30, 40, 60, 70, 80, 85, 90).

## Breakpoints

**Observed.** Tailwind defaults: `sm` 40rem (640px), `md` 48rem (768px), `lg`
64rem (1024px), `xl` 80rem (1280px), `2xl` 96rem (1536px). No `max-*` variants
are used.

| Breakpoint | Uses | What changes |
| --- | --- | --- |
| `sm` | 41 | Page header goes from stacked to a row; dialog footer goes to a row; the full Claim button replaces the icon button; label/value grids get two columns; gutter grows to 24px |
| `md` | 10 | Secondary table columns appear (`md:table-cell`) |
| `lg` | 11 | The fixed sidebar replaces the sheet; the detail page gets its side column; gutter grows to 32px |
| `xl` | 3 | Card grids go to two columns |
| `2xl` | 1 | `PageHeader stackActions` puts actions beside the title (`page.tsx:61`) |

## Motion

**Observed** (`foundations.css:125-127`, `:234`).

| Token | Value | Use |
| --- | --- | --- |
| `--duration-fast` | 120ms | Colour transitions on controls, nav items, fields (11 uses) |
| `--duration-standard` | 200ms | Menu open and close (1 use) |
| `--duration-slow` | 320ms | Dialog and sheet open and close (2 uses) |
| `ease-standard` | `cubic-bezier(0.2, 0, 0, 1)` | Paired with the durations above (7 uses) |

- **Enter and exit animations** come from `tw-animate-css` (`index.css:2`): `animate-in`/`animate-out` with `fade-in-0`/`fade-out-0`, `zoom-in-95` for menus, `zoom-in-[0.98]` for dialogs, `slide-in-from-left` for the sheet.
- **Continuous animations:** `animate-spin` for busy icons (10 uses), `animate-pulse` for skeletons, `animate-ping` for the live dot. Two slow variants: `[animation-duration:2.4s]` (`components/app/state-badge.tsx:31`) and `[animation-duration:2.5s]` (`components/app/connection.tsx:28`).
- **Transitions:** `transition-colors` (9), `transition-transform` (2), `transition-opacity` (1). Only colour, transform and opacity are animated; layout never is.
- **Reduced motion:** a global rule sets every animation and transition to `0.01ms` and turns off smooth scrolling (`foundations.css:256-265`). No component uses `motion-safe:` or `motion-reduce:`.

## Iconography

**Observed.**

- **Library:** lucide (`lucide-react`, `web/components.json` `iconLibrary: "lucide"`). The only image is the logo `web/public/amaru-light-logo.png`.
- **Default size:** `size-4` (16px). Button and Toggle apply it to any icon without its own size class (`[&_svg:not([class*=size-])]:size-4`, `button.tsx:9`). Menu, command and tab items force `[&_svg]:size-4`.
- **Other sizes:** `size-3` in Badge (forced) and breadcrumb chevrons; `size-3.5` for inline status and the checkbox tick; `size-5` for the empty-state, error and sign-in icons.
- **Stroke:** lucide default. One override: the checkbox tick uses `strokeWidth={3}`.
- **Accessibility:** decorative icons carry `aria-hidden="true"`. Icon-only buttons carry `aria-label` (for example `Open navigation`, `Claim issue` in `app-shell.tsx:153,189`).
- **Meaning:** an icon names a concept the same way everywhere. Nav: Tickets `ListTodo`, Projects `FolderGit2`, Agents `Bot`, Disk `HardDrive`, Settings `Settings` (`components/app/nav.ts:10-21`). States: `LoaderCircle`, `Eye`, `Hand`, `CircleCheck`, `CircleSlash` (`state-badge.tsx:14-18`). Busy: `LoaderCircle` spinning. Retry: `RefreshCw`.

## Themes

**Observed.**

- Three choices: `system`, `light` and `dark` (`web/src/lib/theme.tsx:12`). The choice is stored in `localStorage['amaru-theme']`; `system` removes the key (`:53-56`).
- `web/public/theme-boot.js` runs in `<head>` (`web/index.html:13`) and sets the `light` or `dark` class on `<html>` before first paint. It is a separate file because the page's CSP blocks inline scripts.
- `ThemeProvider` swaps the class and follows `prefers-color-scheme` changes while the choice is `system` (`theme.tsx:38-51`).
- `@custom-variant dark (&:where(.dark, .dark *))` makes `dark:` follow the class, not only the OS (`index.css:13`).
- `<meta name="color-scheme" content="light dark">` and `color-scheme` on each theme block make native controls and scrollbars match.
- **Observed:** components never use `dark:` for colour. Theme differences live in the semantic tokens.

## Known exceptions

**Observed.** Values in components that bypass the tokens:

| Value | Where | Note |
| --- | --- | --- |
| `bg-black/40` | Dialog overlay, `ui/dialog.tsx:11` | Only raw palette colour in the app |
| `backdrop-blur-[1px]` | Dialog overlay | Arbitrary |
| `rounded-[4px]` | Checkbox, `ui/checkbox.tsx:11` | Off the radius scale |
| `z-[100]` | Toast viewport | No z-index scale |
| `[animation-duration:2.4s]`, `2.5s` | State badge, connection dot | Near-duplicates |
| `-left-[5px]` | Timeline dots, `features/tickets/timeline.tsx:75`, `features/projects/project-activity.tsx:20` | Duplicated |
| Grid label columns `11rem`, `12rem`, `7.5rem`, `4.5rem`/`5rem` | `settings-list.tsx:15`, `settings-page.tsx:20`, `ticket-details.tsx:14`, `timeline.tsx:64` | No shared width |

Recommended fixes are in the [audit](audit.md).

## Website and Light differences

**Observed** (diff of `web/src/styles/foundations.css` against
`../website/app/styles/foundations.css`). The brand colours, semantic colours,
layout and motion variables, type roles, radii, widths, easing, shadows and the
interaction base layer are identical. The differences:

| Area | Website | Light |
| --- | --- | --- |
| Font loading | `next/font` variables (`--font-inter`, `--font-cinzel`, `--font-jetbrains-mono`) | `@fontsource-variable` family names |
| Display font | `--font-display`: Cinzel, Georgia, serif | Not defined |
| Fumadocs | `--color-fd-info/warning/success/idea` mapped to the semantic layer | Not present |
| Theme switching | next-themes through Fumadocs' `RootProvider` | `src/lib/theme.tsx` and `public/theme-boot.js` |
| Header comment | Lists a fourth layer (Fumadocs) | Says it is a copy to keep in step |

Nothing checks that the two copies stay the same. See the
[audit](audit.md#areas-that-need-a-decision).
