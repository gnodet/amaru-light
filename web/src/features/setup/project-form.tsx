import { LoaderCircle, Search } from 'lucide-react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input, Textarea } from '@/components/ui/input'
import { AgentSelect } from '@/features/agent-select'
import { Field } from '@/features/agents/field'
import { useRepoLookup } from '@/lib/api/config-queries'
import type { AgentOption, ProjectSettings } from '@/lib/api/types'
import { isRepo, type ProjectForm } from '@/lib/setup'

/** The form of a project the daemon file does not declare. */
export function formOf(p: ProjectSettings): ProjectForm {
  return {
    repo: p.repo,
    base_branch: p.base_branch,
    agent: p.agent,
    labels: p.intake.labels.join(', '),
    assignee: p.intake.assignee ?? '',
    checks: p.checks.map((c) => c.run).join('\n'),
  }
}

export const emptyProject = (agent: string): ProjectForm => ({
  repo: '',
  base_branch: '',
  agent,
  labels: 'amaru',
  assignee: '',
  checks: '',
})

/** Look the repository up as the daemon's account sees it; fill in its default branch. */
function RepoLookup({ repo, onBranch }: { repo: string; onBranch: (branch: string) => void }) {
  const lookup = useRepoLookup()
  const look = () =>
    lookup.mutate(repo, {
      onSuccess: (found) => {
        if (found.default_branch) onBranch(found.default_branch)
      },
    })
  const current = lookup.variables?.trim() === repo.trim()
  const found = current ? lookup.data : undefined
  return (
    <div className="flex flex-col gap-2">
      <Button
        type="button"
        variant="outline"
        disabled={!isRepo(repo) || lookup.isPending}
        onClick={look}
      >
        {lookup.isPending ? <LoaderCircle className="animate-spin" /> : <Search />}
        Look up
      </Button>
      {found ? (
        <p className="flex flex-wrap items-center gap-2 text-label font-normal text-muted-foreground">
          {found.private ? 'Private' : 'Public'} · default branch {found.default_branch ?? '—'}
          <Badge tone={/ADMIN|MAINTAIN|WRITE/.test(found.permission ?? '') ? 'success' : 'warning'}>
            {found.permission?.toLowerCase() || 'no access'}
          </Badge>
        </p>
      ) : null}
      {current && lookup.error ? (
        <p role="alert" className="text-label text-destructive">
          {errorText(lookup.error)}
        </p>
      ) : null}
    </div>
  )
}

/** The fields of a project: repository, branch, agent, which issues, checks. */
export function ProjectFields({
  value,
  onChange,
  options,
  fixedRepo = false,
}: {
  value: ProjectForm
  onChange: (next: ProjectForm) => void
  options: AgentOption[]
  fixedRepo?: boolean
}) {
  const set = (key: keyof ProjectForm) => (v: string) => onChange({ ...value, [key]: v })
  return (
    <div className="flex flex-col gap-4">
      {fixedRepo ? null : (
        <div className="flex flex-col gap-2 sm:flex-row sm:items-start">
          <Field id="project-repo" label="Repository" hint="owner/name">
            <Input
              id="project-repo"
              value={value.repo}
              placeholder="acme/web-app"
              autoComplete="off"
              onChange={(e) => set('repo')(e.target.value)}
            />
          </Field>
          <div className="sm:pt-6">
            <RepoLookup repo={value.repo} onBranch={set('base_branch')} />
          </div>
        </div>
      )}
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field id="project-labels" label="Issue labels" hint="Claim open issues with any of these.">
          <Input
            id="project-labels"
            value={value.labels}
            placeholder="amaru"
            onChange={(e) => set('labels')(e.target.value)}
          />
        </Field>
        <Field id="project-assignee" label="Or assigned to" hint="Optional">
          <Input
            id="project-assignee"
            value={value.assignee}
            placeholder="amaru-bot"
            onChange={(e) => set('assignee')(e.target.value)}
          />
        </Field>
      </div>
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field id="project-base" label="Base branch">
          <Input
            id="project-base"
            value={value.base_branch}
            placeholder="main"
            onChange={(e) => set('base_branch')(e.target.value)}
          />
        </Field>
        <Field id="project-agent" label="Agent">
          <AgentSelect
            id="project-agent"
            label="Agent"
            options={options}
            value={value.agent}
            onChange={set('agent')}
          />
        </Field>
      </div>
      <Field
        id="project-checks"
        label="Checks"
        hint="One command per line; each must pass before a pull request opens."
      >
        <Textarea
          id="project-checks"
          rows={3}
          value={value.checks}
          placeholder="make check"
          className="font-mono"
          onChange={(e) => set('checks')(e.target.value)}
        />
      </Field>
    </div>
  )
}
