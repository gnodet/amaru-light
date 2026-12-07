---
name: improve-observability
description: Make Amaru Light's behaviour easier to see and diagnose with the infrastructure it has — ticket and run events (Store::event, run_event, SCREAMING_SNAKE_CASE kinds), daemon log lines, reasons posted on issues, the ticket timeline and run monitor on the web page, and doctor checks. Use when a stop, wait, retry or decision is hard to explain from the page or logs, or when adding events to a new feature. Not for adding a metrics or tracing stack without an agreed design (raise it with review-architecture first).
---

# Improve observability

## Purpose

An operator who was away for a day should be able to tell, from the page
and the issue, what each ticket did, why it stopped and what to do next.

## Context and prerequisites

What exists (no metrics or tracing library is in use):

| Signal | Where | Read by |
| --- | --- | --- |
| Ticket events | `Store::event` (`src/db.rs`), `Job::event` | `amaru status <id>`, `/api/tickets/{id}/events`, ticket timeline (`web/src/lib/events.ts`, `features/tickets/timeline.tsx`) |
| Run/step events | `Store::run_event`; `Job::event` while a step runs | run monitor, step drawer |
| Daemon log | `scheduler::log`, `Job::log` (stderr, timestamped) | the operator's terminal or container logs |
| Reasons on the issue | `blocked(...)` reasons, `Job::block` | the issue on GitHub/Jira |
| Ticket fields | `reason`, `summary`, `assumptions`, `fix_rounds`... | ticket page |
| Health | `amaru doctor`, `/api/health`, sign-in status | operator |
| Agent stream | `AgentEvent` (`Text`, `Tool`, `Retry`) | live output on the page |

## Procedure

1. **Name the question** the operator cannot answer today ("why did this
   ticket wait 3 hours?").
2. **Choose the signal**: an event for anything that changes state or
   explains a decision; a log line for daemon-level progress; an issue
   comment only for stops and requests a person must act on.
3. **Events** — a `SCREAMING_SNAKE_CASE` kind; a JSON payload with ids
   and the facts needed to explain it (node, attempt, why, counts), never
   secrets or whole prompts. Emit it after the state it describes is
   saved. Reuse an existing kind when it means the same thing.
4. **Show it** — map the kind in `web/src/lib/events.ts` (label, tone,
   text) and test the mapping in `events.test.ts`.
5. **Reasons** — write blocked reasons as instructions to a person: what
   happened, what to do.
6. **Doctor** — when a failure comes from setup (a tool, a token, a sign-in),
   add a check to `amaru doctor` (`src/bin/amaru.rs`).

## Architectural constraints

- No new telemetry dependency, exporter or network call without a design
  agreed with the user.
- No secrets, tokens or full issue bodies in events or logs.
- Events are part of the page's contract; renaming a kind needs the web
  mapping changed in the same commit.
- Logging must not change behaviour or hold locks across `await`.

## Validation

- Tests assert the event is emitted with its payload (lifecycle or graph
  tests) and that the web mapping renders it.
- `make check`, `make web-check`; the event shows in the timeline or
  monitor of a live run.

## Deliverables

Events/log lines/reasons added, their web mapping, tests, and a note in
the PR of which operator question they answer.

## References

- Skills: debug-agent-execution, recover-workflow-run, review-architecture
