import { useQuery } from '@tanstack/react-query'
import { Ban, CircleCheck, GitFork, Globe, Lock, Plus, Ticket, Trash2 } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { GitHubMark } from '@/components/app/app-shell'
import { Callout, errorText } from '@/components/app/page'
import { ChoiceTile } from '@/components/app/stepper'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { AgentSelect } from '@/features/agent-select'
import { Field } from '@/features/agents/field'
import { secretsQuery } from '@/lib/api/config-queries'
import { accountsQuery } from '@/lib/api/queries'
import type {
  Adaptive,
  AgentOption,
  EffortSettings,
  Level,
  LevelAgents,
  ProjectSettings,
  Reaction,
  ReviewBy,
  SelfReview,
  TicketsWork,
} from '@/lib/api/types'
import { accountRefusal, scopeLabel, type ProjectScope } from '@/lib/agents'
import { LEVELS, levelLabel, phaseLabel, planLabel, triageRuns, type Phase } from '@/lib/effort'
import {
  forkWorkHint,
  withCleanAfter,
  withCleanRun,
  withEffortDefaults,
  withSource,
  type Source,
} from '@/lib/project-settings'
import { optionLabel } from '@/lib/agents'
import { items } from '@/lib/setup'
import { spanLabel } from '@/lib/settings'

export interface FieldsProps {
  value: ProjectSettings
  onChange: (next: ProjectSettings) => void
  disabled?: boolean
}

/** Two fields side by side from sm up. */
export function Pair({ children }: { children: ReactNode }) {
  return <div className="flex flex-col gap-4 sm:flex-row">{children}</div>
}

/** A comma separated list; keeps what is typed until it parses the same. */
function ListInput({
  id,
  value,
  onChange,
  disabled,
  placeholder,
}: {
  id: string
  value: string[]
  onChange: (next: string[]) => void
  disabled?: boolean
  placeholder?: string
}) {
  const [text, setText] = useState(value.join(', '))
  const shown = items(text).join(',') === value.join(',') ? text : value.join(', ')
  return (
    <Input
      id={id}
      value={shown}
      disabled={disabled}
      placeholder={placeholder}
      autoComplete="off"
      onChange={(e) => {
        setText(e.target.value)
        onChange(items(e.target.value))
      }}
    />
  )
}

/** Optional text: empty is null. */
const opt = (s: string) => (s === '' ? null : s)

function NumberInput({
  id,
  value,
  onChange,
  disabled,
}: {
  id: string
  value: number
  onChange: (n: number) => void
  disabled?: boolean
}) {
  return (
    <Input
      id={id}
      type="number"
      min={0}
      value={value}
      disabled={disabled}
      onChange={(e) => onChange(Math.max(0, Math.floor(Number(e.target.value) || 0)))}
    />
  )
}

function SwitchRow({
  id,
  label,
  hint,
  checked,
  onChange,
  disabled,
}: {
  id: string
  label: string
  hint: string
  checked: boolean
  onChange: (on: boolean) => void
  disabled?: boolean
}) {
  return (
    <div className="flex flex-1 items-center gap-3">
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <Label htmlFor={id}>{label}</Label>
        <p className="text-label font-normal text-muted-foreground">{hint}</p>
      </div>
      <Switch id={id} checked={checked} disabled={disabled} onCheckedChange={onChange} />
    </div>
  )
}

export function RepositoryFields({
  value: p,
  onChange,
  disabled,
  fixedRepo,
}: FieldsProps & { fixedRepo?: boolean }) {
  return (
    <div className="flex flex-col gap-4">
      <Pair>
        <Field
          id="settings-repo"
          label="Repository"
          hint={fixedRepo ? 'Set when the project was added.' : 'owner/name on GitHub'}
        >
          <Input
            id="settings-repo"
            value={p.repo}
            disabled={disabled || fixedRepo}
            placeholder="acme/web-app"
            onChange={(e) => onChange({ ...p, repo: e.target.value })}
          />
        </Field>
        <Field id="settings-base" label="Base branch" hint="Pull requests target it.">
          <Input
            id="settings-base"
            value={p.base_branch}
            disabled={disabled}
            onChange={(e) => onChange({ ...p, base_branch: e.target.value })}
          />
        </Field>
      </Pair>
      <Pair>
        <Field id="settings-prefix" label="Branch prefix" hint="Branches are prefix + ticket.">
          <Input
            id="settings-prefix"
            value={p.branch_prefix}
            disabled={disabled}
            onChange={(e) => onChange({ ...p, branch_prefix: e.target.value })}
          />
        </Field>
        <Field
          id="settings-fork"
          label="Fork"
          hint="Optional: push here, open pull requests upstream."
        >
          <Input
            id="settings-fork"
            value={p.fork ?? ''}
            disabled={disabled}
            placeholder="owner/name"
            onChange={(e) => onChange({ ...p, fork: opt(e.target.value) })}
          />
        </Field>
      </Pair>
      <SwitchRow
        id="settings-delete-merged"
        label="Delete merged branches"
        hint="Once a pull request merges, delete the branch Amaru pushed. Adopted pull requests keep theirs."
        checked={p.delete_merged_branches}
        disabled={disabled}
        onChange={(delete_merged_branches) => onChange({ ...p, delete_merged_branches })}
      />
      <PromoteField value={p} onChange={onChange} disabled={disabled} />
    </div>
  )
}

const PROMOTE_OFF = 'off'

/**
 * `promote`: work on upstream issues inside the fork first. Disabled with the
 * reason without a fork, except to turn it off.
 */
function PromoteField({ value: p, onChange, disabled }: FieldsProps) {
  const hint = forkWorkHint(p)
  return (
    <Field
      id="settings-promote"
      label="Promote from the fork"
      hint={
        hint ??
        'On ready: open the pull request inside the fork first, and upstream once you press Promote and approve its text.'
      }
    >
      <Select
        value={p.promote ?? PROMOTE_OFF}
        disabled={disabled || (Boolean(hint) && !p.promote)}
        onValueChange={(v) => onChange({ ...p, promote: v === PROMOTE_OFF ? null : 'on_ready' })}
      >
        <SelectTrigger id="settings-promote" aria-label="Promote from the fork">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={PROMOTE_OFF}>Off: open pull requests upstream</SelectItem>
          <SelectItem value="on_ready">On ready: work on the fork first</SelectItem>
        </SelectContent>
      </Select>
    </Field>
  )
}

const NO_SECRET = '__none__'

/** Where the tickets come from: this repository, another one, or Jira. */
export function SourceFields({
  value: p,
  onChange,
  disabled,
  withLabels,
}: FieldsProps & { withLabels?: boolean }) {
  const [stash, setStash] = useState({
    jira: p.jira,
    tickets_from: p.tickets_from,
    tickets_work: p.tickets_work,
  })
  const secrets = useQuery(secretsQuery).data
  const source: Source = p.jira ? 'jira' : p.tickets_from !== null ? 'other' : 'repo'
  const repo = p.repo.trim() || 'this repository'
  const work: TicketsWork = p.tickets_work ?? 'tests'
  const pick = (next: Source) => {
    const kept = {
      jira: p.jira ?? stash.jira,
      tickets_from: p.tickets_from ?? stash.tickets_from,
      tickets_work: p.tickets_work ?? stash.tickets_work,
    }
    setStash(kept)
    onChange(withSource(p, next, kept))
  }
  const names = [
    ...new Set([
      ...(secrets?.secrets.map((s) => s.name) ?? []),
      ...(secrets?.suggested.map((s) => s.name) ?? []),
      ...(p.jira?.token_env ? [p.jira.token_env] : []),
    ]),
  ]
  const isSet = (name: string) =>
    secrets?.secrets.some((s) => s.name === name) ||
    secrets?.suggested.some((s) => s.name === name && s.in_env)
  const jira = p.jira
  const setJira = (patch: Partial<NonNullable<ProjectSettings['jira']>>) =>
    jira && onChange({ ...p, jira: { ...jira, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <fieldset className="grid gap-2 md:grid-cols-3">
        <legend className="sr-only">Ticket source</legend>
        <ChoiceTile
          name="ticket-source"
          value="repo"
          checked={source === 'repo'}
          disabled={disabled}
          onSelect={() => pick('repo')}
          icon={<GitHubMark className="size-[1.125rem]" />}
          title="This repository"
          hint={`Issues of ${repo}`}
        />
        <ChoiceTile
          name="ticket-source"
          value="other"
          checked={source === 'other'}
          disabled={disabled}
          onSelect={() => pick('other')}
          icon={<GitFork />}
          title="Another repository"
          hint="Issues of owner/name, code here"
        />
        <ChoiceTile
          name="ticket-source"
          value="jira"
          checked={source === 'jira'}
          disabled={disabled}
          onSelect={() => pick('jira')}
          icon={<Ticket />}
          title="Jira"
          hint="Issues of a Jira project"
        />
      </fieldset>
      {source === 'other' ? (
        <Pair>
          <Field
            id="settings-tickets-from"
            label="Ticket repository"
            hint={`Its issues and pull requests become tickets; the work goes to ${repo}.`}
          >
            <Input
              id="settings-tickets-from"
              value={p.tickets_from ?? ''}
              disabled={disabled}
              placeholder="owner/name"
              onChange={(e) => onChange({ ...p, tickets_from: e.target.value })}
            />
          </Field>
          <Field
            id="settings-tickets-work"
            label="Work"
            hint={
              work === 'implement'
                ? `Implement each issue in ${repo}; the pull request closes it.`
                : `Write the tests each issue or pull request asks for in ${repo}.`
            }
          >
            <Select
              value={work}
              disabled={disabled}
              onValueChange={(v) => onChange({ ...p, tickets_work: v as TicketsWork })}
            >
              <SelectTrigger id="settings-tickets-work" aria-label="Work">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="tests">Write tests</SelectItem>
                <SelectItem value="implement">Implement</SelectItem>
              </SelectContent>
            </Select>
          </Field>
        </Pair>
      ) : null}
      {jira ? (
        <>
          <Pair>
            <Field id="settings-jira-url" label="Server" hint="The Jira server URL.">
              <Input
                id="settings-jira-url"
                value={jira.url}
                disabled={disabled}
                placeholder="https://acme.atlassian.net"
                onChange={(e) => setJira({ url: e.target.value })}
              />
            </Field>
            <Field
              id="settings-jira-project"
              label="Project key"
              hint={`Issues ${jira.project || 'KEY'}-123 become tickets.`}
            >
              <Input
                id="settings-jira-project"
                value={jira.project}
                disabled={disabled}
                placeholder="WEB"
                onChange={(e) => setJira({ project: e.target.value.toUpperCase() })}
              />
            </Field>
          </Pair>
          <Pair>
            <Field
              id="settings-jira-token"
              label="Token"
              hint="A secret from Settings → Secrets. Public issues need none."
            >
              <Select
                value={jira.token_env || NO_SECRET}
                disabled={disabled}
                onValueChange={(v) => setJira({ token_env: v === NO_SECRET ? '' : v })}
              >
                <SelectTrigger id="settings-jira-token" aria-label="Token">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={NO_SECRET}>No token</SelectItem>
                  {names.map((n) => (
                    <SelectItem key={n} value={n}>
                      {n} · {isSet(n) ? 'set' : 'not set'}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            {withLabels ? null : (
              <Field
                id="settings-jira-user"
                label="User"
                hint="Optional: basic auth with the token as password."
              >
                <Input
                  id="settings-jira-user"
                  value={jira.user ?? ''}
                  disabled={disabled}
                  onChange={(e) => setJira({ user: opt(e.target.value) })}
                />
              </Field>
            )}
            {withLabels ? <LabelsField {...{ value: p, onChange, disabled }} /> : null}
          </Pair>
          {withLabels ? null : (
            <>
              <Field
                id="settings-jira-jql"
                label="Extra issues (JQL)"
                hint="Optional: also pick up issues this condition matches."
              >
                <Input
                  id="settings-jira-jql"
                  className="font-mono"
                  value={jira.jql ?? ''}
                  disabled={disabled}
                  placeholder="assignee = currentUser() AND labels = amaru"
                  onChange={(e) => setJira({ jql: opt(e.target.value) })}
                />
              </Field>
              <SwitchRow
                id="settings-jira-comment"
                label="Comment on Jira issues"
                hint="Post progress and the pull request link on the issue. Needs a token that can comment."
                checked={jira.comment}
                disabled={disabled}
                onChange={(comment) => setJira({ comment })}
              />
            </>
          )}
        </>
      ) : withLabels ? (
        <LabelsField {...{ value: p, onChange, disabled }} />
      ) : null}
    </div>
  )
}

function LabelsField({ value: p, onChange, disabled }: FieldsProps) {
  return (
    <Field
      id="settings-labels"
      label="Labels"
      hint={
        p.jira
          ? 'Optional for Jira: claim issues with any of these.'
          : 'Claim issues with any of these. Comma separated.'
      }
    >
      <ListInput
        id="settings-labels"
        value={p.intake.labels}
        disabled={disabled}
        placeholder="amaru"
        onChange={(labels) => onChange({ ...p, intake: { ...p.intake, labels } })}
      />
    </Field>
  )
}

export function IntakeFields({ value: p, onChange, disabled }: FieldsProps) {
  const set = (patch: Partial<ProjectSettings['intake']>) =>
    onChange({ ...p, intake: { ...p.intake, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <Pair>
        <LabelsField {...{ value: p, onChange, disabled }} />
        <Field id="settings-assignee" label="Or assigned to" hint="Optional login.">
          <Input
            id="settings-assignee"
            value={p.intake.assignee ?? ''}
            disabled={disabled}
            onChange={(e) => set({ assignee: opt(e.target.value) })}
          />
        </Field>
      </Pair>
      <Pair>
        <Field id="settings-skip" label="Skip labels" hint="Never claim these.">
          <ListInput
            id="settings-skip"
            value={p.intake.skip_labels}
            disabled={disabled}
            onChange={(skip_labels) => set({ skip_labels })}
          />
        </Field>
        <Field id="settings-priority" label="Priority labels" hint="First listed goes first.">
          <ListInput
            id="settings-priority"
            value={p.intake.priority_labels}
            disabled={disabled}
            onChange={(priority_labels) => set({ priority_labels })}
          />
        </Field>
      </Pair>
      <Field
        id="settings-analyze"
        label="Analyze label"
        hint="An issue with it gets an analysis comment instead of a pull request."
      >
        <Input
          id="settings-analyze"
          value={p.intake.analyze_label ?? ''}
          disabled={disabled}
          onChange={(e) => set({ analyze_label: opt(e.target.value) })}
        />
      </Field>
      <ForkIssuesField value={p} onChange={onChange} disabled={disabled} />
    </div>
  )
}

/**
 * `intake.fork_issues`: also take the fork's issues. Disabled with the reason
 * without a fork, except to turn it off.
 */
function ForkIssuesField({ value: p, onChange, disabled }: FieldsProps) {
  const hint = forkWorkHint(p)
  const on = Boolean(p.intake.fork_issues)
  return (
    <div className="flex items-start gap-2">
      <Checkbox
        id="settings-fork-issues"
        className="mt-0.5"
        checked={on}
        disabled={disabled || (Boolean(hint) && !on)}
        onCheckedChange={(v) =>
          onChange({ ...p, intake: { ...p.intake, fork_issues: v === true } })
        }
      />
      <div className="flex flex-col gap-0.5">
        <Label htmlFor="settings-fork-issues">Take issues from the fork too</Label>
        <p className="text-label font-normal text-muted-foreground">
          {hint ??
            `Issues of ${p.fork} with the same labels or assignee become tickets. They work on the fork, and promoting one opens the upstream issue too.`}
        </p>
      </div>
    </div>
  )
}

export function AgentFields({
  value: p,
  onChange,
  disabled,
  options,
  withTimeouts = true,
  chosen,
}: FieldsProps & {
  options: AgentOption[]
  withTimeouts?: boolean
  /** The agent chosen for the project over its fallback agent, if any. */
  chosen?: string
}) {
  return (
    <div className="flex flex-col gap-4">
      <Field
        id="settings-agent"
        label="Fallback agent"
        hint={
          chosen && chosen !== p.agent
            ? `New tickets get ${optionLabel(options, chosen)}, chosen for this project. Saving another agent here replaces that choice.`
            : 'For steps that name no agent, tickets without a workflow and cron jobs.'
        }
      >
        <AgentSelect
          id="settings-agent"
          label="Fallback agent"
          options={options}
          project={p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined}
          value={p.agent}
          disabled={disabled}
          onChange={(agent) => onChange({ ...p, agent })}
        />
      </Field>
      {withTimeouts ? (
        <Pair>
          <Field id="settings-step-timeout" label="Step timeout" hint="Longest one step may run.">
            <Input
              id="settings-step-timeout"
              value={p.step_timeout}
              disabled={disabled}
              onChange={(e) => onChange({ ...p, step_timeout: e.target.value })}
            />
          </Field>
          <Field
            id="settings-idle-timeout"
            label="Idle timeout"
            hint="Stop a turn that prints nothing for this long. 0 never."
          >
            <Input
              id="settings-idle-timeout"
              value={p.idle_timeout}
              disabled={disabled}
              onChange={(e) => onChange({ ...p, idle_timeout: e.target.value })}
            />
          </Field>
        </Pair>
      ) : null}
    </div>
  )
}

export function ChecksFields({
  value: p,
  onChange,
  disabled,
  withRounds = true,
}: FieldsProps & { withRounds?: boolean }) {
  const set = (i: number, patch: Partial<ProjectSettings['checks'][number]>) =>
    onChange({ ...p, checks: p.checks.map((c, j) => (j === i ? { ...c, ...patch } : c)) })
  return (
    <div className="flex flex-col gap-4">
      {p.checks.length ? (
        <ul className="flex flex-col gap-2" aria-label="Checks">
          {p.checks.map((c, i) => (
            // Checks have no id; a row is its place in the list.
            // eslint-disable-next-line react/no-array-index-key
            <li key={i} className="flex flex-wrap items-center gap-2 sm:flex-nowrap">
              <Input
                aria-label={`Check ${i + 1} name`}
                className="w-28"
                value={c.name}
                disabled={disabled}
                placeholder="test"
                onChange={(e) => set(i, { name: e.target.value })}
              />
              <Input
                aria-label={`Check ${i + 1} command`}
                className="min-w-40 flex-1 font-mono"
                value={c.run}
                disabled={disabled}
                placeholder="npm test"
                onChange={(e) => set(i, { run: e.target.value })}
              />
              <Input
                aria-label={`Check ${i + 1} timeout`}
                className="w-18"
                value={c.timeout}
                disabled={disabled}
                onChange={(e) => set(i, { timeout: e.target.value })}
              />
              <div className="flex items-center gap-1.5">
                <Checkbox
                  id={`check-${i}-remote`}
                  checked={c.remote}
                  disabled={disabled}
                  onCheckedChange={(v) => set(i, { remote: v === true })}
                />
                <Label
                  htmlFor={`check-${i}-remote`}
                  className="text-label font-normal text-muted-foreground"
                >
                  Remote
                </Label>
              </div>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove check ${c.name || i + 1}`}
                disabled={disabled}
                onClick={() => onChange({ ...p, checks: p.checks.filter((_, j) => j !== i) })}
              >
                <Trash2 />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-body-sm text-muted-foreground">
          No checks: a pull request opens once the agent is done.
        </p>
      )}
      <Button
        variant="outline"
        className="self-start"
        disabled={disabled}
        onClick={() =>
          onChange({
            ...p,
            checks: [...p.checks, { name: '', run: '', timeout: '30m', remote: false }],
          })
        }
      >
        <Plus />
        Add check
      </Button>
      {withRounds ? (
        <div className="sm:max-w-80">
          <Field
            id="settings-fix-rounds"
            label="Fix rounds"
            hint="Times the agent may fix failing checks before the ticket blocks."
          >
            <NumberInput
              id="settings-fix-rounds"
              value={p.max_fix_rounds}
              disabled={disabled}
              onChange={(max_fix_rounds) => onChange({ ...p, max_fix_rounds })}
            />
          </Field>
        </div>
      ) : null}
    </div>
  )
}

const SELF: { value: SelfReview; label: string }[] = [
  { value: 'off', label: 'Off' },
  { value: 'same_agent', label: 'Same agent' },
  { value: 'other_agent', label: 'Another agent' },
  { value: 'on', label: 'On' },
  { value: 'adaptive', label: 'Adaptive (triage decides)' },
]

const REVIEW_BY: { value: ReviewBy; label: string }[] = [
  { value: 'others', label: 'Others' },
  { value: 'me', label: 'Me' },
]

const REACTIONS: { value: Reaction; label: string }[] = [
  { value: 'thumbs_up', label: '👍 thumbs up' },
  { value: 'eyes', label: '👀 eyes' },
  { value: 'heart', label: '❤️ heart' },
  { value: 'rocket', label: '🚀 rocket' },
  { value: 'hooray', label: '🎉 hooray' },
  { value: 'laugh', label: '😄 laugh' },
  { value: 'off', label: 'None' },
]

export function ReviewFields({
  value: p,
  onChange,
  disabled,
  options,
  compact,
}: FieldsProps & { options: AgentOption[]; compact?: boolean }) {
  const r = p.review
  const e = withEffortDefaults(p).effort!
  const scope = p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined
  const set = (patch: Partial<ProjectSettings['review']>) =>
    onChange({ ...p, review: { ...r, ...patch } })
  const setEffort = (patch: Partial<EffortSettings>) =>
    onChange({ ...p, effort: { ...e, ...patch } })
  const selfReviews = r.self === 'on' || r.self === 'adaptive'
  return (
    <div className="flex flex-col gap-4">
      <Pair>
        <Field
          id="settings-self-review"
          label="Self-review"
          hint={
            r.self === 'adaptive' && !e.triage?.trim() ? (
              <span className="text-destructive">
                Adaptive needs a triage agent — set one in Triage.
              </span>
            ) : (
              'Review the diff before opening the pull request.'
            )
          }
        >
          <Select
            value={r.self}
            disabled={disabled}
            onValueChange={(v) => set({ self: v as SelfReview })}
          >
            <SelectTrigger id="settings-self-review" aria-label="Self-review">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {SELF.map((s) => (
                <SelectItem key={s.value} value={s.value}>
                  {s.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
        {r.self === 'other_agent' ? (
          <Field id="settings-reviewer" label="Reviewer" hint="The agent that reviews.">
            <AgentSelect
              id="settings-reviewer"
              label="Reviewer"
              options={options}
              project={p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined}
              value={r.reviewer_agent ?? ''}
              disabled={disabled}
              onChange={(reviewer_agent) => set({ reviewer_agent })}
            />
          </Field>
        ) : null}
      </Pair>
      {!compact && selfReviews ? (
        <AgentRow
          phase="review"
          value={e.agents?.review}
          options={options}
          project={scope}
          disabled={disabled}
          onChange={(review) => setEffort({ agents: { ...e.agents, review } })}
        />
      ) : null}
      {!compact && r.self === 'adaptive' ? (
        <Field
          id="settings-effort-risk"
          label="Risky paths"
          hint="Globs. An adaptive self-review of a change touching one is forced to max."
        >
          <ListInput
            id="settings-effort-risk"
            value={e.risk_paths ?? []}
            disabled={disabled}
            placeholder="src/auth/**, **/*.sql"
            onChange={(risk_paths) => setEffort({ risk_paths })}
          />
        </Field>
      ) : null}
      <SwitchRow
        id="settings-respond"
        label="Act on reviews"
        hint="Address review comments on the pull request."
        checked={r.respond}
        disabled={disabled}
        onChange={(respond) => set({ respond })}
      />
      {compact ? null : (
        <>
          <Pair>
            <Field
              id="settings-reviewers"
              label="Reviewers"
              hint="Only their reviews reach the agent. Empty: anyone with write access."
            >
              <ListInput
                id="settings-reviewers"
                value={r.reviewers}
                disabled={disabled}
                onChange={(reviewers) => set({ reviewers })}
              />
            </Field>
            <Field id="settings-review-rounds" label="Review rounds" hint="Then it waits for you.">
              <NumberInput
                id="settings-review-rounds"
                value={r.max_rounds}
                disabled={disabled}
                onChange={(max_rounds) => set({ max_rounds })}
              />
            </Field>
          </Pair>
          <Pair>
            <SwitchRow
              id="settings-fix-ci"
              label="Fix failing CI"
              hint="Treat failing check runs on the pull request as review feedback."
              checked={r.fix_ci}
              disabled={disabled}
              onChange={(fix_ci) => set({ fix_ci })}
            />
            <Field
              id="settings-reaction"
              label="Reaction"
              hint="Put on each comment the agent picks up."
            >
              <Select
                value={r.reaction}
                disabled={disabled}
                onValueChange={(v) => set({ reaction: v as Reaction })}
              >
                <SelectTrigger id="settings-reaction" aria-label="Reaction">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {REACTIONS.map((x) => (
                    <SelectItem key={x.value} value={x.value}>
                      {x.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          </Pair>
          <Pair>
            <Field
              id="settings-review-by"
              label="Reviewed by"
              hint="Who reviews its pull requests once they are in the project's repository. Only changes what the page lists as waiting for you."
            >
              <Select
                value={r.by}
                disabled={disabled}
                onValueChange={(v) => set({ by: v as ReviewBy })}
              >
                <SelectTrigger id="settings-review-by" aria-label="Reviewed by">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {REVIEW_BY.map((x) => (
                    <SelectItem key={x.value} value={x.value}>
                      {x.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          </Pair>
          <Pair>
            <SwitchRow
              id="settings-rerequest"
              label="Re-request review"
              hint="Ask people whose feedback was addressed to review the pull request again."
              checked={r.rerequest}
              disabled={disabled}
              onChange={(rerequest) => set({ rerequest })}
            />
            <SwitchRow
              id="settings-resolve-threads"
              label="Offer unanswered comments again"
              hint="Offer again a line comment the agent left unanswered, until it is answered or its thread is resolved."
              checked={r.resolve_threads}
              disabled={disabled}
              onChange={(resolve_threads) => set({ resolve_threads })}
            />
          </Pair>
        </>
      )}
    </div>
  )
}

const PLANS: Adaptive[] = ['off', 'on', 'adaptive']

/** One phase's row of three agent selects; an empty cell means the ticket's agent. */
function AgentRow({
  phase,
  value,
  onChange,
  options,
  project,
  disabled,
}: {
  phase: Phase
  value: LevelAgents | undefined
  onChange: (next: LevelAgents) => void
  options: AgentOption[]
  project?: ProjectScope
  disabled?: boolean
}) {
  const set = (level: Level, agent: string) => {
    const next: LevelAgents = { ...value }
    if (agent) next[level] = agent
    else delete next[level]
    onChange(next)
  }
  const id = `settings-agent-${phase}`
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>Agent per level</Label>
      <div id={id} className="grid grid-cols-1 gap-2 sm:grid-cols-3">
        {LEVELS.map((level) => (
          <div key={level} className="flex flex-col gap-1">
            <span className="text-label font-normal text-muted-foreground">
              {levelLabel(level)}
            </span>
            <AgentSelect
              id={`${id}-${level}`}
              label={`${phaseLabel(phase)} ${levelLabel(level)} agent`}
              options={options}
              project={project}
              value={value?.[level] ?? ''}
              defaultLabel="Ticket's agent"
              disabled={disabled}
              onChange={(agent) => set(level, agent)}
            />
          </div>
        ))}
      </div>
      <p className="text-label font-normal text-muted-foreground">Empty: the ticket's agent.</p>
    </div>
  )
}

/** A select over the three effort levels. */
function LevelSelect({
  id,
  label,
  value,
  onChange,
  disabled,
}: {
  id: string
  label: string
  value: Level
  onChange: (level: Level) => void
  disabled?: boolean
}) {
  return (
    <Select value={value} disabled={disabled} onValueChange={(v) => onChange(v as Level)}>
      <SelectTrigger id={id} aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {LEVELS.map((l) => (
          <SelectItem key={l} value={l}>
            {levelLabel(l)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** Triage and the bounds it works within: these are not per phase. */
export function TriageFields({
  value: p,
  onChange,
  disabled,
  options,
}: FieldsProps & { options: AgentOption[] }) {
  const e = withEffortDefaults(p).effort!
  const plan = p.plan ?? 'off'
  const needsTriage = (plan === 'adaptive' || p.review.self === 'adaptive') && !e.triage?.trim()
  const scope = p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined
  const setEffort = (patch: Partial<EffortSettings>) =>
    onChange({ ...p, effort: { ...e, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <p className="text-body-sm text-muted-foreground">
        {triageRuns(plan, p.review.self, e)
          ? 'Triage runs before the plan phase and, for an adaptive self-review, before review on a middle-risk change. It picks the level between the default and the ceiling.'
          : 'Triage does not run with these settings: the ticket uses the default level.'}
      </p>
      <Field
        id="settings-effort-triage"
        label="Triage agent"
        hint={
          needsTriage ? (
            <span className="text-destructive">
              Required when the plan or the self-review is adaptive.
            </span>
          ) : (
            'The lightweight agent that judges the level, before planning and before an adaptive review.'
          )
        }
      >
        <AgentSelect
          id="settings-effort-triage"
          label="Triage agent"
          options={options}
          project={scope}
          value={e.triage ?? ''}
          defaultLabel="None"
          disabled={disabled}
          onChange={(triage) => setEffort({ triage: triage || null })}
        />
      </Field>
      <Pair>
        <Field
          id="settings-effort-default"
          label="Default level"
          hint="When triage does not run or fails."
        >
          <LevelSelect
            id="settings-effort-default"
            label="Default level"
            value={e.default}
            disabled={disabled}
            onChange={(def) => setEffort({ default: def })}
          />
        </Field>
        <Field
          id="settings-effort-max"
          label="Ceiling"
          hint="Caps triage, the review rules and escalation."
        >
          <LevelSelect
            id="settings-effort-max"
            label="Ceiling"
            value={e.max}
            disabled={disabled}
            onChange={(max) => setEffort({ max })}
          />
        </Field>
      </Pair>
    </div>
  )
}

/** The plan phase: whether a ticket plans, and the agent that plans per level. */
export function PlanFields({
  value: p,
  onChange,
  disabled,
  options,
}: FieldsProps & { options: AgentOption[] }) {
  const e = withEffortDefaults(p).effort!
  const plan = p.plan ?? 'off'
  const needsTriage = plan === 'adaptive' && !e.triage?.trim()
  const scope = p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined
  return (
    <div className="flex flex-col gap-4">
      <Field
        id="settings-plan"
        label="Plan phase"
        hint={
          needsTriage ? (
            <span className="text-destructive">
              Adaptive needs a triage agent — set one in Triage.
            </span>
          ) : (
            'Write .amaru/plan.md before implementing. Adaptive: triage decides per ticket.'
          )
        }
      >
        <Select
          value={plan}
          disabled={disabled}
          onValueChange={(v) => onChange({ ...p, plan: v as Adaptive })}
        >
          <SelectTrigger id="settings-plan" aria-label="Plan phase">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {PLANS.map((v) => (
              <SelectItem key={v} value={v}>
                {planLabel(v)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </Field>
      <AgentRow
        phase="plan"
        value={e.agents?.plan}
        options={options}
        project={scope}
        disabled={disabled}
        onChange={(row) => onChange({ ...p, effort: { ...e, agents: { ...e.agents, plan: row } } })}
      />
    </div>
  )
}

/** Implementation: the agent that implements per level, and escalation. */
export function ImplementationFields({
  value: p,
  onChange,
  disabled,
  options,
}: FieldsProps & { options: AgentOption[] }) {
  const e = withEffortDefaults(p).effort!
  const scope = p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined
  const setEffort = (patch: Partial<EffortSettings>) =>
    onChange({ ...p, effort: { ...e, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <AgentRow
        phase="implement"
        value={e.agents?.implement}
        options={options}
        project={scope}
        disabled={disabled}
        onChange={(row) => setEffort({ agents: { ...e.agents, implement: row } })}
      />
      <SwitchRow
        id="settings-effort-escalate"
        label="Escalates"
        hint="Raise a level when a ticket struggles, before the second opinion."
        checked={e.escalate}
        disabled={disabled}
        onChange={(escalate) => setEffort({ escalate })}
      />
    </div>
  )
}

const KEEP = ['1d', '3d', '7d', '14d', '30d', 'forever']

const AFTER = ['30m', '1h', '6h', '1d', '3d']

export function WorkspaceFields({ value: p, onChange, disabled }: FieldsProps) {
  const keep = p.workspace.keep_blocked
  const clean = p.workspace.clean
  const after = clean?.after ?? '1h'
  return (
    <div className="flex flex-col gap-4">
      <div className="sm:max-w-80">
        <Field
          id="settings-keep"
          label="Keep blocked worktrees"
          hint="Then Disk cleanup may remove them."
        >
          <Select
            value={keep}
            disabled={disabled}
            onValueChange={(v) =>
              onChange({ ...p, workspace: { ...p.workspace, keep_blocked: v } })
            }
          >
            <SelectTrigger id="settings-keep" aria-label="Keep blocked worktrees">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {(KEEP.includes(keep) ? KEEP : [keep, ...KEEP]).map((k) => (
                <SelectItem key={k} value={k}>
                  {k === 'forever'
                    ? 'Forever'
                    : k.replace(/d$/, ' days').replace(/^1 days/, '1 day')}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Pair>
        <Field
          id="settings-clean"
          label="Free build output with"
          hint="Optional: run in worktrees kept for review or blocked. The checkout and uncommitted work stay."
        >
          <Input
            id="settings-clean"
            value={clean?.run ?? ''}
            disabled={disabled}
            placeholder="cargo clean"
            className="font-mono"
            onChange={(e) =>
              onChange({ ...p, workspace: withCleanRun(p.workspace, e.target.value) })
            }
          />
        </Field>
        <Field
          id="settings-clean-after"
          label="Untouched for"
          hint="Before the daemon frees it on its own."
        >
          <Select
            value={after}
            disabled={disabled || !clean}
            onValueChange={(v) => onChange({ ...p, workspace: withCleanAfter(p.workspace, v) })}
          >
            <SelectTrigger id="settings-clean-after" aria-label="Untouched for">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {(AFTER.includes(after) ? AFTER : [after, ...AFTER]).map((a) => (
                <SelectItem key={a} value={a}>
                  {spanLabel(a)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </Pair>
    </div>
  )
}

/**
 * The accounts this project's agents may sign in with, and the switch that
 * takes only accounts limited to it. The daemon checks the same rule every
 * time an agent turn starts.
 */
export function AccountsFields({ value: p, onChange, disabled }: FieldsProps) {
  const accounts = useQuery(accountsQuery)
  const scope = { repo: p.repo, ownAccountsOnly: p.own_accounts_only }
  const list = (accounts.data ?? []).filter((a) => !a.error)
  return (
    <div className="flex flex-col gap-4">
      <SwitchRow
        id="settings-own-accounts"
        label="Only accounts assigned to this project"
        hint="Accounts open to any project, default sign-ins included, are refused here."
        checked={Boolean(p.own_accounts_only)}
        disabled={disabled}
        onChange={(own_accounts_only) => onChange({ ...p, own_accounts_only })}
      />
      {accounts.isPending ? (
        <Skeleton className="h-24" />
      ) : accounts.isError ? (
        <Callout tone="warning" title="Could not load the accounts">
          {errorText(accounts.error)}
        </Callout>
      ) : list.length ? (
        <ul aria-label="Accounts" className="flex flex-col rounded-md border">
          {list.map((a) => {
            const why = accountRefusal(a.projects, scope)
            const limited = (a.projects ?? []).length > 0
            return (
              <li
                key={a.id}
                className={`flex items-center gap-3 px-3 py-2.5 not-first:border-t ${why ? 'opacity-60' : ''}`}
              >
                {why ? (
                  <Ban aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                ) : (
                  <CircleCheck aria-hidden className="size-4 shrink-0 text-success" />
                )}
                <div className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-control">{a.name}</span>
                  <span className="truncate text-label text-muted-foreground">{a.runtime}</span>
                </div>
                <Badge tone={limited && !why ? 'success' : 'neutral'}>
                  {limited ? <Lock aria-hidden /> : <Globe aria-hidden />}
                  {scopeLabel(a.projects)}
                </Badge>
                <span className="w-20 text-label text-muted-foreground">
                  {why ? 'not allowed' : 'may run'}
                </span>
              </li>
            )
          })}
        </ul>
      ) : null}
      <p className="text-label text-muted-foreground">
        Change where an account may run on Agents → Accounts → Projects.
      </p>
    </div>
  )
}
