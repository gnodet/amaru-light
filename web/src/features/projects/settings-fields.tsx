import { useQuery } from '@tanstack/react-query'
import { Ban, CircleCheck, GitFork, Globe, Lock, Plus, Ticket, Trash2 } from 'lucide-react'
import { useState, type ChangeEvent, type ReactNode } from 'react'
import { GitHubMark } from '@/components/app/app-shell'
import { Callout, errorText } from '@/components/app/page'
import { ChoiceTile } from '@/components/app/stepper'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input, Textarea } from '@/components/ui/input'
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
import { accountsQuery, useAccountStatuses } from '@/lib/api/queries'
import type {
  AgentOption,
  AttributionSettings,
  BackportSettings,
  CommentTrust,
  PrReviewSettings,
  ProjectSettings,
  Reaction,
  ReviewBy,
  SelfReview,
  TicketsWork,
} from '@/lib/api/types'
import { accountRefusal, identityLine, reviewerOptions, scopeLabel } from '@/lib/agents'
import {
  forkWorkHint,
  maxOpen,
  noAttribution,
  noPrReview,
  person,
  personText,
  noBackport,
  reviewFooters,
  sourceOf,
  withCleanAfter,
  withCleanRun,
  withSource,
  type Source,
} from '@/lib/project-settings'
import { optionLabel } from '@/lib/agents'
import { items, lines } from '@/lib/setup'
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

/** A comma separated list, or one with a line for each item; keeps what is typed until it parses the same. */
export function ListInput({
  id,
  value,
  onChange,
  disabled,
  placeholder,
  perLine = false,
}: {
  id: string
  value: string[]
  onChange: (next: string[]) => void
  disabled?: boolean
  placeholder?: string
  /** For items that may hold a comma. */
  perLine?: boolean
}) {
  const read = perLine ? lines : items
  const joined = value.join(perLine ? '\n' : ', ')
  const [text, setText] = useState(joined)
  const shown = read(text).join('\n') === value.join('\n') ? text : joined
  const Box = perLine ? Textarea : Input
  return (
    <Box
      id={id}
      value={shown}
      disabled={disabled}
      placeholder={placeholder}
      autoComplete="off"
      onChange={(e: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => {
        setText(e.target.value)
        onChange(read(e.target.value))
      }}
    />
  )
}

/** Optional text: empty is null. */
const opt = (s: string) => (s === '' ? null : s)

/** A select of a few known values. */
export function Choice<T extends string>({
  id,
  label,
  value,
  choices,
  onChange,
  disabled,
}: {
  id: string
  label: string
  value: T
  choices: { value: T; label: string }[]
  onChange: (next: T) => void
  disabled?: boolean
}) {
  return (
    <Select value={value} disabled={disabled} onValueChange={(v) => onChange(v as T)}>
      <SelectTrigger id={id} aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {choices.map((c) => (
          <SelectItem key={c.value} value={c.value}>
            {c.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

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

export function SwitchRow({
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

/** Whose names the commits carry. */
export function AttributionFields({ value: p, onChange, disabled }: FieldsProps) {
  const attribution = p.attribution ?? noAttribution
  const set = (patch: Partial<AttributionSettings>) =>
    onChange({ ...p, attribution: { ...attribution, ...patch } })
  const { author, co_authors } = attribution
  return (
    <Pair>
      <Field
        id="settings-author"
        label="Author"
        hint="Your GitHub login puts the commits under your name. Empty: the bot."
      >
        <Input
          id="settings-author"
          value={author === null ? '' : personText(author)}
          disabled={disabled}
          placeholder="octocat"
          autoComplete="off"
          onChange={(e) => set({ author: e.target.value === '' ? null : person(e.target.value) })}
        />
      </Field>
      <Field
        id="settings-co-authors"
        label="Co-authors"
        hint="One login or Name <email> per line. Each new commit names them."
      >
        <ListInput
          id="settings-co-authors"
          perLine
          value={co_authors.map(personText)}
          disabled={disabled}
          onChange={(next) => set({ co_authors: next.map(person) })}
        />
      </Field>
    </Pair>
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
        onValueChange={(v) =>
          onChange({ ...p, promote: v === PROMOTE_OFF ? undefined : 'on_ready' })
        }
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
              <Field
                id="settings-jira-trusted"
                label="Trusted Jira users"
                hint="Their comments reach the agent, next to those of the reporter, the assignee and Amaru. User names on this server (account ids on Jira Cloud), comma separated."
              >
                <ListInput
                  id="settings-jira-trusted"
                  value={jira.trusted_users}
                  disabled={disabled}
                  onChange={(trusted_users) => setJira({ trusted_users })}
                />
              </Field>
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
        hint="An issue with it runs Analysis, unless the Workflows tab assigns another workflow."
      >
        <Input
          id="settings-analyze"
          value={p.intake.analyze_label ?? ''}
          disabled={disabled}
          onChange={(e) => set({ analyze_label: opt(e.target.value) })}
        />
      </Field>
      {sourceOf(p) === 'repo' ? (
        <SwitchRow
          id="settings-broken-builds"
          label="Watch for broken builds"
          hint="When a GitHub Actions workflow fails on the base branch, work on it. The Workflows tab says how: fix it, report it as an issue, or both. The failed jobs run once more first, if the account can write to the repository."
          checked={p.intake.broken_builds}
          disabled={disabled}
          onChange={(broken_builds) => set({ broken_builds })}
        />
      ) : null}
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
            : 'For steps that name no agent and cron jobs.'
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
  { value: 'on', label: "The review phase's agent" },
  { value: 'adaptive', label: 'When the effort calls for it' },
]

/** Self-reviews that go by the project's effort settings, which the wizard does not show. */
const PHASED: SelfReview[] = ['on', 'adaptive']

const COMMENTS: { value: CommentTrust; label: string }[] = [
  { value: 'trusted', label: 'Trusted authors only' },
  { value: 'anyone', label: 'Anyone' },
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
  const set = (patch: Partial<ProjectSettings['review']>) =>
    onChange({ ...p, review: { ...r, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <Pair>
        <Field
          id="settings-self-review"
          label="Self-review"
          hint="Review the diff before opening the pull request."
        >
          <Choice
            id="settings-self-review"
            label="Self-review"
            value={r.self}
            choices={compact ? SELF.filter((s) => !PHASED.includes(s.value)) : SELF}
            disabled={disabled}
            onChange={(self) => set({ self })}
          />
        </Field>
        {r.self === 'other_agent' ? (
          <Field
            id="settings-reviewer"
            label="Reviewer"
            hint="A profile whose account may run on this project."
          >
            <AgentSelect
              id="settings-reviewer"
              label="Reviewer"
              options={reviewerOptions(options, {
                repo: p.repo,
                ownAccountsOnly: p.own_accounts_only,
              })}
              value={r.reviewer_agent ?? ''}
              disabled={disabled}
              onChange={(reviewer_agent) => set({ reviewer_agent })}
            />
          </Field>
        ) : null}
      </Pair>
      <SwitchRow
        id="settings-respond"
        label="Act on reviews"
        hint="Address review comments on the pull request. Notes in an approval are kept as possible follow-ups instead."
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
              hint="Only their feedback starts a review round. Empty: nobody's does."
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
            <Field
              id="settings-quiet-period"
              label="Wait for more comments"
              hint="A round on single comments starts once a reviewer wrote nothing new for this long, an hour after the first at the latest. A review that approves or asks for changes, a failed check and guidance start it at once. 0 never waits."
            >
              <Input
                id="settings-quiet-period"
                value={r.quiet_period}
                disabled={disabled}
                onChange={(e) => set({ quiet_period: e.target.value })}
              />
            </Field>
          </Pair>
          <Pair>
            <Field
              id="settings-comments"
              label="Whose comments the agent reads"
              hint="Trusted: the reporter, assignees, reviewers (on Jira, its trusted users) and Amaru on an issue, only reviewers on the pull request. Anyone: everyone on an issue, and on the pull request when the agent follows guidance. Only reviewers start a review round. When Amaru reviews somebody's pull request, it reads all comments on it. The guard screens them all."
            >
              <Choice
                id="settings-comments"
                label="Whose comments the agent reads"
                value={r.comments}
                choices={COMMENTS}
                disabled={disabled}
                onChange={(comments) => set({ comments })}
              />
            </Field>
          </Pair>
          <Pair>
            <SwitchRow
              id="settings-fix-ci"
              label="Fix failing CI"
              hint="Treat failing check runs on the pull request as review feedback. Failed GitHub Actions jobs are re-run once first, if the account can write to the repository."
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

const ROUNDS = ['1', '2', '3', '5', '10', 'unlimited']

const roundsLabel = (n: string) =>
  n === 'unlimited' ? 'Unlimited' : `${n} ${n === '1' ? 'round' : 'rounds'}`

/** Who reviews the pull requests, in order: a row each, and a select that adds one. */
function ReviewerList({
  value: p,
  reviewers,
  onChange,
  disabled,
  options,
}: {
  value: ProjectSettings
  reviewers: string[]
  onChange: (agents: string[]) => void
  disabled?: boolean
  options: AgentOption[]
}) {
  const left = options.filter((o) => !reviewers.includes(o.key))
  return (
    <Field
      id="settings-pr-reviewers"
      label="Reviewers"
      hint="Each reads the pull request on its own, with its profile's role in mind, such as architecture or documentation. Without one, the project's review agent does it."
    >
      <div className="flex flex-col gap-2">
        {reviewers.length ? (
          <ul className="flex flex-col gap-2" aria-label="Pull request reviewers">
            {reviewers.map((key) => (
              <li
                key={key}
                className="flex items-center gap-2 rounded-md border border-border py-1 pr-1 pl-3"
              >
                <span className="min-w-0 flex-1 truncate text-body-sm">
                  {optionLabel(options, key)}
                </span>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Remove reviewer ${optionLabel(options, key)}`}
                  disabled={disabled}
                  onClick={() => onChange(reviewers.filter((r) => r !== key))}
                >
                  <Trash2 />
                </Button>
              </li>
            ))}
          </ul>
        ) : null}
        <AgentSelect
          id="settings-pr-reviewers"
          label="Add a reviewer"
          defaultLabel="Add a reviewer"
          options={left}
          project={p.repo ? { repo: p.repo, ownAccountsOnly: p.own_accounts_only } : undefined}
          value=""
          disabled={disabled || !left.length}
          onChange={(key) => (key ? onChange([...reviewers, key]) : undefined)}
        />
      </div>
    </Field>
  )
}

/** The backports of merged pull requests to other branches (`backport`). */
export function BackportFields({ value: p, onChange, disabled }: FieldsProps) {
  const b = p.backport ?? noBackport
  const set = (patch: Partial<BackportSettings>) => onChange({ ...p, backport: { ...b, ...patch } })
  return (
    <div className="flex flex-col gap-4">
      <SwitchRow
        id="settings-backport"
        label="Backport merged pull requests"
        hint="Take each pull request that merges from now on with a label that names a branch, and open one with the same change there. The Workflows tab says which workflow does it."
        checked={b.enabled}
        disabled={disabled}
        onChange={(enabled) => set({ enabled })}
      />
      <Field
        id="settings-backport-prefix"
        label="Label prefix"
        hint={`What comes after it is the branch: ${b.label_prefix || 'backport/'}3.x asks for a backport to 3.x.`}
      >
        <Input
          id="settings-backport-prefix"
          value={b.label_prefix}
          disabled={disabled}
          autoComplete="off"
          onChange={(e) => set({ label_prefix: e.target.value })}
        />
      </Field>
    </div>
  )
}

/** The review of the pull requests people open (`pr_review`). */
export function PrReviewFields({
  value: p,
  onChange,
  disabled,
  options,
}: FieldsProps & { options: AgentOption[] }) {
  const r = p.pr_review ?? noPrReview
  const set = (patch: Partial<PrReviewSettings>) =>
    onChange({ ...p, pr_review: { ...r, ...patch } })
  const rounds = String(r.max_rounds)
  return (
    <div className="flex flex-col gap-4">
      <SwitchRow
        id="settings-pr-review"
        label="Review pull requests"
        hint="Take the pull requests people open and review each. The Workflows tab says which workflow does it. Off, you can still ask for one from Claim work."
        checked={r.enabled}
        disabled={disabled}
        onChange={(enabled) => set({ enabled })}
      />
      <Pair>
        <Field
          id="settings-pr-labels"
          label="Only with a label"
          hint="Any of these. Empty, with no review request set either: every pull request opened from now on, by anyone."
        >
          <ListInput
            id="settings-pr-labels"
            value={r.labels}
            disabled={disabled}
            placeholder="needs-review"
            onChange={(labels) => set({ labels })}
          />
        </Field>
        <Field
          id="settings-pr-requested"
          label="Only when a review is requested from"
          hint="GitHub logins; any of these. Use the account the bot runs as, since only its own review answers the request. With a label too, both are needed. Empty: whoever was asked."
        >
          <ListInput
            id="settings-pr-requested"
            value={r.requested_from}
            disabled={disabled}
            placeholder="my-user"
            onChange={(requested_from) => set({ requested_from })}
          />
        </Field>
      </Pair>
      <Field
        id="settings-pr-rounds"
        label="Rounds"
        hint="Each push after a review, or answer of the author in its threads, starts the next one. Asking the bot for a review again always does."
      >
        <Select
          value={rounds}
          disabled={disabled}
          onValueChange={(v) => set({ max_rounds: v === 'unlimited' ? v : Number(v) })}
        >
          <SelectTrigger id="settings-pr-rounds" aria-label="Rounds">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {(ROUNDS.includes(rounds) ? ROUNDS : [rounds, ...ROUNDS]).map((n) => (
              <SelectItem key={n} value={n}>
                {roundsLabel(n)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </Field>
      <Pair>
        <Field
          id="settings-pr-quiet-period"
          label="Wait for the author"
          hint="The next round starts once the author neither answered nor pushed for this long, an hour after the first answer or push at the latest. A review requested from the bot starts it at once. 0 never waits."
        >
          <Input
            id="settings-pr-quiet-period"
            value={r.quiet_period}
            disabled={disabled}
            onChange={(e) => set({ quiet_period: e.target.value })}
          />
        </Field>
        <Field
          id="settings-pr-max-open"
          label="Reviews at work at once"
          hint="Queued, running or blocked; not those waiting for their author. The rest wait for a later poll, and a review you claim is never refused. Empty: no limit."
        >
          <Input
            id="settings-pr-max-open"
            type="number"
            min={1}
            value={r.max_open ?? ''}
            disabled={disabled}
            placeholder="No limit"
            onChange={(e) => set({ max_open: maxOpen(e.target.value) })}
          />
        </Field>
      </Pair>
      <ReviewerList
        value={p}
        reviewers={r.agents}
        disabled={disabled}
        options={options}
        onChange={(agents) => set({ agents })}
      />
      <SwitchRow
        id="settings-pr-verdict"
        label="Approve or request changes"
        hint="One reviewer that asks for changes decides; an approval takes all of them. Off, the review only comments."
        checked={r.verdict}
        disabled={disabled}
        onChange={(verdict) => set({ verdict })}
      />
      <SwitchRow
        id="settings-pr-own"
        label="Review Amaru's own pull requests"
        hint="Needs a reviewing account (review_token_env in the daemon file): GitHub takes no verdict from the account that opened a pull request. The ticket that opened it addresses the review as any reviewer's."
        checked={r.own}
        disabled={disabled}
        onChange={(own) => set({ own })}
      />
      <SwitchRow
        id="settings-pr-read-only"
        label="Read-only reviewers"
        hint="They read the pull request, write only their review, and reach no network but the model's. Claude Code, Codex, OpenCode and Grok Build can; IBM Bob, oh-my-pi and Kimi Code cannot. Off, they have all the rights of their runtime on code nobody has checked yet."
        checked={r.access === 'read_only'}
        disabled={disabled}
        onChange={(on) => set({ access: on ? 'read_only' : 'full' })}
      />
      {reviewFooters.map(({ key, label, hint }) => (
        <Field key={key} id={`settings-pr-footer-${key}`} label={label} hint={hint}>
          <Input
            id={`settings-pr-footer-${key}`}
            value={r.footers[key]}
            disabled={disabled}
            autoComplete="off"
            onChange={(e) => set({ footers: { ...r.footers, [key]: e.target.value } })}
          />
        </Field>
      ))}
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
          hint="Optional: run in worktrees kept for review, blocked or waiting for a slot, never in pull requests Amaru reviews. The checkout and uncommitted work stay."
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

/** The accounts to limit to the project with the next save. */
export interface Limit {
  accounts: string[]
  onChange: (accounts: string[]) => void
}

/**
 * The accounts this project's agents may sign in with, the switch that takes
 * only accounts limited to it, and limiting one to it. The daemon checks the
 * same rule every time an agent turn starts.
 */
export function AccountsFields({
  value: p,
  onChange,
  disabled,
  limit,
}: FieldsProps & { limit: Limit }) {
  const accounts = useQuery(accountsQuery)
  const statuses = useAccountStatuses()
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
            const saved = a.projects ?? []
            const here = saved.some((r) => r.toLowerCase() === p.repo.toLowerCase())
            const chosen = limit.accounts.includes(a.id)
            const projects = chosen ? [...saved, p.repo] : saved
            const why = accountRefusal(projects, scope)
            const limited = projects.length > 0
            const who = identityLine(statuses[a.id])
            return (
              <li
                key={a.id}
                className={`flex flex-wrap items-center gap-3 px-3 py-2.5 not-first:border-t sm:flex-nowrap ${why ? 'opacity-60' : ''}`}
              >
                {why ? (
                  <Ban aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                ) : (
                  <CircleCheck aria-hidden className="size-4 shrink-0 text-success" />
                )}
                <div className="flex min-w-0 flex-1 basis-3/4 flex-col sm:basis-0">
                  <span className="truncate text-control">{a.name}</span>
                  {who ? <span className="text-label font-normal wrap-anywhere">{who}</span> : null}
                  <span className="truncate text-label text-muted-foreground">{a.runtime}</span>
                </div>
                <Badge tone={limited && !why ? 'success' : 'neutral'}>
                  {limited ? <Lock aria-hidden /> : <Globe aria-hidden />}
                  {scopeLabel(projects)}
                </Badge>
                {here ? null : (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={disabled}
                    aria-pressed={chosen}
                    aria-label={`Assign ${a.name} to this project`}
                    title={
                      saved.length
                        ? 'It keeps the projects it has.'
                        : 'Other projects can no longer use it.'
                    }
                    onClick={() =>
                      limit.onChange(
                        chosen
                          ? limit.accounts.filter((id) => id !== a.id)
                          : [...limit.accounts, a.id],
                      )
                    }
                  >
                    {chosen ? 'Undo' : 'Assign'}
                  </Button>
                )}
                <span className="w-20 text-label text-muted-foreground">
                  {why ? 'not allowed' : 'may run'}
                </span>
              </li>
            )
          })}
        </ul>
      ) : null}
      <p className="text-label text-muted-foreground">
        Assigning limits an account to the projects it is assigned to. Take one away on Agents →
        Accounts → Projects.
      </p>
    </div>
  )
}
