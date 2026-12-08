import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Check, LoaderCircle, Sun } from 'lucide-react'
import { useState, type ComponentType } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { toast } from '@/components/ui/toast'
import {
  checksQuery,
  policyQuery,
  secretsQuery,
  setupQuery,
  useCompleteSetup,
} from '@/lib/api/config-queries'
import { infoQuery } from '@/lib/api/queries'
import { resumeStep, reviewRows, STEPS, stepDone, stepFails, type StepId } from '@/lib/setup'
import { cn } from '@/lib/utils'
import { useDocumentTitle } from '@/lib/use-document-title'
import { RuntimeStep } from './runtime-step'
import {
  CheckList,
  CheckStep,
  Footer,
  GithubStep,
  PolicyStep,
  ProjectStep,
  type Nav,
} from './steps'

const INTRO: Record<Exclude<StepId, 'review'>, string> = {
  check: 'What the daemon needs before it can work. Fix what fails, or continue and fix it later.',
  github:
    'Amaru reads issues and opens pull requests as one GitHub account, through gh. Use a separate bot account when you can.',
  runtime:
    'Amaru drives an agent CLI to do the work. Pick one, install it if it is missing, and sign in an account. More runtimes can be added later on the Agents page.',
  project:
    'The repository Amaru takes issues from. Pick which issues it claims and how it checks its work.',
  policy:
    'How much Amaru does at once and what it screens. The defaults suit most installations; change them later in Settings.',
}

type MarkerState = 'done' | 'current' | 'pending'

function Marker({ index, state }: { index: number; state: MarkerState }) {
  return (
    <span
      className={cn(
        'flex size-6 shrink-0 items-center justify-center rounded-full text-label font-semibold',
        state === 'pending'
          ? 'border border-border bg-muted text-muted-foreground'
          : 'bg-primary text-primary-foreground',
      )}
    >
      {state === 'done' ? <Check className="size-3.5" aria-hidden="true" /> : index + 1}
    </span>
  )
}

function Stepper({ step, onStep }: { step: StepId; onStep: (s: StepId) => void }) {
  const checks = useQuery(checksQuery).data?.checks ?? []
  const at = STEPS.findIndex((s) => s.id === step)
  return (
    <nav
      aria-label="Setup steps"
      className="hidden w-[16.25rem] shrink-0 flex-col gap-1 self-start rounded-lg border border-border bg-card p-3 md:flex"
    >
      <ol className="flex flex-col gap-1">
        {STEPS.map((s, i) => {
          const current = s.id === step
          const done = !current && !stepFails(s.id, checks) && (i < at || stepDone(s.id, checks))
          const state: MarkerState = current ? 'current' : done ? 'done' : 'pending'
          return (
            <li key={s.id}>
              <button
                type="button"
                aria-current={current ? 'step' : undefined}
                onClick={() => onStep(s.id)}
                className={cn(
                  'flex w-full items-center gap-3 rounded-md p-2.5 text-left transition-colors',
                  current ? 'bg-accent' : 'hover:bg-secondary',
                )}
              >
                <Marker index={i} state={state} />
                <span className="flex min-w-0 flex-col">
                  <span
                    className={cn(
                      'text-body-sm',
                      current ? 'font-semibold' : 'font-medium',
                      state === 'pending' && 'text-muted-foreground',
                    )}
                  >
                    {s.title}
                  </span>
                  <span className="text-label font-normal text-muted-foreground">{s.detail}</span>
                </span>
              </button>
            </li>
          )
        })}
      </ol>
      <p className="px-2.5 pt-3 pb-1 text-label font-normal text-muted-foreground">
        Settings come from the web page. A daemon file, when there is one, owns what it declares.
      </p>
    </nav>
  )
}

/** The review: what the daemon will do, from the settings now in effect. */
function useReview() {
  const info = useQuery(infoQuery).data
  const setup = useQuery(setupQuery).data
  const policy = useQuery(policyQuery).data
  const secrets = useQuery(secretsQuery).data
  const checks = useQuery(checksQuery).data?.checks ?? []
  const project = info?.projects[0]
  const runtime = info?.agent_names[0] ?? null
  const inEnv = secrets?.suggested.find((s) => s.name === 'GH_TOKEN')?.in_env ?? false
  const stored = secrets?.secrets.some((s) => s.name === 'GH_TOKEN') ?? false
  const label = project?.labels[0] ?? null
  const bot =
    info?.bot_login ?? checks.find((c) => c.id === 'bot' && c.status === 'ok')?.detail ?? null
  const rows = reviewRows({
    bot,
    token: inEnv ? 'environment' : stored ? 'stored' : 'gh',
    runtime,
    signedIn: runtime
      ? (info?.agents[runtime]?.ready ?? false) ||
        checks.some((c) => c.id === `runtime:${runtime}` && c.status === 'ok')
      : false,
    project: project
      ? {
          repo: project.repo,
          base_branch: project.base_branch,
          labels: project.labels,
          assignee: project.assignee,
        }
      : null,
    guard: policy?.effective.guard_enabled ?? true,
    parallel: policy?.effective.max_parallel ?? 2,
    poll: policy?.effective.poll_interval ?? '1m',
    stateDir: setup?.state_dir ?? '',
  })
  const intro = project
    ? `Amaru now looks for issues in ${project.repo}${label ? ` labelled ${label}` : ''} and opens pull requests as ${bot ?? 'the account gh acts as'}.`
    : 'Add a project to give Amaru something to work on.'
  return { rows, intro, label }
}

function ReviewStep({ nav }: { nav: Nav }) {
  const checks = useQuery(checksQuery).data
  const complete = useCompleteSetup()
  const navigate = useNavigate()
  const { rows, label } = useReview()
  const finish = () =>
    complete.mutate('finished', {
      onSuccess: () => {
        toast.success('Setup finished')
        void navigate({ to: '/' })
      },
      onError: (e) => toast.error('Could not finish', errorText(e)),
    })
  const failing = checks?.checks.filter((c) => c.status === 'fail') ?? []
  return (
    <>
      <dl className="flex flex-col">
        {rows.map(([k, v]) => (
          <div
            key={k}
            className="grid grid-cols-[7.5rem_1fr] gap-3 border-b border-border py-2.5 text-body-sm"
          >
            <dt className="font-medium text-muted-foreground">{k}</dt>
            <dd className="break-words">{v}</dd>
          </div>
        ))}
      </dl>
      {checks ? (
        <div className="flex flex-col gap-2 rounded-md bg-muted p-3">
          {failing.length ? (
            <CheckList checks={failing} />
          ) : (
            <div className="flex flex-wrap items-center gap-2">
              <Badge tone="success">All checks pass</Badge>
              <span className="text-label font-normal text-muted-foreground">
                Label an issue{label ? ` ${label}` : ''} to hand it over.
              </span>
            </div>
          )}
        </div>
      ) : null}
      <Footer nav={nav} label="Finish" icon={<Check />} busy={complete.isPending} onNext={finish} />
    </>
  )
}

const BODY: Record<StepId, ComponentType<{ nav: Nav }>> = {
  check: CheckStep,
  github: GithubStep,
  runtime: RuntimeStep,
  project: ProjectStep,
  policy: PolicyStep,
  review: ReviewStep,
}

function Intro({ step }: { step: StepId }) {
  const { intro } = useReview()
  return (
    <p className="text-body-sm text-muted-foreground">{step === 'review' ? intro : INTRO[step]}</p>
  )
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
    <div className="fixed inset-0 z-40 overflow-y-auto bg-background">
      <div className="mx-auto flex w-full max-w-[65rem] flex-col gap-8 px-4 py-6 md:px-0 md:py-10">
        <header className="flex items-center gap-3">
          <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-primary text-primary-foreground">
            <Sun className="size-[1.125rem]" aria-hidden="true" />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <h1 className="text-subheading font-semibold">Set up Amaru Light</h1>
            <p className="text-label font-normal text-muted-foreground">
              A few steps, then the daemon starts working. Everything here can be changed later.
            </p>
          </div>
          <Button variant="ghost" disabled={complete.isPending} onClick={skip}>
            Skip setup
          </Button>
        </header>
        <div className="flex items-start gap-6">
          <Stepper step={current} onStep={setStep} />
          <section
            aria-labelledby="setup-step-title"
            className="flex min-w-0 flex-1 flex-col gap-5 rounded-lg border border-border bg-card p-5 md:p-7"
          >
            <div className="flex flex-col gap-1.5">
              <span className="text-label font-semibold tracking-wider text-primary">
                STEP {at + 1} OF {STEPS.length}
              </span>
              <h2 id="setup-step-title" className="text-[1.375rem] leading-tight font-semibold">
                {meta?.heading}
              </h2>
              <Intro step={current} />
            </div>
            {shown === null ? (
              <div className="flex items-center gap-2 text-body-sm text-muted-foreground">
                <LoaderCircle className="size-4 animate-spin" aria-hidden="true" />
                Checking this machine…
              </div>
            ) : (
              <Body nav={nav} />
            )}
          </section>
        </div>
      </div>
    </div>
  )
}
