import { useForm } from '@tanstack/react-form'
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
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import { errorText } from '@/components/app/page'
import { infoQuery, resolveRef, useClaim } from '@/lib/api/queries'
import type { AdoptMode, ResolvedRef } from '@/lib/api/types'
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
  const [resolved, setResolved] = useState<ResolvedRef | null>(null)
  const [resolving, setResolving] = useState(false)
  const debounceRef = useRef<ReturnType<typeof setTimeout>>(null)
  const resolveSeqRef = useRef(0)

  const isPr = resolved?.kind === 'pull_request'
  const isExternal = isPr && resolved.external
  const hasExistingPr = !isPr && resolved?.can_adopt && (resolved.existing_prs?.length ?? 0) > 0
  const showAdoptMode = isPr || hasExistingPr

  const canBabysit = isPr ? resolved.maintainer_can_modify || !isExternal : hasExistingPr

  const form = useForm({
    defaultValues: { issue: '', agent: '', analyze: false, adopt_mode: '' as '' | AdoptMode },
    onSubmit: async ({ value, formApi }) => {
      try {
        const result = await claim.mutateAsync({
          issue: value.issue.trim(),
          agent: value.agent,
          analyze: value.analyze,
          adopt_mode: value.adopt_mode || undefined,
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
    if (trimmed.length < MIN_REF_LENGTH) {
      setResolved(null)
      setResolving(false)
      return
    }
    setResolving(true)
    const seq = ++resolveSeqRef.current
    debounceRef.current = setTimeout(() => {
      resolveRef(trimmed)
        .then((r) => {
          if (resolveSeqRef.current === seq) setResolved(r)
        })
        .catch(() => {
          if (resolveSeqRef.current === seq) setResolved(null)
        })
        .finally(() => {
          if (resolveSeqRef.current === seq) setResolving(false)
        })
    }, 400)
  }

  const options = info?.agent_options ?? []

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Claim work</DialogTitle>
          <DialogDescription>
            Enter an issue or pull request reference. The daemon queues a ticket and starts when a
            worker slot is free.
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
                        const repo = parseRef(form.state.values.issue.trim())?.repo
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
            <div
              className={`flex gap-2.5 rounded-md border p-3 text-body-sm ${
                resolved.can_adopt ? 'border-info/40 bg-info/5' : 'border-warning/40 bg-warning/5'
              }`}
            >
              <TriangleAlert
                className={`mt-0.5 size-4 shrink-0 ${resolved.can_adopt ? 'text-info' : 'text-warning'}`}
              />
              <p>
                This issue already has{' '}
                {resolved.existing_prs.length === 1 ? 'a pull request' : 'pull requests'}:{' '}
                {resolved.existing_prs.map((n, i) => (
                  <span key={n}>
                    {i > 0 ? ', ' : ''}
                    <button
                      type="button"
                      className="font-medium underline underline-offset-2"
                      onClick={() => {
                        const repo = parseRef(form.state.values.issue.trim())?.repo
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
                .{' '}
                {resolved.can_adopt
                  ? 'The lifecycle will adopt it when it starts.'
                  : 'The daemon cannot push to it — claiming will implement from scratch.'}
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
                    allows maintainer edits. Adopting it will push commits to their branch.
                  </>
                ) : (
                  <>
                    This PR belongs to <span className="font-medium">{resolved.author}</span> and
                    does not allow maintainer edits. The daemon will not be able to push to this
                    branch.
                  </>
                )}
              </p>
            </div>
          ) : null}
          {resolved?.existing_ticket ? (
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
                  <div className="grid grid-cols-2 gap-2">
                    <button
                      type="button"
                      onClick={() => field.handleChange('takeover')}
                      className={`rounded-md border p-2.5 text-left text-body-sm ${
                        field.state.value === 'takeover'
                          ? 'border-primary bg-primary/5 ring-1 ring-primary'
                          : 'border-border'
                      }`}
                    >
                      <span className="font-medium">Takeover</span>
                      <p className="mt-0.5 text-muted-foreground">
                        Open a new PR on a bot-owned branch.
                      </p>
                    </button>
                    <button
                      type="button"
                      onClick={() => canBabysit && field.handleChange('babysit')}
                      className={`rounded-md border p-2.5 text-left text-body-sm ${
                        field.state.value === 'babysit'
                          ? 'border-primary bg-primary/5 ring-1 ring-primary'
                          : 'border-border'
                      } ${!canBabysit ? 'cursor-not-allowed opacity-50' : ''}`}
                      aria-disabled={!canBabysit}
                    >
                      <span className="font-medium">Babysit</span>
                      <p className="mt-0.5 text-muted-foreground">
                        Push to the PR&apos;s own branch.
                        {!canBabysit && ' Requires push access.'}
                      </p>
                    </button>
                  </div>
                </div>
              )}
            </form.Field>
          ) : null}
          {options.length > 0 ? (
            <form.Field name="agent">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-agent">Agent</Label>
                  <AgentSelect
                    id="claim-agent"
                    options={options}
                    value={field.state.value}
                    onChange={field.handleChange}
                    label="Agent for the claimed work"
                    defaultLabel="Project default"
                  />
                </div>
              )}
            </form.Field>
          ) : null}
          <form.Field name="analyze">
            {(field) => (
              <div
                className={
                  'flex items-start justify-between gap-4 rounded-md border border-border p-3' +
                  (isPr ? ' opacity-50' : '')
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
                  checked={field.state.value}
                  onCheckedChange={field.handleChange}
                  disabled={isPr}
                />
              </div>
            )}
          </form.Field>
          <DialogFooter>
            <Button onClick={() => handleOpenChange(false)}>Cancel</Button>
            <form.Subscribe
              selector={(s) => [s.canSubmit, s.isSubmitting, s.values.adopt_mode] as const}
            >
              {([canSubmit, submitting, adoptMode]) => {
                const needsResolve = !resolved && !resolving
                const needsAdoptMode = showAdoptMode && !adoptMode
                const duplicate = !!resolved?.existing_ticket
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
                    {isPr ? 'Adopt' : 'Claim'}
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
