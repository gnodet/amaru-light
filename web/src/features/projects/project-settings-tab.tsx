import { useNavigate } from '@tanstack/react-router'
import { Check, LoaderCircle, Settings2, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { toast } from '@/components/ui/toast'
import { FileBadge } from '@/features/settings/config-cards'
import { formOf, ProjectFields } from '@/features/setup/project-form'
import { useDeleteProject, useSaveProject } from '@/lib/api/config-queries'
import type { Project } from '@/lib/api/types'
import { projectOf, projectProblem, type ProjectForm } from '@/lib/setup'
import { ProjectSettingsSections } from './project-card'
import { useProject } from './project-context'
import { Section } from './section'

/** The form's fields over the rest of the project's settings, which stay as they are. */
function merged(p: Project, form: ProjectForm) {
  const next = projectOf(form)
  return {
    ...p.settings,
    ...next,
    intake: {
      ...p.settings.intake,
      labels: next.intake?.labels ?? [],
      assignee: next.intake?.assignee ?? null,
    },
    checks: next.checks ?? [],
  }
}

function Editor({ project: p }: { project: Project }) {
  const { info } = useProject()
  const save = useSaveProject(p.repo)
  const remove = useDeleteProject(p.repo)
  const navigate = useNavigate()
  const [form, setForm] = useState<ProjectForm | null>(null)
  const [error, setError] = useState<string | null>(null)
  const value = form ?? formOf(p.settings)
  const submit = () => {
    const problem = projectProblem(value)
    if (problem) return setError(problem)
    save.mutate(merged(p, value), {
      onSuccess: () => {
        toast.success('Saved; the next ticket uses it')
        setForm(null)
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <div className="flex flex-col gap-4">
      <ProjectFields
        fixedRepo
        value={value}
        options={info.agent_options}
        onChange={(next) => {
          setError(null)
          setForm(next)
        }}
      />
      {error ? (
        <p role="alert" className="text-label text-destructive">
          {error}
        </p>
      ) : null}
      <div className="flex flex-wrap items-center gap-2 border-t border-border pt-4">
        <Confirm
          title={`Remove ${p.repo}?`}
          description="Amaru stops taking its issues. Its tickets, workflows and label mappings stay for when you add it again. Refused while a ticket is unfinished."
          confirm="Remove project"
          destructive
          onConfirm={() =>
            remove.mutate(undefined, {
              onSuccess: () => {
                toast.success(`Removed ${p.repo}`)
                void navigate({ to: '/projects' })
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
        {form ? (
          <Button className="ml-auto" onClick={() => setForm(null)}>
            Discard
          </Button>
        ) : null}
        <Button
          variant="primary"
          className={form ? undefined : 'ml-auto'}
          disabled={!form || save.isPending}
          onClick={submit}
        >
          {save.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
          Save
        </Button>
      </div>
    </div>
  )
}

/** A project's settings: editable when set on the web page, read only when the file declares it. */
export function ProjectSettingsTab() {
  const { project, info } = useProject()
  const web = project.source === 'web'
  return (
    <div className="flex flex-col gap-6">
      {web ? (
        <Section
          icon={Settings2}
          title="Settings"
          description="Set on the web page. Changes apply to the next ticket; running ones keep what they started with."
        >
          <Editor key={project.repo} project={project} />
        </Section>
      ) : null}
      <Section
        icon={Settings2}
        title={web ? 'Every setting' : 'Project file'}
        description={
          web ? (
            'Every setting, defaults included, with its key.'
          ) : (
            <span className="flex flex-wrap items-center gap-2">
              <FileBadge />
              Declared in the daemon file. Change it there, then send the daemon SIGHUP or restart
              it.
            </span>
          )
        }
      >
        <ProjectSettingsSections project={project} options={info.agent_options} />
      </Section>
    </div>
  )
}
