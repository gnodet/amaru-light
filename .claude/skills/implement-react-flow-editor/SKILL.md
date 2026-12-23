---
name: implement-react-flow-editor
description: Build or extend Amaru Light's node-based workflow interfaces with React Flow (@xyflow/react) — the designer (custom step nodes, handles, outcome edges, connecting, drag and drop, node and edge drawers, client-side graph checks, save and publish) and the run monitor (read-only canvas with live step states, taken edges, step drawer, polling). Use when changing anything in web/src/features/workflows or web/src/lib/workflows.ts. Not for the Rust workflow model (use create-workflow-step) or non-graph pages (use create-ui).
---

# Implement the React Flow editor

## Purpose

Keep the two graph interfaces correct and distinct: the **designer**
authors a draft definition; the **monitor** shows a run of a pinned
version. They share drawing code, never state.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md) "Definition versus
  execution"; [pencil.md](../_reference/pencil.md) (workflow sections
  18–25); [conventions.md](../_reference/conventions.md) "Web page".
- Pure logic, tested: `web/src/lib/workflows.ts` (`toFlow`/`fromFlow`,
  `layout`, `newNode`, `freshId`, `nextEdgeOn`, `edgeKinds`,
  `quickIssues`, `issuesBy`, `latestSteps`, predicate rows, labels and
  tones) with `workflows.test.ts`.
- Shared drawing: `workflow-canvas.tsx` (`WorkflowCanvas`, `styleEdges`),
  `step-node.tsx` (`nodeTypes`, `KIND_ICON`, `nodeSummary`, handles),
  `canvas.css` (React Flow themed with semantic tokens).
- Designer: `designer-page.tsx`, `designer.tsx` (`useNodesState`,
  `onConnect`, validation via `validateQuery` + `quickIssues`),
  `node-drawer.tsx`, `edge-drawer.tsx`, `field-list.tsx`, `form-bits.tsx`,
  `drawer.tsx`.
- Monitor: `monitor-page.tsx` (read-only canvas, `toFlow(graph, [],
  steps)`), `step-drawer.tsx`, `run-status.tsx`, `intervention-form.tsx`;
  polling in `workflow-queries.ts` (`POLL.stream` while a run is active).
- Types: `web/src/lib/api/workflow-types.ts`, mirroring
  `src/workflow/model.rs`, `plan.rs`, `records.rs`.
- Current React Flow docs for any API you have not used here before.

## Procedure

1. **Design** the change in Pencil (node variants by state, drawers,
   monitor states) before code.
2. **Logic in `lib/workflows.ts`** — graph conversions, ids, allowed
   edge outcomes per kind, checks, layout. Test it in `workflows.test.ts`.
   Components stay thin.
3. **Nodes** — custom node in `step-node.tsx`: icon and summary from the
   kind, state badge in the monitor, issues highlighted in the designer.
   Handles: one target, one source; outcome is on the edge (`on`), chosen
   by `nextEdgeOn` and editable in the edge drawer.
4. **Edges** — style by outcome through `styleEdges` (completed solid;
   failed/blocked warning; handover info; problems destructive; taken
   edges in the monitor success). Condition edges carry either a `when`
   predicate edited as rows (`predicateRows`/`rowsPredicate`) or a `cel`
   expression, chosen by a mode switch in the edge drawer.
5. **Editing** — selection opens a drawer (Sheet) over a full-width
   canvas; pane click closes it. Drag moves positions only (the engine
   ignores `position`). Deleting a node removes its edges. The start node
   is explicit.
6. **Validation** — `quickIssues` gives instant feedback; the server's
   `/api/workflows/validate` is authoritative and gates publishing. Show
   issues on the node/edge and in the list.
7. **Monitor** — never editable; states come from the latest step run per
   node (`latestSteps`); poll only while the run is active; the step
   drawer shows outcome, outputs, artifacts, handover, events, and the
   open intervention form.
8. **Viewport** — `fitView` on load; keep zoom/pan on data refreshes so
   polling does not jump the view.
9. **Accessibility and performance** — `aria-label` on the canvas and
   icon controls; keyboard reachable drawers and lists as an alternative
   to the canvas; memoize `toFlow`/`styleEdges` results (`useMemo`) and
   `nodeTypes` outside components.

## Architectural constraints

- The monitor never reads the current draft; it renders the run's version.
- The designer never writes run state.
- Do not duplicate server validation rules beyond quick checks; never let
  client checks pass a graph the server rejects without showing why.
- React Flow's CSS is imported from the bundle, never inline (CSP); colours
  only from tokens via `canvas.css`.
- TS types match the Rust model exactly; unknown fields are rejected by
  the server.

## Validation

- `workflows.test.ts` for every logic change; `make web-check`.
- Running page: create, connect, edit, delete, save, validate, publish;
  start a run and watch states update; open the step drawer; answer an
  intervention. Light/dark, keyboard, narrow width. Compare with Pencil.

## Deliverables

Pencil frames, logic with tests, components, and screenshots for the PR.

## References

- Skills: create-workflow-step, implement-ui-interactions, define-workflow
