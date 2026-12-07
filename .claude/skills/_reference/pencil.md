# Pencil-first design

The visual source of truth is `design/amaru-light.pen`, edited with
pen.dev. Its text companion is
[docs/design-system/](../../../docs/design-system/README.md). When the two
disagree, fix both.

## Access

- `.pen` files are encrypted. Read and change them only through the Pencil
  MCP tools (`mcp__pencil__*`: `get_app_state`, `execute`, `get_style`,
  `save`, `comments`, `read_skill`). Never use Read, Grep or a text editor
  on the file.
- Read the Pencil MCP's own skill (`read_skill`) and the `.pen` schema
  before the first `execute` of a session.
- If the Pencil tools are not available, stop UI implementation work and say
  so; do not invent a design in code.

## Structure of the file

- One page, **Design Foundations**, made of top-level sections stacked
  vertically with a 120 px gap. Sections 01–08 are foundations (brand,
  tokens, components, foundation, information architecture, navigation,
  guidelines, audit); 09–17 the component library, layouts, overlays, page
  templates, application pages and interaction states; 18–25 project
  workflows (designer, node components, configuration drawers, execution
  monitor, step details, handover, human intervention).
- Sections are 1760 wide; sections that put a 1440 page next to its notes
  are 2104 wide.
- Naming: reusable frames end in `Component` (shells in `Template`);
  organising frames in `Section` or `Row`; screens in `Page`; notes in
  `DocNote`.
- Pages instance `AppShellTemplate` and replace its main slot.
- Every page has a `PageDocNote` beside it: route, data it reads, business
  rules, what each control does, states.
- Tokens are variables with light and dark values. Use them; never a raw
  colour.

## Gotchas

- Sections are absolutely positioned. After a section grows, restack the
  top-level sections or they overlap.
- `Insert(parent, node, index)` appends; reorder with `Move`.
- `Get` with `resolveInstances` drops `ref` information. A `Get` on an
  unknown id walks the whole document.
- A width set on a variant instance is ignored: wrap it in a fixed-width
  frame.
- Some "fill_container not inside flexbox" warnings on page header slots
  are false positives.
- Output from `execute` only through `Print`.

## The order of work

1. Find the closest existing section, component and page.
2. Design the new screen or component, reusing components and tokens.
   Cover every state: empty, loading, error, disabled, selected, running,
   and dark theme when the page has one.
3. Write the DocNote: route, data, rules, every control's outcome.
4. Save, and review the frames with the user when the change is new UI.
5. Implement in `web/` against the frames.
6. Compare the running page with the frames; fix whichever is wrong.
7. Update `docs/design-system/` when a token, component or rule changed.

Project decisions already taken: workflow node and edge properties open in
a drawer (Sheet) over a full-width canvas, not in a fixed side panel.
