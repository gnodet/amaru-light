# The engine model

The rules every workflow, agent and runtime skill relies on. They are
written from the code; when this page and the code disagree, the code wins
and this page is fixed in the same change. The prose version is
[docs/architecture.md](../../../docs/architecture.md), sections "Principles"
and "Project workflows".

## Who owns what

| Owner | Owns | Never does |
| --- | --- | --- |
| **Engine** (`src/lifecycle/graph.rs`, `src/workflow/plan.rs`) | Which step runs next, step and run status, retries, visits, joins, cancellation, the ticket state that mirrors a step | Writes code, interprets prose |
| **Workflow definition** (`src/workflow/model.rs`) | The graph: nodes, edges, contracts, outputs, policies | Runs anything; it is data, stored as JSON in a version |
| **Step executor** (`src/lifecycle/graph/agent.rs`, `human.rs`, `system.rs`) | Doing one step and returning an `Exec` (`Ended(Outcome)`, `Wait`, `Yield`) | Picks the next step, writes run status |
| **Agent** (a CLI session driven by `src/agent/`) | The implementation inside the step's contract: inspect, plan, code, test, commit | Pushes, opens pull requests, merges, switches branches, changes issues, picks the next step |
| **Person** (through an intervention) | Approvals, forms, essential answers, unblocking | Edits run state directly |

The agent reports an outcome in `.amaru/result.json`; the engine validates
it against the step and decides. Nothing is scraped from the agent's prose.

## Definition versus execution

| Definition (authoring) | Execution (monitoring) |
| --- | --- |
| `Workflow`, `Version` in `src/workflow/records.rs` | `Run`, `StepRun`, `Intervention` in the same file |
| Tables `workflows`, `workflow_versions`, `project_workflows` | Tables `workflow_runs`, `step_runs`, `interventions`, plus `events.run_id`/`step_id` |
| Edited as a draft, checked by `src/workflow/validate.rs`, frozen when published | Pins the version it started with; later edits never change it |
| API `/api/workflows/...`, `/api/projects/workflows` | API `/api/runs/...`, `/api/tickets/{id}/runs`, `/api/interventions/...` |
| Web: `designer-page.tsx`, `node-drawer.tsx`, `edge-drawer.tsx` | Web: `monitor-page.tsx`, `step-drawer.tsx`, `intervention-form.tsx` |

Never let a run read the current draft, and never let a definition edit
touch a run.

## Nodes and outcomes

Node kinds (`NodeKind`): `agent`, `human`, `system`, `condition`, `fork`,
`join`, `terminal`. `condition`, `fork`, `join` and `terminal` are instant:
the planner settles them without a worker or a person.

Every step ends with an `OutcomeKind`: `completed`, `needs_input`, `blocked`,
`failed`, `handover`, or `cancelled` (engine only). Each non-cancelled kind
follows the edges whose `on` matches it (`EdgeOn`). A condition's edges carry
a condition over earlier outputs: either a `when` predicate
(`src/workflow/predicate.rs`), data and never code, or a `cel` expression (a
CEL string, evaluated, not arbitrary code); the one edge without `when` or
`cel` is the default.

System actions (`SystemAction`): `run_checks`, `self_review`, `publish`,
`await_review`, `address_review`, `post_analysis`. `publish`,
`await_review` and `address_review` touch the pull request and may never sit
on a parallel branch (`is_exclusive`). What a system action reports to
conditions is `SystemAction::outputs`.

## Invariants

1. **The planner is pure.** `plan::advance`, `plan::start` and
   `plan::eligible` do no IO. They return an `Advance`, which the store
   applies in one transaction.
2. **Store before side effect.** Each transition is saved before the next
   side effect; side effects are idempotent. A restart re-runs an
   interrupted step (`Store::requeue_running`).
3. **One step at a time per ticket.** Parallel branches run one after the
   other in the ticket's job. A worker slot is held for agent work and for
   local checks (`ProjectSettings::ticket_uses_worker`); `Exec::Yield` hands
   the step back to the scheduler when the slot the job holds does not
   match. At a step change the job also stops when a waiting ticket nearer
   done outranks the new step, and the scheduler starts it again there.
4. **Versions are immutable once published.** Change a workflow by saving a
   new draft and publishing it.
5. **Agent results are validated, then challenged.** A report that does not
   fit (missing required output, handover to an undeclared step, a blocker
   the daemon handles) goes back to the agent with `prompts/step_challenge.md`
   up to `MAX_CHALLENGES` times, then the step fails with the reason.
6. **Every stop is explained on the ticket.** A blocked ticket gets its
   reason posted on the issue.
7. **Typed data.** Model and settings structs use `deny_unknown_fields`;
   an unknown key fails instead of being ignored.

## Two result contracts

| | Built-in pipeline | Workflow agent step |
| --- | --- | --- |
| Shape | `Report` (`src/contract.rs`, `INSTRUCTIONS`) | `StepReport` with `"contract": 2` (`INSTRUCTIONS_V2`) |
| Status | `done`, `blocked`, `needs_clarification` | `completed`, `needs_input`, `blocked`, `failed`, `handover` |
| Extra | `replies` | `outputs`, `artifacts`, `questions` (`essential`), `handover` |

`StepReport::legacy` maps a step report to a `Report` so the same blocker
rules (`objection`) judge both. Changing either shape changes what every
installed agent is told: treat it as a public contract.

## Handover, questions and interventions

- **Step completion**: outcome `completed`; the `completed` edges are taken.
- **Agent handover**: outcome `handover` with `handover.to` naming an agent
  step reachable by a `handover` edge of this node. The target step gets
  `from_step`, and its prompt gets the reason and context
  (`Job::handed_over`).
- **No edge for the outcome**: a blocked step, a step failed after its
  `max_attempts`, or an essential question with no matching edge suspends
  the run (`Advance::suspend`, run status `suspended`) and opens an
  intervention.
- **Human intervention**: an `Intervention` of kind `approval`, `input`,
  `question` (an essential question) or `unblock` (a blocked or failed
  step). The ticket blocks with the reason on the issue; an answer on the
  web page, or removing the blocked label, resumes the run
  (`src/lifecycle/graph/human.rs`). Non-essential questions are posted on
  the issue and the run goes on.

## Agents, roles and profiles

An agent key is a runtime name from the daemon file (`claude`, `codex`, ...)
or `profile:<id>` (`src/agents.rs`, `AgentKey`). A profile binds a role, a
runtime, a model, an account and resources. A turn under a profile gets the
role text and active instructions/playbooks in its prompt, and skills and
knowledge as files under `.amaru/context/` (`src/lifecycle/profile.rs`). A
running session keeps the role and resource versions it started with
(`SessionPin`). These Amaru "skill" resources are data the daemon gives its
agents; they are not the skills in this directory.

## What does not exist yet

Check before you build on these; none is in the code today:

- Workflows across projects or repositories, project groups, runs that span
  tickets. A run belongs to one ticket of one project. The only links
  between projects are `tickets_from` (a project that takes its issues from
  another repository) and issue dependencies (`depends on #N`,
  `blocked by #N`, `src/forge/mod.rs`).
- Metrics or traces. Observability is the per-ticket event log, stderr
  lines from `scheduler::log`, and the web page.
- A plugin interface for agent drivers outside the binary.
