import { useBlocker, useNavigate } from '@tanstack/react-router'
import {
  Bot,
  Check,
  CircleDot,
  ClipboardList,
  FolderGit2,
  Funnel,
  Gauge,
  GitBranch,
  Hammer,
  Inbox,
  KeyRound,
  ListChecks,
  LoaderCircle,
  MessageSquare,
  Settings2,
  Trash2,
  TriangleAlert,
} from 'lucide-react'
import { useEffect, useState, type ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { errorText } from '@/components/app/page'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { toast } from '@/components/ui/toast'
import { FileBadge } from '@/features/settings/config-cards'
import { useDeleteProject, useSaveProject } from '@/lib/api/config-queries'
import type { AccessReport, AgentOption, Project, ProjectSettings } from '@/lib/api/types'
import { changedSections, cleaned, settingsProblem, type SectionKey } from '@/lib/project-settings'
import { cn } from '@/lib/utils'
import { AccessWarnings, useAccessCheck } from './access-status'
import { ProjectSettingsSections } from './project-card'
import { useProject } from './project-context'
import { Section } from './section'
import {
  AccountsFields,
  AgentFields,
  ChecksFields,
  ImplementationFields,
  IntakeFields,
  PlanFields,
  RepositoryFields,
  ReviewFields,
  SourceFields,
  TriageFields,
  WorkspaceFields,
  type FieldsProps,
} from './settings-fields'

type Area = SectionKey | 'danger'

const AREAS: {
  key: Area
  title: string
  icon: typeof Bot
  description: (repo: string) => string
}[] = [
  {
    key: 'repository',
    title: 'Repository',
    icon: GitBranch,
    description: () => 'Where branches go and pull requests open.',
  },
  {
    key: 'source',
    title: 'Ticket source',
    icon: Inbox,
    description: (repo) =>
      `Where this project's issues come from. Pull requests always open on ${repo}.`,
  },
  {
    key: 'intake',
    title: 'Intake',
    icon: Funnel,
    description: () => 'Which open issues Amaru claims, and in what order.',
  },
  {
    key: 'agent',
    title: 'Fallback agent',
    icon: Bot,
    description: () =>
      'Runs workflow steps that name no agent, tickets with no workflow mapping, and cron agent jobs. A step with its own agent ignores it.',
  },
  {
    key: 'accounts',
    title: 'Accounts',
    icon: KeyRound,
    description: () =>
      "The provider accounts this project's agents may sign in with. Checked every time an agent starts.",
  },
  {
    key: 'triage',
    title: 'Triage',
    icon: Gauge,
    description: () =>
      "A lightweight pass that picks a ticket's effort level, and the default and ceiling it works within.",
  },
  {
    key: 'plan',
    title: 'Plan',
    icon: ClipboardList,
    description: () =>
      'Whether a ticket writes a plan before implementing, and the agent that plans.',
  },
  {
    key: 'implementation',
    title: 'Implementation',
    icon: Hammer,
    description: () => 'The agent that implements, and whether a struggling ticket escalates.',
  },
  {
    key: 'checks',
    title: 'Checks',
    icon: ListChecks,
    description: () => 'Run in the worktree after each step; a failure goes back to the agent.',
  },
  {
    key: 'review',
    title: 'Review',
    icon: MessageSquare,
    description: () => 'Before and after the pull request opens.',
  },
  {
    key: 'workspace',
    title: 'Workspace',
    icon: FolderGit2,
    description: () => 'Worktrees of tickets that end blocked, and their build output.',
  },
  {
    key: 'danger',
    title: 'Danger zone',
    icon: TriangleAlert,
    description: () =>
      'Amaru stops taking issues. Tickets, workflows and label mappings stay for when you add it again. Refused while a ticket is unfinished.',
  },
]

const TITLE = Object.fromEntries(AREAS.map((a) => [a.key, a.title])) as Record<Area, string>

function fields(
  area: SectionKey,
  props: FieldsProps,
  options: AgentOption[],
  project: Project,
): ReactNode {
  switch (area) {
    case 'repository':
      return <RepositoryFields {...props} fixedRepo />
    case 'source':
      return <SourceFields {...props} />
    case 'intake':
      return <IntakeFields {...props} />
    case 'agent':
      return (
        <AgentFields
          {...props}
          options={options}
          chosen={project.agent !== project.settings.agent ? project.agent : undefined}
        />
      )
    case 'accounts':
      return <AccountsFields {...props} />
    case 'triage':
      return <TriageFields {...props} options={options} />
    case 'plan':
      return <PlanFields {...props} options={options} />
    case 'implementation':
      return <ImplementationFields {...props} options={options} />
    case 'checks':
      return <ChecksFields {...props} />
    case 'review':
      return <ReviewFields {...props} options={options} />
    case 'workspace':
      return <WorkspaceFields {...props} />
  }
}

/** Which card is in view, for the section nav. */
function useInView(ids: string[]): string | undefined {
  const [seen, setSeen] = useState<string>()
  useEffect(() => {
    if (typeof IntersectionObserver === 'undefined') return undefined
    const watch = new IntersectionObserver(
      (entries) => {
        const top = entries
          .filter((e) => e.isIntersecting)
          .toSorted((a, b) => a.boundingClientRect.top - b.boundingClientRect.top)[0]
        if (top) setSeen(top.target.id)
      },
      { rootMargin: '0px 0px -70% 0px' },
    )
    for (const id of ids) {
      const el = document.getElementById(id)
      if (el) watch.observe(el)
    }
    return () => watch.disconnect()
  }, [ids])
  return seen
}

const areaId = (a: Area) => `settings-${a}`
const IDS = AREAS.map((a) => areaId(a.key))

function SectionNav() {
  const seen = useInView(IDS) ?? IDS[0]
  return (
    <nav
      aria-label="Settings sections"
      className="sticky top-4 hidden w-50 shrink-0 self-start lg:block"
    >
      <ul className="flex flex-col gap-0.5">
        {AREAS.map(({ key, title, icon: Icon }) => (
          <li key={key}>
            <a
              href={`#${areaId(key)}`}
              aria-current={seen === areaId(key) ? 'true' : undefined}
              onClick={(e) => {
                e.preventDefault()
                document.getElementById(areaId(key))?.scrollIntoView({ behavior: 'smooth' })
              }}
              className={cn(
                'flex items-center gap-2 rounded-md px-2.5 py-1.5 text-body-sm text-muted-foreground hover:bg-secondary',
                seen === areaId(key) && 'bg-secondary font-medium text-foreground',
              )}
            >
              <Icon className="size-3.5" aria-hidden="true" />
              {title}
            </a>
          </li>
        ))}
      </ul>
    </nav>
  )
}

function Editor({ project: p, options }: { project: Project; options: AgentOption[] }) {
  const save = useSaveProject(p.repo)
  const remove = useDeleteProject(p.repo)
  const navigate = useNavigate()
  const [draft, setDraft] = useState<ProjectSettings | null>(null)
  const [error, setError] = useState<string | null>(null)
  // The access check run after the last save: warns, never refuses it.
  const access = useAccessCheck()
  const [checked, setChecked] = useState<AccessReport | null>(null)
  const value = draft ?? p.settings
  const changed = draft ? changedSections(p.settings, draft) : []
  const dirty = changed.length > 0
  const blocker = useBlocker({
    shouldBlockFn: () => dirty,
    enableBeforeUnload: () => dirty,
    withResolver: true,
  })
  const props: FieldsProps = {
    value,
    onChange: (next) => {
      setError(null)
      setDraft(next)
    },
  }
  const submit = () => {
    const next = cleaned(value)
    const problem = settingsProblem(next)
    if (problem) return setError(problem)
    const sent = draft
    save.mutate(next, {
      // Runs once /api/info has the saved settings (see refreshConfig). An
      // edit made while saving is built on what was sent: keep it.
      onSuccess: () => {
        toast.success('Saved; the next ticket uses it')
        setDraft((d) => (d === sent ? null : d))
        setChecked(null)
        access.run(p.repo, setChecked)
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <div className="flex gap-6">
      <SectionNav />
      <div className="flex min-w-0 flex-1 flex-col gap-4">
        {AREAS.map(({ key, title, icon, description }) => (
          <Section
            key={key}
            icon={icon}
            title={title}
            description={description(p.repo)}
            className="scroll-mt-4"
            id={areaId(key)}
          >
            {key === 'danger' ? (
              <Confirm
                title={`Remove ${p.repo}?`}
                description="Amaru stops taking its issues. Its tickets, workflows and label mappings stay for when you add it again. Refused while a ticket is unfinished."
                confirm="Remove project"
                destructive
                onConfirm={() =>
                  remove.mutate(undefined, {
                    onSuccess: () => {
                      toast.success(`Removed ${p.repo}`)
                      setDraft(null)
                      // The blocker still sees this render's unsaved changes.
                      void navigate({ to: '/projects', ignoreBlocker: true })
                    },
                    onError: (e) => toast.error(`Could not remove ${p.repo}`, errorText(e)),
                  })
                }
                trigger={
                  <Button variant="destructive" disabled={remove.isPending}>
                    <Trash2 />
                    Remove project
                  </Button>
                }
              />
            ) : (
              fields(key, props, options, p)
            )}
          </Section>
        ))}
        {access.pending ? (
          <output className="flex items-center gap-2 text-body-sm text-muted-foreground">
            <LoaderCircle className="size-3.5 animate-spin" aria-hidden="true" />
            Checking access…
          </output>
        ) : checked ? (
          <AccessWarnings report={checked} />
        ) : null}
        {dirty || error ? (
          <section
            aria-label="Unsaved changes"
            className="sticky bottom-4 z-10 flex flex-wrap items-center gap-2 rounded-lg border border-border bg-card px-4 py-3 shadow-lg"
          >
            <CircleDot className="size-3.5 text-warning" aria-hidden="true" />
            <span className="min-w-0 flex-1 text-body-sm">
              {error ? (
                <span role="alert" className="text-destructive">
                  {error}
                </span>
              ) : (
                `${changed.length} unsaved ${changed.length === 1 ? 'change' : 'changes'} · ${changed.map((c) => TITLE[c]).join(', ')}`
              )}
            </span>
            <Button
              variant="ghost"
              onClick={() => {
                setDraft(null)
                setError(null)
              }}
            >
              Discard
            </Button>
            <Button variant="primary" disabled={!dirty || save.isPending} onClick={submit}>
              {save.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
              Save
            </Button>
          </section>
        ) : null}
      </div>
      <AlertDialog
        open={blocker.status === 'blocked'}
        onOpenChange={(open) => (open ? null : blocker.reset?.())}
      >
        <AlertDialogContent>
          <AlertDialogTitle>Leave without saving?</AlertDialogTitle>
          <AlertDialogDescription>
            {changed.length} unsaved {changed.length === 1 ? 'change' : 'changes'} to {p.repo} will
            be lost.
          </AlertDialogDescription>
          <div className="flex justify-end gap-2">
            <AlertDialogCancel onClick={() => blocker.reset?.()}>Stay</AlertDialogCancel>
            <AlertDialogAction destructive onClick={() => blocker.proceed?.()}>
              Leave
            </AlertDialogAction>
          </div>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

/** A project's settings: editable when set on the web page, read only when the file declares it. */
export function ProjectSettingsTab() {
  const { project, info } = useProject()
  if (project.source === 'web')
    return <Editor key={project.repo} project={project} options={info.agent_options} />
  return (
    <Section
      icon={Settings2}
      title="Project file"
      description={
        <span className="flex flex-wrap items-center gap-2">
          <FileBadge />
          Declared in the daemon file. Change it there, then send the daemon SIGHUP or restart it.
        </span>
      }
    >
      <ProjectSettingsSections project={project} options={info.agent_options} />
    </Section>
  )
}
