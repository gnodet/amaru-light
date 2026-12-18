import { useForm, useStore } from '@tanstack/react-form'
import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { LoaderCircle, TriangleAlert } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { toast } from '@/components/ui/toast'
import { errorText } from '@/components/app/page'
import { infoQuery, resolveRef, useClaim } from '@/lib/api/queries'
import type { AdoptMode, Level, ResolvedRef } from '@/lib/api/types'
import { canAnalyze, claimChoice, claimModes } from '@/lib/claim'
import { stateLabel } from '@/lib/tickets'
import { AgentSelect } from '../agent-select'

/** Minimum length before we try to resolve the reference. */
const MIN_REF_LENGTH = 5

/** Extract repo and number from `owner/name#N`. */
function parseRef(text: string): { repo: string; number: number } | null {
  const trimmed = text.trim()
  const gh = trimmed.match(/^https:\/\/github\.com\/([^/]+\/[^/]+)\/(?:issues|pull)\/(\d+)/)
  let repo: string | undefined
  let num: string | undefined
  if (gh) {
    repo = gh[1]
    num = gh[2]
  } else {
    const idx = trimmed.indexOf('#')
    if (idx < 0) return null
    repo = trimmed.slice(0, idx)
    num = trimmed.slice(idx + 1)
  }
  if (!repo || !num) return null
  const number = Number(num)
  if (!Number.isFinite(number) || number <= 0) return null
  if (repo.split('/').length !== 2) return null
  return { repo, number }
}

/** Claim an issue or adopt a PR — the daemon queues a ticket for it. */
export function ClaimDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const navigate = useNavigate()
  const { data: info } = useQuery(infoQuery)
  const claim = useClaim()
  const [refused, setRefused] = useState<string | null>(null)
  // Why the reference could not be resolved, as the daemon said: the button
  // stays disabled, and this says why.
  const [resolveError, setResolveError] = useState<string | null>(null)
  const [resolved, setResolved] = useState<ResolvedRef | null>(null)
  const [resolving, setResolving] = useState(false)
  const debounceRef = useRef<ReturnType<typeof setTimeout>>(null)
  const resolveSeqRef = useRef(0)

  const isPr = resolved?.kind === 'pull_request'
  const isExternal = isPr && resolved.external
  const hasExistingPr = !isPr && (resolved?.existing_prs?.length ?? 0) > 0
  // Babysit pushes to the pull request's own branch, so it needs access there.
  const canBabysit = isPr ? resolved.maintainer_can_modify || !isExternal : !!resolved?.can_adopt
  // A ticket that waits for a person to choose a mode takes the choice here.
  const awaitingMode = resolved?.existing_ticket?.awaiting_mode
  const claimContext = {
    isPr,
    hasExistingPr,
    own: !!resolved?.own,
    awaitingMode: awaitingMode != null,
  }
  const analyzable = canAnalyze(claimContext)
  // Whether the resolved reference's project tracks GitHub issues. For a Jira
  // or tickets_from project, a `me/app#N` reference is refused, so existing-PR
  // numbers link to the pull request on GitHub instead of re-resolving.
  const resolvedProject = info?.projects.find(
    (p) => p.repo.toLowerCase() === (resolved?.repo ?? '').toLowerCase(),
  )
  const githubKind = resolvedProject ? !resolvedProject.jira && !resolvedProject.tickets_from : true

  const form = useForm({
    defaultValues: {
      issue: '',
      agent: '',
      analyze: false,
      adopt_mode: '' as '' | AdoptMode,
      effort: 'auto',
      plan: 'auto',
    },
    onSubmit: async ({ value, formApi }) => {
      try {
        const result = await claim.mutateAsync({
          issue: value.issue.trim(),
          agent: value.agent,
          // An analysis adopts nothing, and a pull request is never analyzed.
          ...claimModes(claimContext, value),
          effort: value.effort === 'auto' ? undefined : (value.effort as Level),
          plan: value.plan === 'auto' ? undefined : value.plan === 'yes',
        })
        const t = result.ticket
        if (result.outcome === 'queued') {
          toast.success(`Queued ${t.reference} as ticket ${t.id}`)
        } else {
          toast.info(`${t.reference} already has ticket ${t.id}`, `It is ${stateLabel(t.state)}.`)
        }
        formApi.reset()
        setResolved(null)
        handleOpenChange(false)
        void navigate({ to: '/tickets/$id', params: { id: t.id } })
      } catch (error) {
        setRefused(errorText(error))
      }
    },
  })

  // Own work offers no choice: hide the selector and babysit implicitly. When
  // ownership is unknown, `own` is false, so the selector stays as an escape.
  // An analysis of an issue adopts nothing, so it asks for no mode.
  const analyze = useStore(form.store, (s) => s.values.analyze)
  const showAdoptMode = claimChoice(claimContext, analyze).show

  const prevOpenRef = useRef(false)
  useEffect(() => {
    if (open && !prevOpenRef.current) {
      const value = form.state.values.issue.trim()
      if (value.length >= MIN_REF_LENGTH) {
        scheduleResolve(value)
      }
    }
    prevOpenRef.current = open
  })

  function handleOpenChange(next: boolean) {
    if (!next && debounceRef.current) clearTimeout(debounceRef.current)
    onOpenChange(next)
  }

  function scheduleResolve(value: string) {
    if (debounceRef.current) clearTimeout(debounceRef.current)
    const trimmed = value.trim()
    setResolveError(null)
    // A lookup still running answers for text that is gone: ignore it.
    const seq = ++resolveSeqRef.current
    if (trimmed.length < MIN_REF_LENGTH) {
      setResolved(null)
      setResolving(false)
      return
    }
    setResolving(true)
    form.setFieldValue('adopt_mode', '')
    debounceRef.current = setTimeout(() => {
      resolveRef(trimmed)
        .then((r) => {
          if (resolveSeqRef.current === seq) setResolved(r)
        })
        .catch((error: unknown) => {
          if (resolveSeqRef.current === seq) {
            setResolved(null)
            setResolveError(errorText(error))
          }
        })
        .finally(() => {
          if (resolveSeqRef.current === seq) setResolving(false)
        })
    }, 400)
  }

  const options = info?.agent_options ?? []
  // A fork whose issues a project takes, to show that its references are accepted.
  const forkIssues = info?.projects.find((p) => p.settings.intake.fork_issues && p.settings.fork)
    ?.settings.fork

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Claim work</DialogTitle>
          <DialogDescription>
            Enter an issue or pull request reference. The daemon queues a ticket and starts when a
            worker slot is free.
            {forkIssues
              ? ` An issue of a project's fork, such as ${forkIssues}#12, works on the fork first and is promoted upstream once you approve it.`
              : ''}
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-5"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          <form.Field
            name="issue"
            validators={{
              onChange: ({ value }) =>
                value.trim()
                  ? undefined
                  : 'Enter a reference: owner/name#42, an issue URL, a PR URL or a Jira key.',
            }}
          >
            {(field) => {
              const errors = [
                ...(field.state.meta.isTouched ? field.state.meta.errors : []),
                ...(refused ? [refused] : []),
                ...(resolveError && !resolving ? [resolveError] : []),
              ]
              return (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-issue">
                    Issue or pull request
                    {resolving ? (
                      <LoaderCircle className="ml-1 inline size-3.5 animate-spin text-muted-foreground" />
                    ) : null}
                  </Label>
                  <Input
                    id="claim-issue"
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="owner/name#42, issue URL, PR URL or Jira key"
                    className="font-mono"
                    value={field.state.value}
                    onChange={(e) => {
                      setRefused(null)
                      field.handleChange(e.target.value)
                      scheduleResolve(e.target.value)
                    }}
                    onBlur={field.handleBlur}
                    aria-invalid={errors.length > 0}
                    aria-describedby="claim-issue-error"
                  />
                  {resolved ? (
                    <p className="text-label text-muted-foreground">
                      {isPr ? 'Pull request' : 'Issue'}
                      {resolved.name ? ` ${resolved.name}` : ''}
                      {resolved.title ? `: ${resolved.title}` : ''}
                    </p>
                  ) : null}
                  <p id="claim-issue-error" role="alert" className="text-label text-destructive">
                    {errors.join(' ')}
                  </p>
                </div>
              )
            }}
          </form.Field>
          {isPr && resolved.closes && resolved.closes.length > 0 ? (
            <div className="flex gap-2.5 rounded-md border border-info/40 bg-info/5 p-3 text-body-sm">
              <TriangleAlert className="mt-0.5 size-4 shrink-0 text-info" />
              <p>
                This PR closes{' '}
                {resolved.closes.map((n, i) => (
                  <span key={n}>
                    {i > 0 ? ', ' : ''}
                    <button
                      type="button"
                      className="font-medium underline underline-offset-2"
                      onClick={() => {
                        const repo =
                          resolved?.repo ?? parseRef(form.state.values.issue.trim())?.repo
                        if (repo) {
                          const ref = `${repo}#${n}`
                          form.setFieldValue('issue', ref)
                          scheduleResolve(ref)
                        }
                      }}
                    >
                      #{n}
                    </button>
                  </span>
                ))}
                . Consider claiming the issue instead so the full workflow runs.
              </p>
            </div>
          ) : null}
          {!isPr && resolved?.existing_prs && resolved.existing_prs.length > 0 ? (
            <div className="flex gap-2.5 rounded-md border border-info/40 bg-info/5 p-3 text-body-sm">
              <TriangleAlert className="mt-0.5 size-4 shrink-0 text-info" />
              <p>
                This issue already has{' '}
                {resolved.existing_prs.length === 1 ? 'a pull request' : 'pull requests'}:{' '}
                {resolved.existing_prs.map((n, i) => (
                  <span key={n}>
                    {i > 0 ? ', ' : ''}
                    {githubKind ? (
                      <button
                        type="button"
                        className="font-medium underline underline-offset-2"
                        onClick={() => {
                          const repo =
                            resolved?.repo ?? parseRef(form.state.values.issue.trim())?.repo
                          if (repo) {
                            const ref = `${repo}#${n}`
                            form.setFieldValue('issue', ref)
                            scheduleResolve(ref)
                          }
                        }}
                      >
                        #{n}
                      </button>
                    ) : (
                      <a
                        href={`https://github.com/${resolved.repo}/pull/${n}`}
                        target="_blank"
                        rel="noreferrer"
                        className="font-medium underline underline-offset-2"
                      >
                        #{n}
                      </a>
                    )}
                  </span>
                ))}
                .{' '}
                {analyze && analyzable
                  ? 'An analysis leaves it alone.'
                  : showAdoptMode
                    ? 'Choose how to adopt it below.'
                    : `Amaru will continue ${resolved.existing_prs.length === 1 ? 'it' : 'one of them'}.`}
              </p>
            </div>
          ) : null}
          {isExternal ? (
            <div
              className={`flex gap-2.5 rounded-md border p-3 text-body-sm ${
                resolved.maintainer_can_modify
                  ? 'border-info/40 bg-info/5'
                  : 'border-destructive/40 bg-destructive/5'
              }`}
            >
              <TriangleAlert
                className={`mt-0.5 size-4 shrink-0 ${resolved.maintainer_can_modify ? 'text-info' : 'text-destructive'}`}
              />
              <p>
                {resolved.maintainer_can_modify ? (
                  <>
                    This PR belongs to <span className="font-medium">{resolved.author}</span>, who
                    allows maintainer edits. Babysit mode will push commits to their branch.
                  </>
                ) : (
                  <>
                    This PR belongs to <span className="font-medium">{resolved.author}</span> and
                    does not allow maintainer edits. Use takeover to work on a bot-owned branch.
                  </>
                )}
              </p>
            </div>
          ) : null}
          {resolved?.existing_ticket && awaitingMode ? (
            <div className="flex gap-2.5 rounded-md border border-info/40 bg-info/5 p-3 text-body-sm">
              <TriangleAlert className="mt-0.5 size-4 shrink-0 text-info" />
              <p>
                <Link
                  to="/tickets/$id"
                  params={{ id: resolved.existing_ticket.id }}
                  className="font-medium underline underline-offset-2"
                  onClick={() => handleOpenChange(false)}
                >
                  Ticket {resolved.existing_ticket.id}
                </Link>{' '}
                {showAdoptMode
                  ? `waits for you to choose how to adopt PR #${awaitingMode}. Choosing goes on with it.`
                  : `waits for a mode for PR #${awaitingMode}. Submitting continues it.`}
              </p>
            </div>
          ) : null}
          {resolved?.existing_ticket && !awaitingMode ? (
            <div className="flex gap-2.5 rounded-md border border-warning/40 bg-warning/5 p-3 text-body-sm">
              <TriangleAlert className="mt-0.5 size-4 shrink-0 text-warning" />
              <p>
                Already covered by{' '}
                <Link
                  to="/tickets/$id"
                  params={{ id: resolved.existing_ticket.id }}
                  className="font-medium underline underline-offset-2"
                  onClick={() => handleOpenChange(false)}
                >
                  ticket {resolved.existing_ticket.id}
                </Link>{' '}
                ({stateLabel(resolved.existing_ticket.state)}).
              </p>
            </div>
          ) : null}
          {showAdoptMode ? (
            <form.Field name="adopt_mode">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label>Adoption mode</Label>
                  <ToggleGroup
                    type="single"
                    value={field.state.value}
                    onValueChange={(v) => field.handleChange((v || '') as '' | AdoptMode)}
                    className="grid grid-cols-2"
                  >
                    <ToggleGroupItem value="takeover" className="flex flex-col items-start py-2">
                      <span className="font-medium">Takeover</span>
                      <span className="text-label font-normal text-muted-foreground">
                        New PR on a bot-owned branch
                      </span>
                    </ToggleGroupItem>
                    <ToggleGroupItem
                      value="babysit"
                      disabled={!canBabysit}
                      className="flex flex-col items-start py-2"
                    >
                      <span className="font-medium">Babysit</span>
                      <span className="text-label font-normal text-muted-foreground">
                        Push to the PR&apos;s branch
                        {!canBabysit && ' (no access)'}
                      </span>
                    </ToggleGroupItem>
                  </ToggleGroup>
                </div>
              )}
            </form.Field>
          ) : null}
          {options.length > 0 ? (
            <form.Field name="agent">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-agent">Agent</Label>
                  <form.Subscribe selector={(s) => s.values.issue}>
                    {(issue) => {
                      // Agents the project refuses are disabled once the
                      // reference names it; the daemon refuses them anyway. The
                      // resolved repo covers Jira keys, which `parseRef` cannot.
                      const repo = resolved?.repo ?? parseRef(issue.trim())?.repo
                      const project = repo
                        ? info?.projects.find((p) => p.repo.toLowerCase() === repo.toLowerCase())
                        : undefined
                      return (
                        <AgentSelect
                          id="claim-agent"
                          options={options}
                          value={field.state.value}
                          onChange={field.handleChange}
                          label="Agent for the claimed work"
                          defaultLabel="Project default"
                          project={
                            project
                              ? { repo: project.repo, ownAccountsOnly: project.own_accounts_only }
                              : undefined
                          }
                        />
                      )
                    }}
                  </form.Subscribe>
                </div>
              )}
            </form.Field>
          ) : null}
          <form.Field name="analyze">
            {(field) => (
              <div
                className={
                  'flex items-start justify-between gap-4 rounded-md border border-border p-3' +
                  (analyzable ? '' : ' opacity-50')
                }
              >
                <div className="flex flex-col gap-0.5">
                  <Label htmlFor="claim-analyze">Analyze only</Label>
                  <p className="text-label font-normal text-muted-foreground">
                    The agent studies the issue and posts its analysis as a comment, without
                    changing code.
                  </p>
                </div>
                <Switch
                  id="claim-analyze"
                  checked={field.state.value && analyzable}
                  onCheckedChange={field.handleChange}
                  disabled={!analyzable}
                />
              </div>
            )}
          </form.Field>
          <div className="grid grid-cols-2 gap-4">
            <form.Field name="effort">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-effort">Effort</Label>
                  <Select value={field.state.value} onValueChange={field.handleChange}>
                    <SelectTrigger id="claim-effort" aria-label="Effort for the claimed issue">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="auto" description="Triage or the project default decides">
                        Auto
                      </SelectItem>
                      <SelectItem value="lite">Lite</SelectItem>
                      <SelectItem value="balanced">Balanced</SelectItem>
                      <SelectItem value="max">Max</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
              )}
            </form.Field>
            <form.Field name="plan">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-plan">Plan phase</Label>
                  <Select value={field.state.value} onValueChange={field.handleChange}>
                    <SelectTrigger id="claim-plan" aria-label="Plan phase for the claimed issue">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="auto" description="The project's plan setting decides">
                        Auto
                      </SelectItem>
                      <SelectItem value="yes">Plan first</SelectItem>
                      <SelectItem value="no">Skip the plan</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
              )}
            </form.Field>
          </div>
          <DialogFooter>
            <Button onClick={() => handleOpenChange(false)}>Cancel</Button>
            <form.Subscribe
              selector={(s) => [s.canSubmit, s.isSubmitting, s.values.adopt_mode] as const}
            >
              {([canSubmit, submitting, adoptMode]) => {
                const needsResolve = !resolved && !resolving
                const needsAdoptMode = showAdoptMode && !adoptMode
                const duplicate = !!resolved?.existing_ticket && !awaitingMode
                const blocked =
                  !canSubmit ||
                  submitting ||
                  resolving ||
                  needsResolve ||
                  needsAdoptMode ||
                  duplicate
                return (
                  <Button type="submit" variant="primary" disabled={blocked}>
                    {submitting ? <LoaderCircle className="animate-spin" /> : null}
                    {awaitingMode
                      ? showAdoptMode
                        ? 'Choose'
                        : 'Continue'
                      : isPr
                        ? 'Adopt'
                        : 'Claim'}
                  </Button>
                )
              }}
            </form.Subscribe>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
