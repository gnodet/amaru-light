import { expect, it } from 'vitest'
import { describe, ordinal, outcome } from './events'

const event = (kind: string, payload: Record<string, unknown>) => ({
  id: 1,
  at: '2026-12-01T10:00:00Z',
  kind,
  payload,
})

it('reads state changes', () => {
  const v = describe(event('STATE', { from: 'QUEUED', to: 'PREPARING' }))
  expect(v.tone).toBe('state')
  expect(v.text).toBe('queued → preparing')
})

it('names the host a ticket was assigned to', () => {
  const v = describe(event('HOST_ASSIGNED', { host: 'build-mac' }))
  expect(v).toMatchObject({ tone: 'state', text: 'Runs on host build-mac' })
  expect(v.hidden).toBeUndefined()
})

it('shows tool name and folds input', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash', input: 'cargo test\n--workspace' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', fold: true, code: true })
  expect(v.detail).toBe('cargo test\n--workspace')
})

it('shows tool name without input', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', code: true })
  expect(v.detail).toBeUndefined()
})

it('shows tool with input and output', () => {
  const v = describe(event('AGENT_TOOL', { tool: 'Bash', input: 'ls -la', output: 'file.txt' }))
  expect(v).toMatchObject({ tone: 'tool', text: 'Bash', fold: true, code: true })
  expect(v.detail).toContain('ls -la')
  expect(v.detail).toContain('file.txt')
})

it('shows system and agent prompts as visible foldable events', () => {
  const sys = describe(event('SYSTEM_PROMPT', { prompt: 'You are a helpful engineer.' }))
  expect(sys).toMatchObject({
    tone: 'quiet',
    text: 'System prompt',
    fold: true,
    markdownDetail: true,
  })
  expect(sys.detail).toBe('You are a helpful engineer.')
  const user = describe(event('AGENT_PROMPT', { prompt: 'Fix the bug.' }))
  expect(user).toMatchObject({ tone: 'quiet', text: 'Prompt', fold: true, markdownDetail: true })
  expect(user.detail).toBe('Fix the bug.')
})

it('handles legacy AGENT_TOOL_RESULT events from early-access', () => {
  const v = describe(event('AGENT_TOOL_RESULT', { output: 'some output' }))
  expect(v.tone).toBe('tool')
  expect(v.detail).toBe('some output')
  expect(v.fold).toBe(true)
})

it('shows a rejected approval with its comment', () => {
  const v = describe(event('REJECTED', { by: 'web', comment: 'Not this way' }))
  expect(v).toMatchObject({
    tone: 'bad',
    text: 'Approval rejected (from the web), the workflow stops',
    detail: 'Not this way',
  })
  expect(describe(event('REJECTED', { by: 'web', comment: '' })).detail).toBeUndefined()
})

it('describes the guard and sign-in events', () => {
  expect(describe(event('GUARD_REJECTED', { what: 'issue body', why: 'injection' }))).toMatchObject(
    { tone: 'bad', text: 'Stopped by the guard: issue body', detail: 'injection' },
  )
  expect(describe(event('AGENT_SIGNED_OUT', { agent: 'claude', detail: 'x' })).tone).toBe('bad')
  expect(describe(event('AGENT_RETRY', { notice: 'rate limited' })).text).toContain('rate limited')
})

it('keeps GUARD_PASSED quiet so the verbose switch hides it', () => {
  expect(describe(event('GUARD_PASSED', { what: 'issue body' }))).toMatchObject({
    tone: 'quiet',
    text: 'Passed the guard: issue body',
  })
  // The other guard events stay loud enough to show by default.
  expect(describe(event('GUARD_ALLOWED', { what: 'issue body' })).tone).toBe('guard')
  expect(describe(event('GUARD_ERROR', { what: 'issue body', error: 'oom' })).tone).toBe('bad')
})

it('describes context left out of a turn', () => {
  const v = describe(event('CONTEXT_SKIPPED', { what: 'referenced issue #2', error: 'Not Found' }))
  expect(v).toMatchObject({
    tone: 'quiet',
    text: "Left referenced issue #2 out of the agent's context",
    detail: 'Not Found',
  })
})

it('marks agent text for markdown rendering', () => {
  const v = describe(event('AGENT_TEXT', { text: '## Summary\n\nDone.' }))
  expect(v.tone).toBe('agent')
  expect(v.text).toBe('## Summary\n\nDone.')
  expect(v.markdown).toBe(true)
})

it('marks guidance detail for markdown rendering', () => {
  const v = describe(event('GUIDANCE', { text: 'Fix the **bug** in `main.rs`', by: 'operator' }))
  expect(v.tone).toBe('operator')
  expect(v.detail).toBe('Fix the **bug** in `main.rs`')
  expect(v.markdownDetail).toBe(true)
})

it('marks self-review for markdown rendering', () => {
  const v = describe(event('SELF_REVIEW', { status: 'Some(Done)', summary: 'All tests pass' }))
  expect(v.tone).toBe('agent')
  expect(v.markdown).toBe(true)
})

it('renders AGENT_PROMPT detail as markdown', () => {
  const v = describe(event('AGENT_PROMPT', { prompt: '## Step\n\nDo the thing.' }))
  expect(v.text).toBe('Prompt')
  expect(v.detail).toBe('## Step\n\nDo the thing.')
  expect(v.markdownDetail).toBe(true)
  expect(v.fold).toBe(true)
})

it('renders SYSTEM_PROMPT detail as markdown', () => {
  const v = describe(event('SYSTEM_PROMPT', { prompt: '# Role\n\nYou are an agent.' }))
  expect(v.text).toBe('System prompt')
  expect(v.detail).toBe('# Role\n\nYou are an agent.')
  expect(v.markdownDetail).toBe(true)
  expect(v.fold).toBe(true)
})

it('describes a new branch push', () => {
  const v = describe(
    event('BRANCH_PUSHED', {
      branch: 'amaru/1-fix-bug',
      pr: 42,
      pr_url: 'https://github.com/owner/repo/pull/42',
      new_pr: true,
      sha: 'abc1234def5678',
    }),
  )
  expect(v.tone).toBe('quiet')
  expect(v.text).toBe('Pushed branch `amaru/1-fix-bug` (abc1234) → opened PR #42')
  expect(v.detail).toBe('https://github.com/owner/repo/pull/42')
})

it('describes an updated branch push', () => {
  const v = describe(
    event('BRANCH_PUSHED', {
      branch: 'amaru/1-fix-bug',
      pr: 42,
      pr_url: 'https://github.com/owner/repo/pull/42',
      new_pr: false,
      sha: 'abc1234def5678',
    }),
  )
  expect(v.tone).toBe('quiet')
  expect(v.text).toBe('Pushed branch `amaru/1-fix-bug` (abc1234) → updated PR #42')
})

it('describes what happened to a merged branch', () => {
  const at = { repo: 'bot/app', branch: 'amaru/1-fix-bug' }
  expect(describe(event('BRANCH_DELETED', { ...at, gone_already: false })).text).toBe(
    'Deleted merged branch `amaru/1-fix-bug` from bot/app',
  )
  expect(describe(event('BRANCH_DELETED', { ...at, gone_already: true })).text).toBe(
    'Merged branch `amaru/1-fix-bug` was already gone from bot/app',
  )
  expect(describe(event('BRANCH_DELETE_DEFERRED', at)).text).toBe(
    'Kept merged branch `amaru/1-fix-bug` on bot/app: a ticket still uses it',
  )
  const failed = describe(event('BRANCH_DELETE_FAILED', { ...at, error: 'HTTP 403' }))
  expect(failed.text).toBe(
    'Could not delete merged branch `amaru/1-fix-bug` from bot/app; left it there',
  )
  expect(failed.detail).toBe('HTTP 403')
  const retried = describe(
    event('BRANCH_DELETE_FAILED', { ...at, error: 'HTTP 502', will_retry: true }),
  )
  expect(retried.text).toBe(
    'Could not delete merged branch `amaru/1-fix-bug` from bot/app; will try again',
  )
  expect(describe(event('BRANCH_DELETE_SKIPPED', { ...at, head: 'abc', tip: 'def' })).text).toBe(
    'Kept merged branch `amaru/1-fix-bug` on bot/app: it has commits added since the merge',
  )
})

it('shows unknown events as data', () => {
  const v = describe(event('SOMETHING_NEW', { a: 1 }))
  expect(v.detail).toBe('{"a":1}')
})

it('reads Rust outcomes', () => {
  expect(outcome('Some(Done)')).toBe('done')
  expect(outcome('None')).toBe('no result reported')
})

it('describes an assessed effort with its reasons', () => {
  const v = describe(
    event('EFFORT_ASSESSED', {
      phase: 'plan',
      level: 'balanced',
      plan_needed: true,
      source: 'triage',
      reasons: ['touches several modules'],
      ceiling_applied: false,
    }),
  )
  expect(v.tone).toBe('state')
  expect(v.text).toBe('Effort assessed: balanced (from triage), plan needed')
  expect(v.detail).toBe('touches several modules')
})

it('notes a failed triage and a clamped ceiling on an assessed effort', () => {
  const v = describe(
    event('EFFORT_ASSESSED', {
      phase: 'plan',
      level: 'balanced',
      plan_needed: false,
      source: 'default',
      ceiling_applied: true,
      triage_failed: true,
    }),
  )
  expect(v.text).toContain('triage failed, using the default')
  expect(v.text).toContain('clamped to the ceiling')
  expect(v.text).toContain('no plan')
})

it('describes an effort set from the web as a person set', () => {
  const v = describe(event('EFFORT_ASSESSED', { phase: 'claim', level: 'max', source: 'user' }))
  expect(v.text).toBe('Effort set: max (from a person)')
})

it('describes an escalation', () => {
  const v = describe(
    event('EFFORT_ESCALATED', {
      from: 'lite',
      to: 'balanced',
      signal: 'fix rounds exhausted',
      reason: 'escalated: fix rounds exhausted at lite',
    }),
  )
  expect(v.tone).toBe('state')
  expect(v.text).toBe('Effort raised from lite to balanced: fix rounds exhausted')
  expect(v.detail).toContain('at lite')
})

it('describes the planner asking for input and a handover to plan', () => {
  const needs = describe(event('PLAN_NEEDS_INPUT', { questions: ['Which API?', 'Which store?'] }))
  expect(needs.tone).toBe('bad')
  expect(needs.detail).toContain('Which API?')
  const handover = describe(
    event('HANDOVER', { from: 'implement', to: 'plan', reason: 'needs a migration' }),
  )
  expect(handover.text).toContain('Handed back to planning')
  expect(handover.detail).toBe('needs a migration')
})

it('names the target of a custom-graph handover', () => {
  const handover = describe(
    event('HANDOVER', { from: 'implement', to: 'security', reason: 'auth' }),
  )
  expect(handover.text).toBe('Handed over to security')
  expect(handover.detail).toBe('auth')
})

it('names the profile, its runtime and the resource versions a turn used', () => {
  const v = describe(
    event('PROFILE_APPLIED', {
      profile: 'rev',
      name: 'Rev',
      role: 'code-reviewer',
      runtime: 'claude',
      model: 'opus',
      account: null,
      resources: [{ id: 'review', kind: 'skill', version: 2 }],
    }),
  )
  expect(v.text).toBe('Profile Rev (role code-reviewer) on claude · opus · default sign-in')
  expect(v.detail).toBe('Resources: review v2 (skill)')
})

it('names the feedback a stalled review is stuck on', () => {
  const v = describe(event('REVIEW_STALLED', { feedback: ['line-7', 'conflict-abc'] }))
  expect(v).toMatchObject({ tone: 'bad', kind: 'review stalled' })
  expect(v.text).toContain('line-7, conflict-abc')
  expect(v.code).toBeUndefined()
})

it('names the reviewers a re-request went to', () => {
  const v = describe(event('REVIEW_REREQUESTED', { reviewers: ['me', 'you'] }))
  expect(v).toMatchObject({ tone: 'quiet', kind: 'review rerequested' })
  expect(v.text).toContain('@me, @you')
  expect(v.code).toBeUndefined()
})

it('explains a skipped re-request with its error', () => {
  const v = describe(
    event('REVIEW_REREQUEST_SKIPPED', { reviewers: ['me'], error: 'Resource not accessible' }),
  )
  expect(v).toMatchObject({ tone: 'quiet', kind: 'review rerequest skipped' })
  expect(v.text).toContain('@me')
  expect(v.detail).toBe('Resource not accessible')
})

it('names the feedback left open', () => {
  const v = describe(event('FEEDBACK_LEFT_OPEN', { feedback: ['line-8'] }))
  expect(v).toMatchObject({
    tone: 'quiet',
    kind: 'feedback left open',
    text: 'Left open: the agent did not answer it',
    detail: 'line-8',
  })
})

it('says who holds the worker slots and where the ticket stands', () => {
  const v = describe(
    event('WAITING_FOR_SLOT', {
      state: 'QUEUED',
      holders: ['me/app#1 (PUBLISHING)', 'me/app#2 (IMPLEMENTING)'],
      position: 3,
      waiting: 9,
    }),
  )
  expect(v.text).toBe('Waiting for a worker slot: 3rd of 9')
  expect(v.detail).toBe('Held by me/app#1 (PUBLISHING), me/app#2 (IMPLEMENTING)')
})

it('reads worker slot waits recorded before the queue', () => {
  const v = describe(event('WAITING_FOR_SLOT', { state: 'QUEUED', busy: ['me/app#1 (CHECKING)'] }))
  expect(v.text).toBe('Waiting for a worker slot, held by me/app#1 (CHECKING)')
})

it('writes ordinals', () => {
  expect([1, 2, 3, 4, 11, 12, 13, 21, 22, 103].map(ordinal)).toEqual([
    '1st',
    '2nd',
    '3rd',
    '4th',
    '11th',
    '12th',
    '13th',
    '21st',
    '22nd',
    '103rd',
  ])
})

it('reads build output freed, or not', () => {
  const freed = describe(event('BUILD_CLEANED', { path: '/w/a', bytes: 2048 }))
  expect(freed.tone).toBe('quiet')
  expect(freed.text).toContain('2.0 KB')
  const failed = describe(event('BUILD_CLEAN_FAILED', { path: '/w/a', error: 'exit 3' }))
  expect(failed.tone).toBe('bad')
  expect(failed.detail).toBe('exit 3')
})

it('reads the switch to the fork and the promotion', () => {
  const on = describe(event('FORK_FIRST_CHANGED', { fork_first: true, fork: 'bot/app', by: 'web' }))
  expect(on.text).toBe('Set to work on bot/app first (from the web)')
  const off = describe(event('FORK_FIRST_CHANGED', { fork_first: false, fork: null, by: 'web' }))
  expect(off.text).toBe('Set to work upstream (from the web)')
  const promoted = describe(event('PROMOTED', { fork_pr: 12, upstream_issue: 7, upstream_pr: 30 }))
  expect(promoted.text).toBe(
    "Promoted upstream: pull request #30 replaces the fork's #12, for issue #7",
  )
  const upstream = describe(
    event('PROMOTED', { fork_pr: 12, upstream_issue: null, upstream_pr: 30 }),
  )
  expect(upstream.text).toBe("Promoted upstream: pull request #30 replaces the fork's #12")
})
