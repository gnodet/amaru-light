// How each kind of ticket event reads on the timeline. Pure data; the
// Timeline component draws it.

import type { EffortSource, TicketEvent } from './api/types'
import { effortSourceLabel } from './effort'
import { size } from './format'
import { stateLabel } from './tickets'

export type EventTone =
  | 'state' // the ticket moved on
  | 'operator' // something the operator asked for
  | 'agent' // what the agent said
  | 'tool' // a tool the agent ran
  | 'bad' // a failure
  | 'guard' // the prompt-injection guard
  | 'quiet' // bookkeeping

export interface EventView {
  tone: EventTone
  /** Short name of the kind, shown for quiet events. */
  kind: string
  text: string
  /** Longer text shown under it: output, guidance, an error. */
  detail?: string
  /** Show `text` as code. */
  code?: boolean
  /** Fold `detail` away until opened. */
  fold?: boolean
  /** Render `text` as markdown instead of plain text. */
  markdown?: boolean
  /** Render `detail` as markdown instead of a code block. */
  markdownDetail?: boolean
  /** Hide this event from the timeline (merged into another). */
  hidden?: boolean
}

function str(value: unknown): string {
  if (typeof value === 'string') return value
  if (value === null || value === undefined) return ''
  return String(value)
}

function by(p: Record<string, unknown>): string {
  return p.by ? ` (from the ${str(p.by)})` : ''
}

/** "@me, @you" from a list of reviewer logins. */
function logins(value: unknown): string {
  return Array.isArray(value) ? value.map((l) => `@${str(l)}`).join(', ') : ''
}

/** "Some(Done)" from the daemon reads as "done". */
export function outcome(exit: unknown): string {
  const text = str(exit).replace(/^Some\((.*)\)$/, '$1')
  return !text || text === 'None' ? 'no result reported' : text.toLowerCase()
}

const GUARD_WHAT: Record<string, string> = {
  GUARD_ALLOWED: 'Let through by a human',
  GUARD_PASSED: 'Passed the guard',
  GUARD_REJECTED: 'Stopped by the guard',
  GUARD_ERROR: 'The guard could not run',
}

// One switch over every event kind: long, but flat and easy to scan.
export function describe(e: TicketEvent): EventView {
  const p = e.payload ?? {}
  const kind = e.kind.toLowerCase().replace(/_/g, ' ')
  const v = (tone: EventTone, text: string, extra: Partial<EventView> = {}): EventView => ({
    tone,
    kind,
    text,
    ...extra,
  })
  switch (e.kind) {
    case 'STATE':
      return v('state', `${p.from ? `${stateLabel(str(p.from))} → ` : ''}${stateLabel(str(p.to))}`)
    case 'CLAIMED':
      return v('state', `Claimed (${str(p.origin) || '?'})`)
    case 'UNBLOCKED':
      return v('state', `Unblocked, continues from ${stateLabel(str(p.to))}`)
    case 'CANCELLED':
      return v('bad', 'Cancelled by the operator')
    case 'REJECTED':
      return v('bad', `Approval rejected${by(p)}, the workflow stops`, {
        detail: str(p.comment) || undefined,
      })
    case 'GUIDANCE':
      return v('operator', `Guidance for the agent${by(p)}`, {
        detail: str(p.text),
        markdownDetail: true,
      })
    case 'AGENT_CHOSEN':
      return v(
        'state',
        p.from
          ? `Agent switched from ${str(p.from)} to ${str(p.agent)}${by(p)}`
          : `Agent: ${str(p.agent)}`,
      )
    case 'HOST_ASSIGNED':
      return v('state', `Runs on host ${str(p.host)}`)
    case 'AGENT_SWITCHED':
      return v(
        'quiet',
        `${str(p.to)} took over from ${str(p.from)} in a new session, starting from the commits so far`,
      )
    case 'GUIDANCE_DELIVERED':
      return v('quiet', 'Guidance given to the agent')
    case 'INTERRUPTED':
      return v(
        'quiet',
        p.for === 'skipped checks'
          ? 'Stopped the checks the operator skipped; the ticket goes on at the next poll'
          : 'Stopped the agent to give it the guidance; it resumes at the next poll',
      )
    case 'PUBLISH':
      return v(
        'operator',
        `Asked to publish the work${by(p)}: checks, then the branch and the pull request`,
      )
    case 'SKIP_CHECKS':
      return v('operator', `Asked to skip the checks${by(p)}`)
    case 'FORK_FIRST_CHANGED':
      return v(
        'operator',
        p.fork_first
          ? `Set to work on ${str(p.fork) || 'the fork'} first${by(p)}`
          : `Set to work upstream${by(p)}`,
      )
    case 'PROMOTE_REQUESTED':
      return v('operator', `Asked to promote the work upstream${by(p)}: the agent drafts the text`)
    case 'PROMOTED':
      return v(
        'state',
        `Promoted upstream: pull request #${str(p.upstream_pr)} replaces the fork's #${str(p.fork_pr)}${p.upstream_issue != null ? `, for issue #${str(p.upstream_issue)}` : ''}`,
      )
    case 'WAITING_FOR_SLOT': {
      if (typeof p.position === 'number' && typeof p.waiting === 'number') {
        const holders = Array.isArray(p.holders) ? p.holders.map(str) : []
        return v('quiet', `Waiting for a worker slot: ${ordinal(p.position)} of ${p.waiting}`, {
          detail: holders.length ? `Held by ${holders.join(', ')}` : undefined,
        })
      }
      // Events recorded before the queue named every busy ticket instead.
      const busy = Array.isArray(p.busy) ? p.busy.map(str) : []
      return v(
        'quiet',
        `Waiting for a worker slot${busy.length ? `, held by ${busy.join(', ')}` : ''}`,
      )
    }
    case 'WAITING_FOR_SIGN_IN':
      return v('bad', 'Waiting for the agent to be signed in', { detail: str(p.error) })
    case 'AGENT_SIGNED_OUT':
      return v('bad', `Agent ${str(p.agent)} is not signed in`, { detail: str(p.detail) })
    case 'CHECKS_SKIPPED':
      return v('quiet', 'Skipped the checks, as the operator asked')
    case 'REVIEW_STALLED': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v(
        'bad',
        `The same review feedback is still open after the last round${ids.length ? `: ${ids.join(', ')}` : ''}`,
      )
    }
    case 'FEEDBACK_LEFT_OPEN': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v('quiet', 'Left open: the agent did not answer it', {
        detail: ids.join(', '),
      })
    }
    case 'WAITING':
      return v('state', str(p.reason), { markdown: true })
    case 'AGENT_TEXT':
      return v('agent', str(p.text), { markdown: true })
    case 'SYSTEM_PROMPT':
      return v('quiet', 'System prompt', {
        detail: str(p.prompt),
        markdownDetail: true,
        fold: true,
      })
    case 'AGENT_PROMPT':
      return v('quiet', 'Prompt', { detail: str(p.prompt), markdownDetail: true, fold: true })
    case 'AGENT_RETRY':
      return v('quiet', `The agent CLI retries: ${str(p.notice)}`)
    case 'AGENT_TOOL': {
      const name = str(p.tool)
      const input = str(p.input)
      const output = str(p.output)
      const parts = [input, output].filter(Boolean)
      const detail = parts.length ? parts.join(`\n${'─'.repeat(40)}\n`) : undefined
      return v('tool', name, {
        code: true,
        detail,
        fold: !!detail,
      })
    }
    case 'AGENT_TOOL_RESULT':
      return v('tool', '', { detail: str(p.output), code: true, fold: true })
    case 'AGENT_TURN': {
      const turns = p.turns ? `, ${str(p.turns)} turns` : ''
      const cost = p.cost_usd ? `, $${Number(p.cost_usd).toFixed(2)}` : ''
      return v(p.error ? 'bad' : 'quiet', `Agent turn ended: ${outcome(p.exit)}${turns}${cost}`, {
        detail: p.error ? str(p.error) : undefined,
      })
    }
    case 'AGENT_SESSION':
      return v('quiet', `Agent session ${str(p.session)}`)
    case 'PROFILE_APPLIED': {
      const used = Array.isArray(p.resources)
        ? p.resources.map((r) => {
            const o = (r ?? {}) as Record<string, unknown>
            return `${str(o.id)} v${str(o.version)} (${str(o.kind)})`
          })
        : []
      const on = [
        str(p.runtime),
        p.model ? str(p.model) : null,
        p.account ? str(p.account) : 'default sign-in',
      ]
        .filter(Boolean)
        .join(' · ')
      return v('quiet', `Profile ${str(p.name) || str(p.profile)} (role ${str(p.role)}) on ${on}`, {
        detail: used.length ? `Resources: ${used.join(', ')}` : undefined,
      })
    }
    case 'CHECK_FAILED':
      return v('bad', `Check ${str(p.name)} failed (${str(p.exit)})`, {
        detail: str(p.output) || undefined,
        fold: str(p.output).split('\n').length > 12,
      })
    case 'ERROR':
      return v('bad', `Error${p.count ? ` (${str(p.count)} in a row)` : ''}`, {
        detail: str(p.error),
      })
    case 'SELF_REVIEW':
      return v(
        'agent',
        `Self-review: ${outcome(p.status)}${p.summary ? `. ${str(p.summary)}` : ''}`,
        { markdown: true },
      )
    case 'BRANCH_PUSHED': {
      const sha = str(p.sha)
      const short = sha ? ` (${sha.slice(0, 7)})` : ''
      return v(
        'quiet',
        `Pushed branch \`${str(p.branch)}\`${short} → ${p.new_pr ? 'opened' : 'updated'} PR #${str(p.pr)}`,
        { detail: str(p.pr_url) || undefined },
      )
    }
    case 'BRANCH_DELETED':
      return v(
        'quiet',
        p.gone_already
          ? `Merged branch \`${str(p.branch)}\` was already gone from ${str(p.repo)}`
          : `Deleted merged branch \`${str(p.branch)}\` from ${str(p.repo)}`,
      )
    case 'BRANCH_DELETE_DEFERRED':
      return v(
        'quiet',
        `Kept merged branch \`${str(p.branch)}\` on ${str(p.repo)}: a ticket still uses it`,
      )
    case 'BRANCH_DELETE_SKIPPED':
      return v(
        'quiet',
        `Kept merged branch \`${str(p.branch)}\` on ${str(p.repo)}: it has commits added since the merge`,
      )
    case 'BRANCH_DELETE_FAILED':
      return v(
        'quiet',
        p.will_retry
          ? `Could not delete merged branch \`${str(p.branch)}\` from ${str(p.repo)}; will try again`
          : `Could not delete merged branch \`${str(p.branch)}\` from ${str(p.repo)}; left it there`,
        { detail: str(p.error) || undefined },
      )
    case 'EFFORT_ASSESSED': {
      const level = str(p.level)
      const source = effortSourceLabel(str(p.source) as EffortSource)
      const reasons = Array.isArray(p.reasons) ? p.reasons.map(str).filter(Boolean) : []
      const phase = str(p.phase)
      const verb = phase === 'claim' ? 'set' : phase === 'review' ? 'for review' : 'assessed'
      const plan =
        p.plan_needed === true ? ', plan needed' : p.plan_needed === false ? ', no plan' : ''
      const failed = p.triage_failed ? ' · triage failed, using the default' : ''
      const ceiling = p.ceiling_applied ? ' · clamped to the ceiling' : ''
      return v('state', `Effort ${verb}: ${level} (from ${source})${plan}${failed}${ceiling}`, {
        detail: reasons.length ? reasons.join('\n') : undefined,
      })
    }
    case 'EFFORT_ESCALATED':
      return v('state', `Effort raised from ${str(p.from)} to ${str(p.to)}: ${str(p.signal)}`, {
        detail: str(p.reason) || undefined,
      })
    case 'PLAN_NEEDS_INPUT': {
      const questions = Array.isArray(p.questions) ? p.questions.map(str).filter(Boolean) : []
      return v('bad', 'The planner needs you to answer before it can plan', {
        detail: questions.length ? questions.join('\n') : undefined,
      })
    }
    case 'HANDOVER': {
      const to = str(p.to)
      // The plan phase gets a sentence; a custom graph step names its target.
      const text =
        to === '' || to === 'plan'
          ? 'Handed back to planning: the change needs design the plan did not foresee'
          : `Handed over to ${to}`
      return v('state', text, { detail: str(p.reason) || undefined })
    }
    case 'SESSION_LOST':
      return v('quiet', 'The agent session could not be resumed; started a new one')
    case 'LABEL_SKIPPED':
      return v('quiet', `Could not add the ${str(p.label)} label; going on without it`)
    case 'REACTION_SKIPPED':
      return v('quiet', `Could not react to ${str(p.feedback)}; going on without it`)
    case 'REVIEW_REREQUESTED':
      return v('quiet', `Re-requested a review from ${logins(p.reviewers)}`)
    case 'REVIEW_REREQUEST_SKIPPED':
      return v(
        'quiet',
        `Could not re-request a review from ${logins(p.reviewers)}; going on without it`,
        {
          detail: str(p.error) || undefined,
        },
      )
    case 'BUILD_CLEANED':
      return v('quiet', `Freed the build output of the worktree (${size(Number(p.bytes) || 0)})`)
    case 'BUILD_CLEAN_FAILED':
      return v('bad', 'Could not free the build output of the worktree', {
        detail: str(p.error) || undefined,
      })
    case 'CONTEXT_SKIPPED':
      return v('quiet', `Left ${str(p.what)} out of the agent's context`, {
        detail: str(p.error) || undefined,
      })
    case 'GUARD_PASSED': {
      const what = str(p.what) || str(p.input) || 'text'
      return v('quiet', `${GUARD_WHAT[e.kind]}: ${what}`)
    }
    case 'GUARD_ALLOWED':
    case 'GUARD_REJECTED':
    case 'GUARD_ERROR': {
      const what = str(p.what) || str(p.input) || 'text'
      const reason = str(p.why) || str(p.error)
      return v(
        e.kind === 'GUARD_REJECTED' || e.kind === 'GUARD_ERROR' ? 'bad' : 'guard',
        `${GUARD_WHAT[e.kind] ?? e.kind}: ${what}`,
        { detail: reason || undefined },
      )
    }
    default:
      return v('quiet', '', { detail: JSON.stringify(p), code: true })
  }
}

/** `1st`, `2nd`, `3rd`, `4th`, … `11th`, `21st`. */
export function ordinal(n: number): string {
  const tens = n % 100
  if (tens >= 11 && tens <= 13) return `${n}th`
  const suffix = ['th', 'st', 'nd', 'rd'][n % 10] ?? 'th'
  return `${n}${suffix}`
}
