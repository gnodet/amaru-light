import { expect, it } from 'vitest'
import * as events from './events'
import type { TicketEvent } from './api/types'

const { ordinal, outcome } = events
const describe = (e: TicketEvent) => events.describe(e, 'America/Sao_Paulo')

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

it('says what the reviewers decided and what became of their notes', () => {
  const said = (kind: string, payload: Record<string, unknown>) =>
    describe(event(kind, payload)).text
  expect(said('REVIEW_DECISION', { to: 'approved', outdated: false })).toBe('Review: approved')
  expect(said('REVIEW_DECISION', { to: 'approved', outdated: true })).toBe(
    'Review: approved, for an older commit',
  )
  expect(said('FOLLOW_UP', { to: 'issue', issue: 'me/app#9', by: 'web' })).toBe(
    'Opened me/app#9 for a review note, from the web',
  )
  expect(said('FOLLOW_UP', { to: 'fix', by: 'web' })).toContain('Asked to fix')
  expect(said('FOLLOW_UP', { to: 'dismissed', by: 'web' })).toContain('Dismissed')
})

it('says what ended the rest after an error', () => {
  expect(describe(event('REST_ENDED', { by: 'review' })).text).toBe('New review: trying again now')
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

it('says what a counted review round was about', () => {
  const v = describe(event('REVIEW_ROUND_COUNTED', { round: 2, kinds: ['review', 'conflict'] }))
  expect(v).toMatchObject({
    tone: 'quiet',
    text: 'Review round 2 counted: review comments, a merge conflict',
  })
  expect(describe(event('REVIEW_ROUND_COUNTED', { round: 1 })).text).toBe('Review round 1 counted')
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

it('says who unblocked a ticket and what that let past the guard', () => {
  expect(describe(event('UNBLOCKED', { to: 'CHECKING' }))).toMatchObject({ detail: undefined })
  const let_through = { feedback: 'review-31', author: 'maintainer' }
  const v = describe(event('UNBLOCKED', { by: 'web', to: 'ADDRESSING_REVIEW', let_through }))
  expect(v.text).toContain('Unblocked (from the web), continues from')
  expect(v.detail).toBe('Lets review-31 by maintainer past the guard')
  expect(describe(event('FEEDBACK_REPLACED', { ...let_through, by: 'web' })).text).toBe(
    'Guidance takes the place of review-31 by maintainer (from the web)',
  )
})

it('describes the guard and sign-in events', () => {
  expect(describe(event('GUARD_REJECTED', { what: 'issue body', why: 'injection' }))).toMatchObject(
    { tone: 'bad', text: 'Stopped by the guard: issue body', detail: 'injection' },
  )
  expect(describe(event('AGENT_SIGNED_OUT', { agent: 'claude', detail: 'x' })).tone).toBe('bad')
  expect(describe(event('AGENT_RETRY', { notice: 'rate limited' })).text).toContain('rate limited')
})

it('says when an account out of usage goes on', () => {
  const limited = { account: 'Claude (account default)', message: 'You hit your limit' }
  const at = '2026-01-01T20:40:00Z'
  expect(describe(event('AGENT_LIMITED', { ...limited, resets_at: at, until: at }))).toMatchObject({
    tone: 'state',
    detail: 'You hit your limit',
  })
  expect(describe(event('AGENT_LIMITED', { ...limited, resets_at: at, until: at })).text).toContain(
    'Claude (account default) hit its usage limit; work resumes at',
  )
  // Both the text and what the CLI said use the time zone of the page.
  const told = { ...limited, message: "You've hit your limit · resets 8:40pm (UTC)" }
  expect(describe(event('AGENT_LIMITED', { ...told, resets_at: at, until: at }))).toMatchObject({
    text: 'Claude (account default) hit its usage limit; work resumes at 2026-01-01 17:40 (America/Sao_Paulo)',
    detail: "You've hit your limit · resets 2026-01-01 17:40 (America/Sao_Paulo)",
  })
  expect(describe(event('GUIDANCE_TAKEN_BACK', { ids: [1] })).tone).toBe('quiet')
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

it('tells an error from no connection from one of the ticket', () => {
  const error = 'error connecting to api.github.com'
  expect(describe(event('ERROR', { error, count: 2, offline: true }))).toMatchObject({
    tone: 'quiet',
    text: 'No connection; the ticket goes on by itself once it is back',
    detail: error,
  })
  expect(describe(event('ERROR', { error: 'x', count: 2 }))).toMatchObject({
    tone: 'bad',
    text: 'Error (2 in a row)',
  })
  expect(describe(event('LABEL_SKIPPED', { label: 'amaru:blocked', offline: true })).text).toBe(
    'Could not add the amaru:blocked label: no connection',
  )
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

it("shows a discussion's opening message, not only in verbose mode", () => {
  const v = describe(
    event('CREATED', { title: 'How should caching work?', topic: 'mind the TTLs' }),
  )
  // 'operator' (not 'quiet') so the timeline shows it without the verbose switch.
  expect(v.tone).toBe('operator')
  expect(v.text).toBe('Started the discussion: How should caching work?')
  expect(v.detail).toBe('mind the TTLs')
  expect(v.markdownDetail).toBe(true)
  // A discussion with no extra detail still shows its opening message.
  const bare = describe(event('CREATED', { title: 'Shape the plugin API' }))
  expect(bare.tone).toBe('operator')
  expect(bare.detail).toBeUndefined()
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
  // The page's own edits carry phase `endpoint`, the claim carries `claim`;
  // both read as a person setting the effort, not triage assessing it.
  const fromPage = describe(
    event('EFFORT_ASSESSED', { phase: 'endpoint', level: 'max', source: 'user' }),
  )
  expect(fromPage.text).toBe('Effort set: max (from a person)')
  const fromClaim = describe(
    event('EFFORT_ASSESSED', { phase: 'claim', level: 'lite', source: 'user' }),
  )
  expect(fromClaim.text).toBe('Effort set: lite (from a person)')
})

it('notes a self review skipped as trivial', () => {
  const v = describe(
    event('EFFORT_ASSESSED', { phase: 'review', level: 'lite', source: 'rules', skipped: true }),
  )
  expect(v.text).toBe('Effort for review: lite (from the diff rules) · review skipped as trivial')
})

it('describes a written plan with its summary', () => {
  const v = describe(event('PLAN_WRITTEN', { summary: 'Add the endpoint, then the block' }))
  expect(v.tone).toBe('state')
  expect(v.text).toBe('Wrote the plan')
  expect(v.detail).toBe('Add the endpoint, then the block')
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

it('says until when a review round waits for reviewers', () => {
  const v = events.describe(
    {
      ...event('ROUND_WAITS', { feedback: ['line-7', 'line-8'], until: '2026-01-01T20:50:00Z' }),
      at: '2026-01-01T20:40:00Z',
    },
    'America/Sao_Paulo',
  )
  expect(v).toMatchObject({ tone: 'quiet', kind: 'round waits', detail: 'line-7, line-8' })
  expect(v.text).toBe(
    'The review round waits for reviewers to finish commenting, until 17:50 (America/Sao_Paulo)',
  )
})

it('says when a review round waits for the author instead', () => {
  const at = '2026-01-01T20:40:00Z'
  const payload = { feedback: ['commits'], until: '2026-01-01T20:50:00Z', author: true }
  const v = events.describe({ ...event('ROUND_WAITS', payload), at }, 'America/Sao_Paulo')
  expect(v.text).toBe(
    'The review round waits for the author to finish answering and pushing, until 17:50 (America/Sao_Paulo)',
  )
  expect(describe(event('ROUND_REQUESTED', { because: 'replies' })).text).toBe(
    'The author answered the review',
  )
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

it('tells that failed CI jobs were re-run, or why not', () => {
  expect(describe(event('CI_RERUN', { commit: 'abcdef0123', run: 42 }))).toMatchObject({
    tone: 'quiet',
    detail: 'Run 42 on abcdef0',
  })
  for (const kind of ['CI_RERUN_FAILED', 'CI_RERUN_SKIPPED']) {
    const v = describe(event(kind, { error: 'Resource not accessible' }))
    expect(v).toMatchObject({ tone: 'quiet', detail: 'Resource not accessible' })
  }
})

it('says what a skipped notice is', () => {
  const v = describe(
    event('NOTICE_SKIPPED', {
      author: 'coderabbitai[bot]',
      feedback: 'comment-8',
      says: 'the review is in progress',
    }),
  )
  expect(v).toMatchObject({
    tone: 'quiet',
    kind: 'notice skipped',
    text: 'Skipped a notice of @coderabbitai[bot]: the review is in progress',
    detail: 'comment-8',
  })
})

it('names whose issue comments are left out', () => {
  const left = { on: 'the issue', authors: ['mallory'], comments: ['c2'] }
  expect(describe(event('ISSUE_COMMENTS_IGNORED', left))).toMatchObject({
    tone: 'quiet',
    text: "Left comments from @mallory on the issue out of the agent's context: not the reporter or an assignee of the ticket's issue, or in review.reviewers",
    detail: 'c2',
  })
  const jira = { ...left, list: 'jira.trusted_users' }
  expect(describe(event('ISSUE_COMMENTS_IGNORED', jira)).text).toMatch(/or in jira.trusted_users$/)
})

it('names whose feedback is ignored', () => {
  const v = describe(
    event('FEEDBACK_IGNORED', { authors: ['coderabbitai[bot]', 'you'], feedback: ['line-8'] }),
  )
  expect(v).toMatchObject({
    tone: 'quiet',
    kind: 'feedback ignored',
    text: 'Ignored feedback from @coderabbitai[bot], @you: not in review.reviewers',
    detail: 'line-8',
  })
})

it('tells that a turn goes on after a restart', () => {
  const v = describe(event('TURN_RESUMED_AFTER_RESTART', { session: 's-1' }))
  expect(v).toMatchObject({
    tone: 'quiet',
    text: 'A restart cut the last agent turn off; resuming its session',
  })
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

it('says that a worker slot wait comes from the pause', () => {
  const v = describe(
    event('WAITING_FOR_SLOT', {
      state: 'CHECKING',
      holders: [],
      position: 1,
      waiting: 1,
      paused: true,
    }),
  )
  expect(v.text).toBe('Waiting for a worker slot: 1st of 1')
  expect(v.detail).toBe('The daemon is paused: no step starts until it is resumed')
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

it('describes how a ticket on several dependencies follows them', () => {
  const conflict = describe(
    event('STACK_CONFLICT', { parents: [1, 2], tips: ['a', 'b'], reason: '#1 and #2 conflict' }),
  )
  expect(conflict.text).toBe('The dependencies it builds on conflict with each other')
  expect(conflict.detail).toBe('#1 and #2 conflict')
  expect(describe(event('INTEGRATION_REBUILT', { tip: 'abcdef123', parents: [1, 2] })).text).toBe(
    'Rebuilt the integration branch on #1 and #2 at abcdef1',
  )
  const merged = describe(
    event('PARENTS_MERGED', { parents: [1, 2], files: ['a.txt', 'b.txt'], by: 'agent' }),
  )
  expect(merged.text).toBe('Merged the conflicting dependencies #1 and #2: the agent resolved them')
  expect(merged.detail).toBe('`a.txt`, `b.txt`')
  const remembered = describe(event('PARENTS_MERGED', { parents: [1, 2], files: [], by: 'memory' }))
  expect(remembered.text).toBe(
    'Merged the conflicting dependencies #1 and #2: Git remembered the resolution',
  )
  expect(remembered.detail).toBeUndefined()
  const doubted = describe(
    event('PARENTS_MERGED', {
      parents: [1, 2],
      files: ['a.txt'],
      by: 'agent',
      status: 'needs_clarification',
      summary: 'Kept the first side',
    }),
  )
  expect(doubted.tone).toBe('agent')
  expect(doubted.text).toBe(
    'Merged the conflicting dependencies #1 and #2: the agent resolved them, and reported needs clarification',
  )
  expect(doubted.detail).toBe('Kept the first side\n\nFiles: `a.txt`')
  const failed = describe(event('MERGE_TURN_FAILED', { reason: 'no result' }))
  expect(failed.text).toBe('The agent could not merge the conflicting dependencies')
  expect(failed.detail).toBe('no result')
  expect(describe(event('PARENT_MERGED', { merged: [1], left: [2] })).text).toBe(
    '#1 merged; still builds on #2',
  )
  expect(
    describe(event('PARENTS_CHANGED', { added: [4], removed: [1], parents: [2, 4] })).text,
  ).toBe("The issue's dependencies changed (added #4, removed #1); now builds on #2 and #4")
  expect(describe(event('PARENTS_CHANGED', { added: [], removed: [1, 2], parents: [] })).text).toBe(
    "The issue's dependencies changed (removed #1 and #2); no dependency is left to build on",
  )
  const moved = describe(
    event('RETARGETED', { from: 'amaru/3-base', to: 'main', because: '#1 and #2 merged' }),
  )
  expect(moved.text).toBe('Moved the pull request from `amaru/3-base` to `main`: #1 and #2 merged')
})

it('shows a failed turn without a detail that says only that it failed', () => {
  const failed = describe(event('AGENT_TURN', { exit: 'code(1)', turns: 1, error: true }))
  expect(failed.tone).toBe('bad')
  expect(failed.detail).toBeUndefined()
  const told = describe(event('AGENT_TURN', { exit: 'code(1)', error: 'out of credit' }))
  expect(told).toMatchObject({ tone: 'bad', detail: 'out of credit' })
})

it('tells what each reviewer said and what was posted', () => {
  const written = describe(
    event('REVIEW_WRITTEN', {
      name: 'Architect',
      verdict: 'request_changes',
      summary: 'The cache never expires',
      text: 'src/cache.rs:4 …',
    }),
  )
  expect(written.text).toBe('Architect asked for changes: The cache never expires')
  expect(written).toMatchObject({ detail: 'src/cache.rs:4 …', markdownDetail: true, fold: true })
  const onLines = describe(
    event('REVIEW_WRITTEN', {
      text: 'Two problems.',
      comments: [
        { path: 'a.rs', line: 4, body: 'Wrong' },
        { path: 'b.rs', start_line: 2, line: 3, body: 'Slow' },
      ],
    }),
  )
  expect(onLines.detail).toBe('Two problems.\n\n### `a.rs:4`\n\nWrong\n\n### `b.rs:2-3`\n\nSlow')
  expect(describe(event('REVIEW_POSTING', { marker: 'x' })).hidden).toBe(true)
  const posted = describe(event('REVIEW_POSTED', { round: 2, verdict: 'approve' }))
  expect(posted.text).toBe('Posted the review of round 2: approved')
  const held = describe(event('REVIEW_HELD_BACK', { name: 'Architect', secret: 'GH_TOKEN' }))
  expect(held).toMatchObject({ tone: 'bad' })
  expect(held.text).toContain('holds the value of GH_TOKEN')
  const cut = describe(
    event('SECRET_REDACTED', { where: 'pull request reply', secrets: ['GH_TOKEN', 'JIRA_TOKEN'] }),
  )
  expect(cut).toMatchObject({ tone: 'bad' })
  expect(cut.text).toContain('GH_TOKEN, JIRA_TOKEN out of what it posted (pull request reply)')
})

it('shows what a plugin logged and sent', () => {
  const requests = [
    { method: 'POST', host: 'slack', path: '/api/chat', status: 200 },
    { method: 'GET', host: 'slack', path: '/x', status: null, error: 'no answer' },
  ]
  const ran = {
    plugin: 'say',
    version: '1.0.0',
    log: ['hello'],
    requests,
    said: 'not in the channel',
  }
  expect(describe(event('PLUGIN_RAN', ran))).toMatchObject({
    text: 'Ran the plugin say 1.0.0',
    detail: 'hello\nPOST slack/api/chat: 200\nGET slack/x: no answer\nnot in the channel',
  })
})

it('shows the request a person may have to look for', () => {
  const request = { method: 'POST', host: 'slack', path: '/api/chat', status: null, error: null }
  const wrote = event('PLUGIN_WROTE', { plugin: 'say', request })
  expect(describe(wrote)).toMatchObject({ detail: 'POST slack/api/chat' })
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

it('reads a merge inside the fork and a fork pull request left open', () => {
  const merged = describe(event('FORK_PR_MERGED', { repo: 'bot/app', pr: 12 }))
  expect(merged.tone).toBe('bad')
  expect(merged.text).toContain('bot/app#12 was merged inside the fork')
  const open = describe(event('FORK_PR_NOT_CLOSED', { pr: 'bot/app#12', error: 'HTTP 502' }))
  expect(open.tone).toBe('bad')
  expect(open.text).toBe("Could not close the fork's pull request bot/app#12: it is still open")
  expect(open.detail).toBe('HTTP 502')
  const issue = describe(event('FORK_ISSUE_NOT_CLOSED', { issue: 'bot/app#1', error: 'HTTP 502' }))
  expect(issue.tone).toBe('bad')
  expect(issue.text).toBe(
    'Could not close the fork issue bot/app#1 after the merge upstream: close it by hand',
  )
  expect(issue.detail).toBe('HTTP 502')
})

it('names the host build output was freed on, and never shows an unknown size as 0 B', () => {
  const freed = describe(event('BUILD_CLEANED', { path: '/w/a', host: 'mac', bytes: null }))
  expect(freed.text).toBe('Freed the build output of the worktree on mac (size unknown)')
  const failed = describe(event('BUILD_CLEAN_FAILED', { path: '/w/a', host: 'mac', error: 'x' }))
  expect(failed.text).toContain('on mac')
})

it('says a review ended because a ticket adopted its pull request', () => {
  expect(describe(event('CANCELLED', { by: 'adoption' })).text).toBe(
    'The review ended: a ticket adopted the pull request',
  )
  expect(describe(event('CANCELLED', {})).text).toBe('Cancelled by the operator')
  expect(describe(event('ADOPTED_FROM_REVIEW', { review: 7, findings: 2 })).text).toBe(
    'Adopted from the review in ticket 7, with 2 findings',
  )
})
