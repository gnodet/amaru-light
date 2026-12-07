# Design foundation audit

The state of the design foundations as of December 2026, after the React
rebuild (commit 2763f4a, PR #60). Findings are **Observed** with a reference;
recommendations are marked **Recommended** and ranked at the end.

## Summary

The foundation is in good shape. Every colour, text size, radius and shadow in
the app comes from one token file. Components use no hex values, default
Tailwind text sizes or `dark:` overrides, and use exactly one raw palette colour.
Contrast decisions are recorded next to the values. The gaps are:

- small, scattered arbitrary values;
- tokens that do not exist (z-index, opacity, hint text);
- state-to-colour maps repeated in five places;
- a few primitives that disagree with each other;
- nothing keeps the token file in step with the website.

## Existing patterns (keep)

| Pattern | Evidence |
| --- | --- |
| Three-layer tokens: brand → semantic → Tailwind | `web/src/styles/foundations.css:1-13` |
| Light and dark themes through the same semantic names, switched by class | `foundations.css:28-116`, `web/src/lib/theme.tsx` |
| Type roles that set size, line height and weight together | `foundations.css:186-220` |
| Contrast fixes recorded in comments | `foundations.css:44,50,52,54,56,98` |
| Global focus ring, disabled cursor, reduced-motion reset | `foundations.css:238-265` |
| Status never shown by colour alone | `components/app/state-badge.tsx:8-9`, `components/ui/badge.tsx:5-6` |
| One nav definition shared by sidebar, sheet and palette | `components/app/nav.ts` |
| Filters and paging in the address | `lib/ticket-search.ts` |
| Shared page states: `PageHeader`, `EmptyState`, `ErrorState`, `Callout` | `components/app/page.tsx` |
| Shared class strings across primitives (`fieldClass`, `menuClass`, `itemClass`, `overlayClass`, `panelClass`) | `components/ui/input.tsx`, `dropdown-menu.tsx`, `dialog.tsx` |
| Confirm before destructive actions, with a preview for bulk deletion | `components/app/confirm-button.tsx`, `features/disk/disk-page.tsx` |

## Missing foundations

| Missing | Effect today | Evidence |
| --- | --- | --- |
| **Z-index scale** | `z-10`, `z-30`, `z-50`, `z-[100]` chosen ad hoc | [tokens](tokens.md#layering-z-index) |
| **Opacity scale** | 11 modifier steps (5–90) | [tokens](tokens.md#opacity) |
| **Hint text role** | `text-label font-normal` repeated 9 times | `features/tickets/claim-dialog.tsx`, `guide-form.tsx`, `tickets-table.tsx` |
| **Eyebrow style** | `tracking-wide uppercase` repeated 3 times, at two sizes | `components/app/settings-list.tsx:31`, `features/tickets/timeline.tsx:78`, `features/projects/project-activity.tsx:38` |
| **Status foreground tokens** | Solid status fills borrow `text-canvas` | `components/ui/button.tsx:19`, `ui/alert-dialog.tsx:57` |
| **Shared state-tone map** | Five files map states to colours by hand | See [duplicated tokens](#duplicated-tokens-and-maps) |
| **Label column width** | Four different widths for label/value grids | See [inconsistencies](#inconsistencies) |
| **Skeleton layouts** | 20 one-off skeleton heights | `Skeleton` uses across `features/*` |
| **Busy state on Button** | Every caller swaps in a spinner by hand | `LoaderCircle animate-spin` in features |
| **`aria-busy`** | Loading regions are not marked busy | 0 uses in `web/src` |
| **Token sync check** | The Light and website token files can drift silently | `foundations.css:8` |
| **Design file** | `design/amaru-light.pen` holds no screens | 176 bytes |
| **Website reference page for Light** | Light has no equivalent of `/design-system/foundations`; these docs fill the gap | `../website/app/(home)/design-system/foundations/page.tsx` |

## Inconsistencies

Each item gives the conflict and the **canonical direction** for new work.

| # | Conflict | Evidence | Canonical direction |
| --- | --- | --- | --- |
| 1 | **Ticket row link hides keyboard focus.** The title link sets `focus-visible:outline-none`; the row shows no replacement | `features/tickets/tickets-table.tsx:53,191` | A visible focus indicator is required. Show the outline on the row when its link has focus |
| 2 | **Destructive style:** Button `destructive` is outlined; `AlertDialogAction destructive` is solid | `ui/button.tsx:18-19`, `ui/alert-dialog.tsx:56-57` | Keep both, as two levels: outlined opens the flow, solid confirms it. Document it (done in [guidelines](guidelines.md#buttons)); do not add a third style |
| 3 | **Button vs Toggle padding** at the same size: `px-3/4/5` vs `px-2.5/3/4` | `ui/button.tsx:23-25`, `ui/toggle.tsx:15-17` | Align Toggle to Button so controls in one row line up |
| 4 | **Overlay enter zoom:** menus `zoom-in-95`, dialogs and palette `zoom-in-[0.98]` | `ui/dropdown-menu.tsx:11`, `ui/dialog.tsx:14` | Keep the difference (small surfaces may move more) but make `0.98` a named value, not an arbitrary one |
| 5 | **Menu item padding:** command items `py-2`, menu and select items `py-1.5` | `ui/command.tsx:73`, `ui/dropdown-menu.tsx:14` | `py-1.5` (reuse `itemClass`), unless the palette needs bigger targets, in which case document it |
| 6 | **Label column widths:** 11rem, 12rem, 7.5rem, 4.5/5rem | `components/app/settings-list.tsx:15`, `features/settings/settings-page.tsx:20`, `features/tickets/ticket-details.tsx:14`, `features/tickets/timeline.tsx:64` | 11rem for settings lists; 7.5rem for the narrow side column; timeline keeps its own (it holds times). Remove 12rem |
| 7 | **Slow animation durations:** 2.4s and 2.5s | `components/app/state-badge.tsx:31`, `components/app/connection.tsx:28` | One value |
| 8 | **Select lacks the invalid style** and `ease-standard` that `fieldClass` has | `ui/select.tsx`, `ui/input.tsx:5` | Select trigger should share `fieldClass` states |
| 9 | **Detail grid:** `1fr_22rem` in the skeleton, `minmax(0,1fr)_22rem` in the page | `features/tickets/ticket-page.tsx:49,145` | `minmax(0,1fr)_22rem` |
| 10 | **Error and note radii:** `ErrorState` `rounded-lg`, `Callout` `rounded-md` | `components/app/page.tsx:129,183` | `rounded-md` for inline notes. `ErrorState` is the same kind of element |
| 11 | **Card padding:** `p-5` in Card, `p-6` in TokenGate, `p-4`/`p-3` in toast and callouts | `ui/card.tsx`, `components/app/token-gate.tsx` | `p-5` for cards; `p-6` for dialogs; `p-3`/`p-4` for compact notes |
| 12 | **Hand-rolled badge:** blocked-count pill in the nav | `components/app/app-shell.tsx:39` | `Badge tone="warning"` (it would gain a border; accept it or add a borderless size) |
| 13 | **Two `Section` components** with different props and styles | `features/projects/section.tsx`, `components/app/settings-list.tsx:28` | One `Section` in `components/app`, icon optional |
| 14 | **Confirm re-implements the dialog footer** | `components/app/confirm-button.tsx:40` | Use `DialogFooter` (or an `AlertDialogFooter`) |
| 15 | **Dialog close button** transitions colour without the duration token | `ui/dialog.tsx:29` | Add `duration-(--duration-fast) ease-standard` |
| 16 | **Off-scale radius:** checkbox `rounded-[4px]` | `ui/checkbox.tsx:11` | `rounded-sm` (6px) or accept 4px as a documented control radius |
| 17 | **Raw colour:** dialog overlay `bg-black/40` | `ui/dialog.tsx:11` | Add an `--overlay` semantic token (light and dark) |
| 18 | **Comment does not match code** in `count()` ("at least 1" vs `> 1`) | `lib/ticket-search.ts:18-22` | Fix the comment |
| 19 | **Website manifest mismatch:** `app/site.webmanifest` uses `#ffffff`; `app/manifest.ts` uses obsidian | `../website/app/site.webmanifest`, `../website/app/manifest.ts:13-15` | Website issue; remove the stale file there |

## Duplicated tokens and maps

| What | Where | Note |
| --- | --- | --- |
| Group → tone | `components/app/state-badge.tsx:10-19` (`GROUP_STYLE`), `features/tickets/group-counters.tsx:11-23` (`RING`, `TEXT`) | Same mapping written twice |
| Event tone → colour | `features/tickets/timeline.tsx:17-34` (`DOT`, `TEXT`), reused by `features/projects/project-activity.tsx` | Shared, but local to a feature |
| Worktree usage → tone | `features/disk/disk-page.tsx:38-41` (`USAGE`) | |
| Disk usage thresholds | `features/disk/disk-page.tsx:313` (> 90% destructive, > 75% warning) | |
| Feedback kind → tone | `features/tickets/feedback-panel.tsx` | |
| Timeline dot offset `-left-[5px]` | `timeline.tsx:75`, `project-activity.tsx:20` | |
| Token file | `web/src/styles/foundations.css` and `../website/app/styles/foundations.css` | Copied by hand |

## Unused foundations

| Item | Note |
| --- | --- |
| `Popover`, `Separator` primitives | 0 imports |
| `text-display` role | 0 uses; fine for a dashboard |
| `rounded-2xl` | 0 uses |
| `--layout-section` | 0 uses; it is for marketing sections |
| `--amaru-forest`, `--amaru-bronze`, `--amaru-ivory` | Not referenced by any semantic token in either repo |

Unused tokens are part of the shared brand file. **Recommended:** keep them, so
the copies stay identical. Remove unused primitives only if they are not
planned for use.

## Components to standardize

| Component | Why |
| --- | --- |
| `GroupCounters` → shared `StatTile` / counter | Used on Tickets, project Overview and Tasks; re-declares tones |
| `Timeline` / `ActivityList` → `EventList` in `components/app` | Two features already share it |
| `Section` (two versions) → one | Inconsistency 13 |
| Label/value grid → `SettingsList` everywhere, including ticket details | Inconsistency 6 |
| Stat tiles on Disk | Same shape as group counters |
| Button busy state (`loading` prop) | Removes repeated spinner code |
| List skeletons | One skeleton per list kind instead of fixed heights |

## Areas that need a decision

1. **Keeping tokens in step with the website.** Options: (a) a shared package
   both repos depend on; (b) a CI step that compares the semantic and theme
   sections of the two files; (c) keep copying by hand. **Recommended:** (b). It
   is cheap and keeps each repo's build independent.
2. **Destructive style.** Confirm the two-level rule (outlined opens, solid
   confirms) or move to a single style.
3. **New tokens.** Approve z-index, overlay, hint text and eyebrow tokens. Some
   belong in the shared file and would need the website's agreement.
4. **Editing settings from the page.** Today only the default agent, token and
   theme can change. If more becomes editable, forms will need a settings
   pattern that does not exist yet.
5. **Project settings shown twice** (Projects list and project Settings tab).
   Decide whether the list keeps only a summary.
6. **Design file.** Decide whether `design/amaru-light.pen` should hold screens
   built from these foundations, or be removed.

## Recommendations by impact

### High

1. **Restore visible focus on ticket row links** (inconsistency 1). This is an
   accessibility defect on the most used page.
2. **Add a token sync check** between Light and the website (decision 1).
3. **Centralize state tones:** export one map (start from `GROUP_STYLE`) and use
   it in group counters; move the event, usage and feedback maps next to it.
4. **Give Select the field states** (`aria-invalid`, focus, easing) so all form
   fields validate the same way (inconsistency 8).

### Medium

5. Add **z-index tokens** (base, sticky, overlay, toast) and an **`--overlay`**
   colour; replace `z-[100]` and `bg-black/40`.
6. Add **hint** and **eyebrow** text patterns, as utilities or small components,
   and replace the repeated class strings.
7. **Align Toggle padding** with Button; use `itemClass` padding in Command.
8. **Unify label/value grids** on `SettingsList` and one `Section`.
9. Add a **`loading` prop to Button** and `aria-busy` on loading regions.

### Low

10. Name the dialog zoom value; use one slow animation duration; fix the
    `rounded-[4px]` checkbox and the dialog close button duration.
11. Use `minmax(0,1fr)` in the ticket skeleton grid; align `ErrorState` and
    `Callout` radii; use `DialogFooter` in `Confirm`.
12. Fix the `count()` comment; remove the orphan doc comments
    (`features/projects/section.tsx:32`, `features/projects/project-worktrees.tsx:88`)
    and the unused `limit` prop.
13. Decide on the unused `Popover` and `Separator`.
