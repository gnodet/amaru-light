// How each kind of ticket event reads on the timeline. Pure data; the
// Timeline component draws it.

import type { EffortSource, TicketEvent } from './api/types'
import { effortSourceLabel } from './effort'
import { size, zonedTime } from './format'
import { DECISION, limitMessage, limitText, stateLabel } from './tickets'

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

/** What a review round counted against `review.max_rounds` was about. */
const ROUND_KINDS: Record<string, string> = {
  review: 'review comments',
  check: 'failing checks',
  conflict: 'a merge conflict',
}

function roundCounted(p: Record<string, unknown>): string {
  const kinds = Array.isArray(p.kinds) ? p.kinds.map((k) => ROUND_KINDS[str(k)] ?? str(k)) : []
  const about = kinds.length ? `: ${kinds.join(', ')}` : ''
  return `Review round ${str(p.round)} counted${about}`
}

/** What a person decided about a note in an approval. */
function followUp(p: Record<string, unknown>): string {
  const asked = `from the ${str(p.by)}`
  if (p.to === 'issue') return `Opened ${str(p.issue)} for a review note, ${asked}`
  if (p.to === 'fix') return `Asked to fix a review note, ${asked}`
  return `Dismissed a review note, ${asked}`
}

function str(value: unknown): string {
  if (typeof value === 'string') return value
  if (value === null || value === undefined) return ''
  return String(value)
}

function by(p: Record<string, unknown>): string {
  return p.by ? ` (from the ${str(p.by)})` : ''
}

/** The feedback that unblocking let past the guard. */
function letThrough(item: unknown): string | undefined {
  if (typeof item !== 'object' || item === null) return undefined
  const { feedback, author } = item as Record<string, unknown>
  return `Lets ${str(feedback)} by ${str(author)} past the guard`
}

/** What a reviewer wrote, with its comments on lines after the text. */
function review(p: Record<string, unknown>): string {
  const comments = Array.isArray(p.comments) ? (p.comments as Record<string, unknown>[]) : []
  const lines = (c: Record<string, unknown>) =>
    c.start_line ? `${str(c.start_line)}-${str(c.line)}` : str(c.line)
  const listed = comments.map((c) => `### \`${str(c.path)}:${lines(c)}\`\n\n${str(c.body)}`)
  return [str(p.text), ...listed].join('\n\n')
}

/** "@me, @you" from a list of reviewer logins. */
function logins(value: unknown): string {
  return Array.isArray(value) ? value.map((l) => `@${str(l)}`).join(', ') : ''
}

/** "#1 and #2" from a list of issue numbers. */
function issues(value: unknown): string {
  return Array.isArray(value) ? value.map((n) => `#${str(n)}`).join(' and ') : ''
}

/** "Some(Done)" from the daemon reads as "done". */
export function outcome(exit: unknown): string {
  const text = str(exit).replace(/^Some\((.*)\)$/, '$1')
  return !text || text === 'None' ? 'no result reported' : text.toLowerCase()
}

const requestLine = (r: Record<string, unknown>) =>
  `${str(r.method)} ${str(r.host)}${str(r.path)}`.trim()

/** The log lines and requests of a plugin, one per line. */
function pluginRun(p: Record<string, unknown>): string {
  const sent = Array.isArray(p.requests) ? (p.requests as Record<string, unknown>[]) : []
  const log = Array.isArray(p.log) ? p.log.map(str) : []
  const requests = sent.map((r) => `${requestLine(r)}: ${str(r.status) || str(r.error)}`)
  return [...log, ...requests, str(p.said)].filter(Boolean).join('\n')
}

const VERDICT: Record<string, string> = {
  approve: 'approved',
  request_changes: 'asked for changes',
  comment: 'commented',
}

const GUARD_WHAT: Record<string, string> = {
  GUARD_ALLOWED: 'Let through by a human',
  GUARD_PASSED: 'Passed the guard',
  GUARD_REJECTED: 'Stopped by the guard',
  GUARD_ERROR: 'The guard could not run',
}

// One switch over every event kind: long, but flat and easy to scan.
export function describe(e: TicketEvent, zone: string): EventView {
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
    case 'CREATED': {
      // A discussion's opening message from the user: shown like guidance, not
      // folded away as bookkeeping. The title is the question, the topic detail.
      const title = str(p.title)
      return v('operator', title ? `Started the discussion: ${title}` : 'Started the discussion', {
        detail: str(p.topic) || undefined,
        markdownDetail: true,
      })
    }
    case 'UNBLOCKED':
      return v('state', `Unblocked${by(p)}, continues from ${stateLabel(str(p.to))}`, {
        detail: letThrough(p.let_through),
      })
    case 'RESOLVED':
      // Resolving a discussion is a deliberate close, like a state change: it
      // belongs in the timeline, not folded into the quiet default tone.
      return v('state', `Resolved${by(p)}`)
    case 'REOPENED':
      return v('state', `Reopened${by(p)}`)
    case 'CANCELLED':
      return p.by === 'adoption'
        ? v('state', 'The review ended: a ticket adopted the pull request')
        : v('bad', 'Cancelled by the operator')
    case 'ADOPTED_FROM_REVIEW': {
      const n = Number(p.findings) || 0
      const findings = n === 1 ? '1 finding' : `${n} findings`
      return v('state', `Adopted from the review in ticket ${str(p.review)}, with ${findings}`)
    }
    case 'REJECTED':
      return v('bad', `Approval rejected${by(p)}, the workflow stops`, {
        detail: str(p.comment) || undefined,
      })
    case 'FEEDBACK_REPLACED':
      return v(
        'operator',
        `Guidance takes the place of ${str(p.feedback)} by ${str(p.author)}${by(p)}`,
      )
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
    case 'FORK_PR_MERGED':
      return v(
        'bad',
        `Pull request ${str(p.repo)}#${str(p.pr)} was merged inside the fork, which takes nothing upstream: press Promote, and reset the fork's base branch to upstream's`,
      )
    case 'FORK_ISSUE_NOT_CLOSED':
      return v(
        'bad',
        `Could not close the fork issue ${str(p.issue)} after the merge upstream: close it by hand`,
        { detail: str(p.error) || undefined },
      )
    case 'FORK_PR_NOT_CLOSED':
      return v('bad', `Could not close the fork's pull request ${str(p.pr)}: it is still open`, {
        detail: str(p.error) || undefined,
      })
    case 'WAITING_FOR_SLOT': {
      if (typeof p.position === 'number' && typeof p.waiting === 'number') {
        const holders = Array.isArray(p.holders) ? p.holders.map(str) : []
        const held = holders.length ? `Held by ${holders.join(', ')}` : undefined
        const paused =
          p.paused === true ? 'The daemon is paused: no step starts until it is resumed' : undefined
        return v('quiet', `Waiting for a worker slot: ${ordinal(p.position)} of ${p.waiting}`, {
          detail: [paused, held].filter(Boolean).join('. ') || undefined,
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
    case 'AGENT_LIMITED': {
      const limit = {
        name: str(p.account),
        message: str(p.message),
        resets_at: p.resets_at ? str(p.resets_at) : null,
        until: str(p.until),
      }
      const at = Date.parse(e.at)
      return v('state', limitText(limit, zone, at), {
        detail: limitMessage(limit, zone, at) || undefined,
      })
    }
    case 'GUIDANCE_TAKEN_BACK':
      return v('quiet', 'The guidance waits for the next turn: the agent may not have acted on it')
    case 'CHECKS_SKIPPED':
      return v('quiet', 'Skipped the checks, as the operator asked')
    case 'REVIEW_STALLED': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v(
        'bad',
        `The same review feedback is still open after the last round${ids.length ? `: ${ids.join(', ')}` : ''}`,
      )
    }
    case 'ROUND_WAITS': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      const until = zonedTime(str(p.until), zone, Date.parse(e.at))
      const who =
        p.author === true
          ? 'the author to finish answering and pushing'
          : 'reviewers to finish commenting'
      return v('quiet', `The review round waits for ${who}, until ${until}`, {
        detail: ids.join(', '),
      })
    }
    case 'FEEDBACK_LEFT_OPEN': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v('quiet', 'Left open: the agent did not answer it', {
        detail: ids.join(', '),
      })
    }
    case 'CI_RERUN':
      return v('quiet', 'CI failed: asked GitHub to run the failed jobs once more', {
        detail: `Run ${str(p.run)} on ${str(p.commit).slice(0, 7)}`,
      })
    case 'CI_RERUN_FAILED':
      return v('quiet', 'Could not ask GitHub to run the failed CI jobs again yet: still trying', {
        detail: str(p.error),
      })
    case 'CI_RERUN_SKIPPED':
      return v('quiet', 'Could not re-run the failed CI jobs: the agent looks at them at once', {
        detail: str(p.error),
      })
    case 'NOTICE_SKIPPED':
      return v('quiet', `Skipped a notice of ${logins([p.author])}: ${str(p.says)}`, {
        detail: str(p.feedback),
      })
    case 'REVIEW_DECISION':
      return v(
        'state',
        `Review: ${stateLabel(DECISION[p.to as keyof typeof DECISION] ?? str(p.to))}${
          p.outdated ? ', for an older commit' : ''
        }`,
      )
    case 'FOLLOW_UPS_KEPT': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v('quiet', 'Kept review notes that ask for no change as possible follow-ups', {
        detail: ids.join(', '),
      })
    }
    case 'FOLLOW_UP':
      return v('operator', followUp(p), { detail: str(p.url) || str(p.feedback) })
    case 'FEEDBACK_IGNORED': {
      const ids = Array.isArray(p.feedback) ? p.feedback.map(str) : []
      return v('quiet', `Ignored feedback from ${logins(p.authors)}: not in review.reviewers`, {
        detail: ids.join(', '),
      })
    }
    case 'ISSUE_COMMENTS_IGNORED': {
      const list = str(p.list) || 'review.reviewers'
      const who =
        Array.isArray(p.authors) && p.authors.length ? logins(p.authors) : 'a deleted account'
      return v(
        'quiet',
        `Left comments from ${who} on ${str(p.on)} out of the agent's context: not the reporter or an assignee of the ticket's issue, or in ${list}`,
        { detail: Array.isArray(p.comments) ? p.comments.map(str).join(', ') : undefined },
      )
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
        // `true` says only that it failed: the next entry has the message.
        detail: typeof p.error === 'string' ? p.error : undefined,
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
      if (p.offline)
        return v('quiet', 'No connection; the ticket goes on by itself once it is back', {
          detail: str(p.error),
        })
      return v('bad', `Error${p.count ? ` (${str(p.count)} in a row)` : ''}`, {
        detail: str(p.error),
      })
    case 'REST_ENDED':
      return v('state', `New ${str(p.by)}: trying again now`)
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
    case 'STACK_CONFLICT':
      return v('bad', 'The dependencies it builds on conflict with each other', {
        detail: str(p.reason) || undefined,
      })
    case 'PARENTS_MERGED': {
      const files = Array.isArray(p.files) ? p.files.map((f) => `\`${str(f)}\``).join(', ') : ''
      const how = p.by === 'memory' ? 'Git remembered the resolution' : 'the agent resolved them'
      const text = `Merged the conflicting dependencies ${issues(p.parents)}: ${how}`
      // The agent committed the merge but did not report it done.
      const doubt = str(p.summary)
      if (doubt) {
        const status = str(p.status).replaceAll('_', ' ')
        return v('agent', `${text}, and reported ${status || 'doubts'}`, {
          detail: files ? `${doubt}\n\nFiles: ${files}` : doubt,
        })
      }
      return v('quiet', text, { detail: files || undefined })
    }
    case 'MERGE_TURN_FAILED':
      return v('bad', 'The agent could not merge the conflicting dependencies', {
        detail: str(p.reason) || undefined,
      })
    case 'INTEGRATION_REBUILT': {
      const tip = str(p.tip)
      const short = tip ? ` at ${tip.slice(0, 7)}` : ''
      return v('quiet', `Rebuilt the integration branch on ${issues(p.parents)}${short}`)
    }
    case 'PARENT_MERGED':
      return v('quiet', `${issues(p.merged)} merged; still builds on ${issues(p.left)}`)
    case 'PARENTS_CHANGED': {
      const added = issues(p.added)
      const removed = issues(p.removed)
      const changes = [added && `added ${added}`, removed && `removed ${removed}`].filter(Boolean)
      const now = issues(p.parents)
      return v(
        'quiet',
        `The issue's dependencies changed (${changes.join(', ')}); ${now ? `now builds on ${now}` : 'no dependency is left to build on'}`,
      )
    }
    case 'PARENT_TIP':
      return v('quiet', `Builds on commit ${str(p.tip).slice(0, 7)} of ${str(p.base)}`)
    case 'RETARGETED':
      return v(
        'quiet',
        `Moved the pull request from \`${str(p.from)}\` to \`${str(p.to)}\`${p.because ? `: ${str(p.because)}` : ''}`,
      )
    case 'TURN_RESUMED_AFTER_RESTART':
      return v('quiet', 'A restart cut the last agent turn off; resuming its session')
    case 'EFFORT_ASSESSED': {
      const level = str(p.level)
      const source = effortSourceLabel(str(p.source) as EffortSource)
      const reasons = Array.isArray(p.reasons) ? p.reasons.map(str).filter(Boolean) : []
      const phase = str(p.phase)
      // A person sets the effort from the claim or from the page (`endpoint`);
      // triage assesses it; the review phase reports its own read of the change.
      const verb =
        phase === 'claim' || phase === 'endpoint'
          ? 'set'
          : phase === 'review'
            ? 'for review'
            : 'assessed'
      const plan =
        p.plan_needed === true ? ', plan needed' : p.plan_needed === false ? ', no plan' : ''
      const failed = p.triage_failed
        ? p.source === 'user'
          ? ' · triage failed, keeping the level a person set'
          : ' · triage failed, using the default'
        : ''
      const ceiling = p.ceiling_applied ? ' · clamped to the ceiling' : ''
      const skipped = phase === 'review' && p.skipped ? ' · review skipped as trivial' : ''
      return v(
        'state',
        `Effort ${verb}: ${level} (from ${source})${plan}${failed}${ceiling}${skipped}`,
        {
          detail: reasons.length ? reasons.join('\n') : undefined,
        },
      )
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
    case 'PLAN_WRITTEN':
      return v('state', 'Wrote the plan', {
        detail: str(p.summary) || undefined,
        markdownDetail: true,
      })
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
      if (p.offline) return v('quiet', `Could not add the ${str(p.label)} label: no connection`)
      return v('quiet', `Could not add the ${str(p.label)} label; going on without it`)
    case 'REACTION_SKIPPED':
      return v('quiet', `Could not react to ${str(p.feedback)}; going on without it`)
    case 'REVIEW_WRITTEN':
      return v(
        'agent',
        `${str(p.name)} ${VERDICT[str(p.verdict)] ?? 'reviewed'}: ${str(p.summary)}`,
        { detail: review(p) || undefined, markdownDetail: true, fold: true },
      )
    case 'REVIEW_ROUND_COUNTED':
      return v('quiet', roundCounted(p))
    case 'REVIEW_DIRECTED':
      return v('quiet', 'The directions are for every reviewer', { hidden: true })
    case 'ROUND_REQUESTED':
      if (p.because === 'claim' || p.because === 'closed')
        return v('quiet', 'A review round starts', { hidden: true })
      return v(
        'state',
        p.because === 'request'
          ? 'Asked for another review'
          : p.because === 'replies'
            ? 'The author answered the review'
            : 'New commits to review',
      )
    case 'REVIEW_STARTED':
      return v('quiet', 'Reading the pull request', { hidden: true })
    case 'REVIEW_READY':
      return v('quiet', 'Every reviewer is done', { hidden: true })
    case 'REVIEW_POSTING':
      return v('quiet', 'Posting the review', { hidden: true })
    case 'REVIEW_POSTED':
      return v(
        'state',
        `Posted the review of round ${str(p.round)}: ${VERDICT[str(p.verdict)] ?? 'reviewed'}`,
      )
    case 'REVIEW_HELD_BACK':
      return v(
        'bad',
        `${str(p.name)}'s review holds the value of ${str(p.secret)}, so it was not posted: replace that secret`,
      )
    case 'SECRET_REDACTED': {
      const names = Array.isArray(p.secrets) ? p.secrets.map(str) : []
      const which = names.length > 1 ? 'those secrets' : 'that secret'
      return v(
        'bad',
        `Kept the value of ${names.join(', ')} out of what it posted (${str(p.where)}): replace ${which}`,
      )
    }
    case 'REVIEW_VERDICT_REFUSED':
      return v('quiet', 'GitHub did not take the verdict; posted the review as a comment', {
        detail: str(p.error) || undefined,
      })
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
    case 'BUILD_CLEANED': {
      // A size that could not be measured is unknown, never 0 B.
      const freed = typeof p.bytes === 'number' ? size(p.bytes) : 'size unknown'
      const on = str(p.host) ? ` on ${str(p.host)}` : ''
      return v('quiet', `Freed the build output of the worktree${on} (${freed})`)
    }
    case 'BUILD_CLEAN_FAILED':
      return v(
        'bad',
        `Could not free the build output of the worktree${str(p.host) ? ` on ${str(p.host)}` : ''}`,
        {
          detail: str(p.error) || undefined,
        },
      )
    case 'CONTEXT_SKIPPED':
      return v('quiet', `Left ${str(p.what)} out of the agent's context`, {
        detail: str(p.error) || undefined,
      })
    case 'PLUGIN_WROTE':
      return v('quiet', `The plugin ${str(p.plugin)} sends a request that may change something`, {
        detail: requestLine((p.request ?? {}) as Record<string, unknown>) || undefined,
        code: true,
      })
    case 'PLUGIN_HELD':
      return v(
        'guard',
        `Kept what the plugin ${str(p.plugin)} reported, until a person lets it through`,
      )
    case 'PLUGIN_RAN':
      return v('tool', `Ran the plugin ${str(p.plugin)} ${str(p.version)}`, {
        detail: pluginRun(p) || undefined,
        code: true,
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
