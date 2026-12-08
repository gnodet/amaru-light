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

/** Whether a permission lets the account push. */
const canWrite = (permission: string | null) => /ADMIN|MAINTAIN|WRITE/.test(permission ?? '')

/**
 * The repository with its Look up button, and what the lookup found under
 * them: visibility, default branch (filled in) and whether the bot can write.
 */
function RepoRow({
  repo,
  bot,
  onRepo,
  onBranch,
}: {
  repo: string
  bot: string | null
  onRepo: (repo: string) => void
  onBranch: (branch: string) => void
}) {
  const lookup = useRepoLookup()
  const look = () =>
    lookup.mutate(repo, {
      onSuccess: (found) => {
        if (found.default_branch) onBranch(found.default_branch)
      },
    })
  const current = lookup.variables?.trim() === repo.trim()
  const found = current ? lookup.data : undefined
  const who = bot ?? 'the bot'
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-start gap-2">
        <Field id="project-repo" label="Repository" hint="owner/name">
          <Input
            id="project-repo"
            value={repo}
            placeholder="acme/web-app"
            autoComplete="off"
            onChange={(e) => onRepo(e.target.value)}
          />
        </Field>
        <Button
          type="button"
          variant="outline"
          className="mt-[1.625rem]"
          disabled={!isRepo(repo) || lookup.isPending}
          onClick={look}
        >
          {lookup.isPending ? <LoaderCircle className="animate-spin" /> : <Search />}
          Look up
        </Button>
      </div>
      {found ? (
        <div className="flex items-center gap-2.5 rounded-md bg-muted p-3">
          <span className="min-w-0 flex-1 text-label font-normal text-muted-foreground">
            {found.private ? 'Private' : 'Public'} · default branch {found.default_branch ?? '—'} ·{' '}
            {who} {canWrite(found.permission) ? 'can write' : 'cannot write'}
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
    </div>
  )
}

/** The fields of a project: repository, branch, agent, which issues, checks. */
export function ProjectFields({
  value,
  onChange,
  options,
  fixedRepo = false,
  bot = null,
}: {
  value: ProjectForm
  onChange: (next: ProjectForm) => void
  options: AgentOption[]
  fixedRepo?: boolean
  /** The bot login, for what the lookup says. */
  bot?: string | null
}) {
  const set = (key: keyof ProjectForm) => (v: string) => onChange({ ...value, [key]: v })
  return (
    <div className="flex flex-col gap-4">
      {fixedRepo ? null : (
        <RepoRow repo={value.repo} bot={bot} onRepo={set('repo')} onBranch={set('base_branch')} />
      )}
      <div className="flex flex-col gap-4 sm:flex-row">
        <Field
          id="project-labels"
          label="Issue labels"
          hint="Claim open issues with any of these labels."
        >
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
          rows={1}
          value={value.checks}
          placeholder="make check"
          className="field-sizing-content min-h-9 font-mono"
          onChange={(e) => set('checks')(e.target.value)}
        />
      </Field>
    </div>
  )
}
