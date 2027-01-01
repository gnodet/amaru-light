// The setup's steps and how the page turns form text into settings.

import type { Driver, ProjectSpec, Runtimes, RuntimeSpec, SetupCheck } from './api/types'
import { endpointOf, type EndpointForm } from './endpoint'

/** The steps as the design names them: in the stepper, and on the step's card. */
export const STEPS = [
  { id: 'check', title: 'Check', detail: 'Tools and storage', heading: 'Check this machine' },
  { id: 'github', title: 'GitHub', detail: 'Access and bot account', heading: 'GitHub access' },
  {
    id: 'runtime',
    title: 'Agent runtime',
    detail: 'Install and sign in',
    heading: 'Agent runtime',
  },
  {
    id: 'project',
    title: 'First project',
    detail: 'Repository and intake',
    heading: 'First project',
  },
  { id: 'policy', title: 'Policy', detail: 'Guard, slots, polling', heading: 'Policy' },
  { id: 'review', title: 'Review', detail: 'Summary and start', heading: 'Ready to work' },
] as const

export type StepId = (typeof STEPS)[number]['id']

/** The step that fixes a check, by the check's id. */
function stepOf(check: SetupCheck): StepId | null {
  if (check.id === 'github' || check.id === 'bot') return 'github'
  if (check.id === 'runtimes' || check.id.startsWith('runtime:')) return 'runtime'
  if (check.id === 'projects' || /^(jira|access):/.test(check.id)) return 'project'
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

/** A setup step as one line, with quotes around an argument that needs them. */
export function stepLine(step: string[]): string {
  return step
    .map((arg) => (/^[^\s"'\\]+$/.test(arg) ? arg : `"${arg.replace(/["\\]/g, '\\$&')}"`))
    .join(' ')
}

/** One setup step per line, split at spaces; both can be inside of quotes. */
export function stepsOf(text: string): { steps: string[][]; error: string | null } {
  const line = /(?:[^\n"'\\]|\\.|"(?:[^"\\]|\\[^])*"|'[^']*')+/g
  const word = /(?:[^\s"'\\]|\\.|"(?:[^"\\]|\\[^])*"|'[^']*')+/g
  if (text.replace(line, '').trim()) {
    return { steps: [], error: 'A quote is without its pair, or a line ends with a backslash' }
  }
  const steps = (text.match(line) ?? []).map((l) => (l.match(word) ?? []).map(unquoted))
  return { steps: steps.filter((step) => step.length > 0), error: null }
}

function unquoted(word: string): string {
  return word.replace(
    /"((?:[^"\\]|\\[^])*)"|'([^']*)'|\\([^])/g,
    (_, double?: string, single?: string, escaped?: string) =>
      double !== undefined ? double.replace(/\\(["\\])/g, '$1') : (single ?? escaped ?? ''),
  )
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
      broken_builds: false,
      shared_claims: false,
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
  // omp's default approval mode is `yolo`, so nothing prompts.
  omp: [],
  // Kimi's print mode, which the daemon asks for, approves tool calls itself.
  kimi: [],
}

/** What the runtime form holds. */
export interface RuntimeForm {
  name: string
  driver: Driver
  command: string
  args: string
  env: string
  /** OpenCode only: its self-hosted endpoint. */
  endpoint?: EndpointForm
}

/** A new runtime of `driver`, named after it, with its unattended flags. */
export function emptyRuntime(driver: Driver): RuntimeForm {
  return { name: driver, driver, command: '', args: UNATTENDED[driver].join('\n'), env: '' }
}

/** The runtime the form describes. */
export function runtimeOf(form: RuntimeForm): { spec: RuntimeSpec; error: string | null } {
  const { env, error } = envOf(form.env)
  const spec: RuntimeSpec = {
    name: form.name.trim(),
    driver: form.driver,
    command: form.command.trim(),
    args: lines(form.args),
    env,
  }
  if (form.driver !== 'opencode' || !form.endpoint) return { spec, error }
  const endpoint = endpointOf(form.endpoint)
  if (endpoint.endpoint) spec.endpoint = endpoint.endpoint
  return { spec, error: error ?? endpoint.error }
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

const DRIVER_NAMES: Record<Driver, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
  bob: 'IBM Bob',
  omp: 'oh-my-pi',
  kimi: 'Kimi Code',
}

/** One agent CLI the runtime step offers. */
export interface RuntimeOption {
  name: string
  driver: Driver
  label: string
  command: string
  installed: boolean
  version: string | null
  package: string | null
  /** False: a known CLI no runtime uses yet. */
  configured: boolean
  args: string[]
}

/** The runtimes first, then the known CLIs no runtime uses, in the design's order. */
export function runtimeOptions(runtimes: Runtimes): RuntimeOption[] {
  const order: Driver[] = ['claude', 'codex', 'opencode', 'omp', 'kimi', 'bob']
  const configured = runtimes.configured.map((r) => ({
    name: r.name,
    driver: r.driver,
    label: DRIVER_NAMES[r.driver],
    command: r.command,
    installed: r.installed,
    version: r.version,
    package: null,
    configured: true,
    args: r.config.args,
  }))
  const available = runtimes.available
    .map((r) => ({
      name: r.name,
      driver: r.driver,
      label: DRIVER_NAMES[r.driver],
      command: r.command,
      installed: r.installed,
      version: r.version,
      package: r.package,
      configured: false,
      args: UNATTENDED[r.driver],
    }))
    .toSorted((a, b) => order.indexOf(a.driver) - order.indexOf(b.driver))
  return [...configured, ...available]
}

/** The option chosen until the person picks one: a runtime, else an installed CLI. */
export function defaultOption(options: readonly RuntimeOption[]): string | null {
  const pick = options.find((o) => o.configured) ?? options.find((o) => o.installed) ?? options[0]
  return pick?.name ?? null
}

/** The detail line of an option: version and state, then its npm package. */
export function optionDetail(o: RuntimeOption, signedIn: boolean | null): string {
  const state = !o.installed
    ? 'Not installed'
    : `${o.version ?? 'installed'}${!o.configured ? ' · not a runtime yet' : signedIn ? ' · signed in' : signedIn === false ? ' · not signed in' : ''}`
  return o.package ? `${state} · ${o.package}` : state
}

/** What the review step lists, as the design words it. */
export function reviewRows(r: {
  bot: string | null
  token: 'stored' | 'environment' | 'gh'
  runtime: string | null
  signedIn: boolean
  project: { repo: string; base_branch: string; labels: string[]; assignee: string | null } | null
  guard: boolean
  parallel: number
  poll: string
  stateDir: string
}): [string, string][] {
  const token = {
    stored: 'token stored',
    environment: 'token from the environment',
    gh: "gh's own sign-in",
  }[r.token]
  const intake = r.project
    ? [
        r.project.labels.length ? `label ${r.project.labels.join(', ')}` : null,
        r.project.assignee ? `assigned to ${r.project.assignee}` : null,
      ].filter(Boolean)
    : []
  return [
    ['GitHub', `${r.bot ?? 'the account gh acts as'} · ${token}`],
    [
      'Runtime',
      r.runtime ? `${r.runtime} · ${r.signedIn ? 'signed in' : 'not signed in'}` : 'none yet',
    ],
    [
      'Project',
      r.project ? [r.project.repo, r.project.base_branch, ...intake].join(' · ') : 'none yet',
    ],
    ['Policy', `guard ${r.guard ? 'on' : 'off'} · ${r.parallel} at once · every ${r.poll}`],
    ['Settings', `stored in ${r.stateDir.replace(/\/$/, '')}/amaru.db`],
  ]
}
