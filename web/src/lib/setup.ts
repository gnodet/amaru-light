// The setup's steps and how the page turns form text into settings.

import type { Driver, ProjectSpec, RuntimeSpec, SetupCheck } from './api/types'

export const STEPS = [
  { id: 'check', title: 'Check', detail: 'What this machine has' },
  { id: 'github', title: 'GitHub', detail: 'Token and bot account' },
  { id: 'runtime', title: 'Agent runtime', detail: 'Install and sign in' },
  { id: 'project', title: 'First project', detail: 'Repository and issues' },
  { id: 'policy', title: 'Policy', detail: 'Guard and pace' },
  { id: 'review', title: 'Review', detail: 'Summary and finish' },
] as const

export type StepId = (typeof STEPS)[number]['id']

/** The step that fixes a check, by the check's id. */
function stepOf(check: SetupCheck): StepId | null {
  if (check.id === 'github' || check.id === 'bot') return 'github'
  if (check.id === 'runtimes' || check.id.startsWith('runtime:')) return 'runtime'
  if (check.id === 'projects' || check.id.startsWith('jira:')) return 'project'
  if (check.id === 'guard') return 'policy'
  return null
}

/**
 * Where a person coming back to the setup continues: the first step a
 * failing check belongs to, else the review. Each step saves at once, so
 * nothing else needs remembering.
 */
export function resumeStep(checks: readonly SetupCheck[]): StepId {
  const failing = new Set(checks.filter((c) => c.status === 'fail').map(stepOf))
  const first = STEPS.find((s) => failing.has(s.id))
  return first?.id ?? 'review'
}

/** Whether a check of one step fails. */
export function stepFails(step: StepId, checks: readonly SetupCheck[]): boolean {
  return checks.some((c) => stepOf(c) === step && c.status === 'fail')
}

/** Whether the checks of one step all pass. */
export function stepDone(step: StepId, checks: readonly SetupCheck[]): boolean {
  const own = checks.filter((c) => stepOf(c) === step)
  return own.length > 0 && own.every((c) => c.status !== 'fail')
}

/** One item per non-blank line or comma. */
export function items(text: string): string[] {
  return text
    .split(/[\n,]/)
    .map((s) => s.trim())
    .filter(Boolean)
}

/** One item per non-blank line; commas belong to the item. */
export function lines(text: string): string[] {
  return text
    .split('\n')
    .map((s) => s.trim())
    .filter(Boolean)
}

/** `NAME=value` lines; a line without `=` is an error naming it. */
export function envOf(text: string): { env: Record<string, string>; error: string | null } {
  const env: Record<string, string> = {}
  for (const line of lines(text)) {
    const at = line.indexOf('=')
    if (at <= 0) return { env, error: `"${line}" is not NAME=value` }
    env[line.slice(0, at).trim()] = line.slice(at + 1).trim()
  }
  return { env, error: null }
}

/** `owner/name` with no blank part. */
export function isRepo(text: string): boolean {
  return /^[\w.-]+\/[\w.-]+$/.test(text.trim())
}

/** A check line as the project file writes it: named after its command. */
export function checksOf(text: string): { name: string; run: string }[] {
  return lines(text).map((run) => ({ name: run.split(/\s+/).slice(0, 2).join(' '), run }))
}

/** What the project form holds. */
export interface ProjectForm {
  repo: string
  base_branch: string
  agent: string
  labels: string
  assignee: string
  checks: string
}

/** The project the form describes; the daemon fills in the rest. */
export function projectOf(form: ProjectForm): ProjectSpec {
  const assignee = form.assignee.trim()
  return {
    repo: form.repo.trim(),
    agent: form.agent,
    base_branch: form.base_branch.trim() || 'main',
    intake: {
      labels: items(form.labels),
      assignee: assignee || null,
      skip_labels: ['amaru:hold', 'needs-human'],
      priority_labels: [],
      analyze_label: null,
    },
    checks: checksOf(form.checks).map((c) => ({ ...c, timeout: '30m', remote: false })),
  }
}

/** Why the project form cannot be sent, or null. */
export function projectProblem(form: ProjectForm): string | null {
  if (!isRepo(form.repo)) return 'The repository is owner/name.'
  if (!form.agent) return 'Choose an agent.'
  if (!items(form.labels).length && !form.assignee.trim())
    return 'Give an issue label or an assignee, so Amaru knows which issues to take.'
  return null
}

/** The flags each CLI needs to work unattended in its worktree. */
export const UNATTENDED: Record<Driver, string[]> = {
  claude: ['--permission-mode', 'bypassPermissions'],
  codex: ['--dangerously-bypass-approvals-and-sandbox'],
  bob: [],
  opencode: ['--auto'],
}

/** What the runtime form holds. */
export interface RuntimeForm {
  name: string
  driver: Driver
  command: string
  args: string
  env: string
}

/** A new runtime of `driver`, named after it, with its unattended flags. */
export function emptyRuntime(driver: Driver): RuntimeForm {
  return { name: driver, driver, command: '', args: UNATTENDED[driver].join('\n'), env: '' }
}

/** The runtime the form describes. */
export function runtimeOf(form: RuntimeForm): { spec: RuntimeSpec; error: string | null } {
  const { env, error } = envOf(form.env)
  return {
    spec: {
      name: form.name.trim(),
      driver: form.driver,
      command: form.command.trim(),
      args: lines(form.args),
      env,
    },
    error,
  }
}

/** A runtime name the daemon accepts. */
export function isRuntimeName(name: string): boolean {
  return /^[a-z][a-z0-9_-]{0,39}$/.test(name.trim())
}

/** A secret name the daemon accepts (it also refuses a few reserved ones). */
export function isSecretName(name: string): boolean {
  return /^[A-Z_][A-Z0-9_]{0,63}$/.test(name) && !name.startsWith('AMARU_')
}

/** Whether edited argument lines differ from the saved ones, blank lines aside. */
export function argsChanged(saved: string, edited: string): boolean {
  return lines(saved).join('\n') !== lines(edited).join('\n')
}
