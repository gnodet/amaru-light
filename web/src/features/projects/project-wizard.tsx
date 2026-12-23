import { useNavigate } from '@tanstack/react-router'
import { ArrowLeft, ArrowRight, Check, LoaderCircle, Search } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/app/page'
import { Stepper } from '@/components/app/stepper'
import { Badge } from '@/components/ui/badge'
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
import { toast } from '@/components/ui/toast'
import { Field } from '@/features/agents/field'
import { useRepoLookup, useSaveProject } from '@/lib/api/config-queries'
import { useAccessCheck } from './access-status'
import { firstAllowed } from '@/lib/agents'
import type { AgentOption, ProjectSettings } from '@/lib/api/types'
import { cleaned, newProject, settingsProblem, sourceOf } from '@/lib/project-settings'
import { isRepo } from '@/lib/setup'
import {
  AgentFields,
  ChecksFields,
  Pair,
  ReviewFields,
  SourceFields,
  type FieldsProps,
} from './settings-fields'

const STEPS = ['Repository', 'Ticket source', 'Agent', 'Checks']

/** Whether a permission lets the account push. */
const canWrite = (permission: string | null) => /ADMIN|MAINTAIN|WRITE/.test(permission ?? '')

function RepositoryStep({ value: p, onChange, bot }: FieldsProps & { bot: string | null }) {
  const lookup = useRepoLookup()
  const current = lookup.variables?.trim() === p.repo.trim()
  const found = current ? lookup.data : undefined
  const look = () =>
    lookup.mutate(p.repo, {
      onSuccess: (r) => {
        if (r.default_branch) onChange({ ...p, base_branch: r.default_branch })
      },
    })
  return (
    <>
      <div className="flex items-end gap-2">
        <Field id="wizard-repo" label="Repository">
          <Input
            id="wizard-repo"
            value={p.repo}
            placeholder="acme/web-app"
            autoComplete="off"
            onChange={(e) => onChange({ ...p, repo: e.target.value })}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && isRepo(p.repo)) look()
            }}
          />
        </Field>
        <Button variant="outline" disabled={!isRepo(p.repo) || lookup.isPending} onClick={look}>
          {lookup.isPending ? <LoaderCircle className="animate-spin" /> : <Search />}
          Look up
        </Button>
      </div>
      {found ? (
        <div className="flex items-center gap-2.5 rounded-md bg-muted p-3">
          <span className="min-w-0 flex-1 text-label font-normal text-muted-foreground">
            {found.private ? 'Private' : 'Public'} · default branch {found.default_branch ?? '—'} ·{' '}
            {bot ?? 'the bot'} {canWrite(found.permission) ? 'can write' : 'cannot write'}
          </span>
          <Badge tone={canWrite(found.permission) ? 'success' : 'warning'}>
            {canWrite(found.permission) ? 'Write' : found.permission ? 'Read' : 'No access'}
          </Badge>
        </div>
      ) : current && lookup.error ? (
        <p role="alert" className="text-label text-destructive">
          {errorText(lookup.error)}
        </p>
      ) : null}
      <Pair>
        <Field id="wizard-base" label="Base branch" hint="Filled from the lookup.">
          <Input
            id="wizard-base"
            value={p.base_branch}
            onChange={(e) => onChange({ ...p, base_branch: e.target.value })}
          />
        </Field>
        <Field id="wizard-fork" label="Fork" hint="Optional">
          <Input
            id="wizard-fork"
            value={p.fork ?? ''}
            placeholder="owner/name"
            onChange={(e) => onChange({ ...p, fork: e.target.value || null })}
          />
        </Field>
      </Pair>
    </>
  )
}

/** What a step needs before Next, or null. */
function stepProblem(step: number, p: ProjectSettings): string | null {
  const problem = settingsProblem(cleaned(p))
  if (!problem) return null
  const owner: Record<number, RegExp> = {
    0: /repository is|base branch|fork/,
    1: /ticket repository|another repository|Jira|label or an assignee/,
    2: /agent/,
    3: /check|duration/,
  }
  for (let i = 0; i <= step; i++) if (owner[i]?.test(problem)) return problem
  return null
}

function sourceText(p: ProjectSettings): string {
  const source = sourceOf(p)
  const labels = p.intake.labels.length ? `, label ${p.intake.labels.join(', ')}` : ''
  if (source === 'jira') return `Tickets: Jira ${p.jira?.project ?? ''}${labels}`
  if (source === 'other')
    return `Tickets: issues of ${p.tickets_from ?? ''}${p.tickets_work === 'implement' ? ', implemented here' : ', tests here'}${labels}`
  return `Tickets: its issues${labels}`
}

/** Add a project: repository, ticket source, agent, checks. */
export function ProjectWizard({
  open,
  onOpenChange,
  options,
  bot = null,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  options: AgentOption[]
  bot?: string | null
}) {
  const save = useSaveProject()
  const access = useAccessCheck()
  const navigate = useNavigate()
  const [step, setStep] = useState(0)
  // A new project is in no account's list yet: start with an agent whose
  // account is open to any project.
  const [p, setP] = useState(() => newProject(firstAllowed(options, { repo: '' })?.key ?? ''))
  const [error, setError] = useState<string | null>(null)
  const props: FieldsProps = {
    value: p,
    onChange: (next) => {
      setError(null)
      setP(next)
    },
  }
  const repo = p.repo.trim()
  const agent = options.find((o) => o.key === p.agent)?.label ?? p.agent
  const descriptions = [
    "Amaru takes this repository's work and opens pull requests on it.",
    `${repo} · where its issues come from.`,
    `${repo} · who works on its tickets.`,
    'Commands that must pass before a pull request opens. You can skip this.',
  ]
  const next = () => {
    const problem = stepProblem(step, p)
    if (problem) return setError(problem)
    setStep(step + 1)
  }
  const create = () => {
    const project = cleaned(p)
    const problem = settingsProblem(project)
    if (problem) return setError(problem)
    save.mutate(project, {
      onSuccess: (saved) => {
        toast.success(`Added ${saved.repo}`)
        // Warn, never refuse: the project card shows the report.
        access.run(saved.repo)
        onOpenChange(false)
        const [owner = '', name = ''] = saved.repo.split('/')
        void navigate({ to: '/projects/$owner/$name', params: { owner, name } })
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90dvh] max-w-xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Add project</DialogTitle>
          <DialogDescription>{descriptions[step]}</DialogDescription>
        </DialogHeader>
        <Stepper steps={STEPS} current={step} />
        <div className="flex flex-col gap-4">
          {step === 0 ? <RepositoryStep {...props} bot={bot} /> : null}
          {step === 1 ? <SourceFields {...props} withLabels /> : null}
          {step === 2 ? (
            <>
              <AgentFields {...props} options={options} withTimeouts={false} />
              <ReviewFields {...props} options={options} compact />
            </>
          ) : null}
          {step === 3 ? (
            <>
              <ChecksFields {...props} withRounds={false} />
              <div className="flex flex-col gap-1 rounded-md bg-muted p-3 text-label font-normal text-muted-foreground">
                <span>
                  {repo} → {p.base_branch}
                </span>
                <span>{sourceText(p)}</span>
                <span>Agent: {agent}</span>
                <span>Everything else: defaults, change it on Settings</span>
              </div>
            </>
          ) : null}
          {error ? (
            <p role="alert" className="text-label text-destructive">
              {error}
            </p>
          ) : null}
        </div>
        <DialogFooter className="sm:justify-between">
          {step === 0 ? (
            <Button variant="ghost" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
          ) : (
            <Button
              variant="ghost"
              onClick={() => {
                setError(null)
                setStep(step - 1)
              }}
            >
              <ArrowLeft />
              Back
            </Button>
          )}
          {step < STEPS.length - 1 ? (
            <Button variant="primary" disabled={step === 0 && !isRepo(p.repo)} onClick={next}>
              <ArrowRight />
              Next
            </Button>
          ) : (
            <Button variant="primary" disabled={save.isPending} onClick={create}>
              {save.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
              Create project
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
