import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Check, LoaderCircle } from 'lucide-react'
import { useState } from 'react'
import { Callout, errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { toast } from '@/components/ui/toast'
import { checksQuery, setupQuery, useCompleteSetup } from '@/lib/api/config-queries'
import { infoQuery } from '@/lib/api/queries'
import { resumeStep, STEPS, stepDone, stepFails, type StepId } from '@/lib/setup'
import { cn } from '@/lib/utils'
import { useDocumentTitle } from '@/lib/use-document-title'
import {
  CheckList,
  CheckStep,
  GithubStep,
  PolicyStep,
  ProjectStep,
  RuntimeStep,
  type Nav,
} from './steps'

const INTRO: Record<StepId, string> = {
  check: 'What the daemon needs before it can work. Fix what fails, or continue and fix it later.',
  github:
    'Amaru reads issues and opens pull requests as one GitHub account, through gh. Use a separate bot account when you can.',
  runtime:
    'Amaru drives an agent CLI to do the work. Pick one, install it if it is missing, and sign in an account.',
  project:
    'The repository Amaru takes issues from: which issues it claims and how it checks its work.',
  policy:
    'How much Amaru does at once and what it screens. The defaults suit most installations; change them later in Settings.',
  review: 'What Amaru will do. Finish to start working; everything stays editable.',
}

function Stepper({ step, onStep }: { step: StepId; onStep: (s: StepId) => void }) {
  const checks = useQuery(checksQuery).data?.checks ?? []
  const at = STEPS.findIndex((s) => s.id === step)
  return (
    <ol className="flex flex-col gap-1" aria-label="Setup steps">
      {STEPS.map((s, i) => {
        const done = !stepFails(s.id, checks) && (i < at || stepDone(s.id, checks))
        const current = s.id === step
        return (
          <li key={s.id}>
            <button
              type="button"
              aria-current={current ? 'step' : undefined}
              onClick={() => onStep(s.id)}
              className={cn(
                'flex w-full items-center gap-3 rounded-md px-3 py-2 text-left transition-colors',
                current ? 'bg-accent' : 'hover:bg-secondary',
              )}
            >
              <span
                className={cn(
                  'flex size-6 shrink-0 items-center justify-center rounded-full border text-label',
                  current && 'border-primary text-primary',
                  done && !current && 'border-success bg-success text-canvas',
                )}
              >
                {done && !current ? <Check className="size-3.5" aria-hidden="true" /> : i + 1}
              </span>
              <span className="flex min-w-0 flex-col">
                <span className="text-control">{s.title}</span>
                <span className="text-label font-normal text-muted-foreground">{s.detail}</span>
              </span>
            </button>
          </li>
        )
      })}
    </ol>
  )
}

function ReviewStep({ nav }: { nav: Nav }) {
  const checks = useQuery(checksQuery)
  const info = useQuery(infoQuery).data
  const setup = useQuery(setupQuery).data
  const complete = useCompleteSetup()
  const navigate = useNavigate()
  const finish = () =>
    complete.mutate('finished', {
      onSuccess: () => {
        toast.success('Setup finished')
        void navigate({ to: '/' })
      },
      onError: (e) => toast.error('Could not finish', errorText(e)),
    })
  const rows: [string, string][] = [
    ['Projects', info?.projects.map((p) => p.repo).join(', ') || 'none'],
    ['Runtimes', info?.agent_names.join(', ') || 'none'],
    ['Bot account', info?.bot_login ?? 'the account gh acts as'],
    ['Settings', setup ? `stored in ${setup.state_dir}` : ''],
  ]
  return (
    <>
      <dl className="flex flex-col divide-y divide-border">
        {rows.map(([k, v]) => (
          <div key={k} className="grid grid-cols-[8rem_1fr] gap-3 py-2.5 text-body-sm">
            <dt className="text-muted-foreground">{k}</dt>
            <dd className="break-words">{v}</dd>
          </div>
        ))}
      </dl>
      {checks.data ? (
        checks.data.ready ? (
          <Callout tone="success" title="All checks pass">
            Label an issue to hand it over.
          </Callout>
        ) : (
          <CheckList checks={checks.data.checks.filter((c) => c.status === 'fail')} />
        )
      ) : null}
      <div className="flex items-center gap-2 pt-2">
        <Button variant="ghost" onClick={nav.back}>
          Back
        </Button>
        <Button
          variant="primary"
          className="ml-auto"
          disabled={complete.isPending}
          onClick={finish}
        >
          {complete.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
          Finish
        </Button>
      </div>
    </>
  )
}

const BODY: Record<StepId, (props: { nav: Nav }) => React.JSX.Element> = {
  check: CheckStep,
  github: GithubStep,
  runtime: RuntimeStep,
  project: ProjectStep,
  policy: PolicyStep,
  review: ReviewStep,
}

/** The first setup: six steps, each saved at once; leaving and coming back resumes. */
export function SetupPage() {
  useDocumentTitle('Set up Amaru Light')
  const checks = useQuery(checksQuery)
  const complete = useCompleteSetup()
  const navigate = useNavigate()
  const [step, setStep] = useState<StepId | null>(null)
  // Until a step is chosen, continue where a failing check points.
  const resumed = checks.data ? resumeStep(checks.data.checks) : checks.error ? 'check' : null
  const shown = step ?? resumed
  const current = shown ?? 'check'
  const at = STEPS.findIndex((s) => s.id === current)
  const go = (i: number) => {
    const next = STEPS[i]
    if (next) setStep(next.id)
  }
  const nav: Nav = { back: at > 0 ? () => go(at - 1) : undefined, next: () => go(at + 1) }
  const skip = () =>
    complete.mutate('skipped', {
      onSuccess: () => void navigate({ to: '/' }),
      onError: (e) => toast.error('Could not skip', errorText(e)),
    })
  const Body = BODY[current]
  const meta = STEPS[at]
  return (
    // Over the app shell, which stays mounted so leaving the setup is instant.
    <div className="fixed inset-0 z-40 flex flex-col overflow-y-auto bg-background">
      <header className="flex items-center gap-3 border-b border-border px-6 py-3">
        <div className="flex flex-col">
          <span className="text-control">Set up Amaru Light</span>
          <span className="text-label font-normal text-muted-foreground">
            Each step is saved at once. Come back any time.
          </span>
        </div>
        <Button variant="ghost" className="ml-auto" disabled={complete.isPending} onClick={skip}>
          Skip setup
        </Button>
      </header>
      <div className="mx-auto grid w-full max-w-5xl gap-6 p-4 md:grid-cols-[15rem_1fr] md:p-8">
        <nav className="hidden md:block">
          <Stepper step={current} onStep={setStep} />
        </nav>
        <p className="text-label text-muted-foreground md:hidden">
          Step {at + 1} of {STEPS.length}
        </p>
        <Card className="flex min-w-0 flex-col gap-4 p-6">
          <div className="flex flex-col gap-1.5">
            <span className="text-label font-semibold tracking-wider text-primary">
              STEP {at + 1} OF {STEPS.length}
            </span>
            <h1 className="text-heading">{meta?.title}</h1>
            <p className="text-body-sm text-muted-foreground">{INTRO[current]}</p>
          </div>
          {shown === null ? (
            <div className="flex items-center gap-2 text-body-sm text-muted-foreground">
              <LoaderCircle className="size-4 animate-spin" aria-hidden="true" />
              Checking this machine…
            </div>
          ) : (
            <Body nav={nav} />
          )}
        </Card>
      </div>
    </div>
  )
}
