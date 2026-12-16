import { describe, expect, it } from 'vitest'
import type { Runtime, Runtimes, SetupCheck } from './api/types'
import {
  argsChanged,
  defaultOption,
  optionDetail,
  reviewRows,
  runtimeOptions,
  envOf,
  isRepo,
  isRuntimeName,
  isSecretName,
  projectOf,
  projectProblem,
  resumeStep,
  runtimeOf,
  stepDone,
  stepFails,
  stepLine,
  stepsOf,
} from './setup'

const check = (id: string, status: SetupCheck['status']): SetupCheck => ({
  id,
  label: id,
  status,
  detail: '',
})

describe('setup steps', () => {
  it('resumes at the first step a failing check belongs to', () => {
    const checks = [check('git', 'ok'), check('github', 'ok'), check('runtimes', 'fail')]
    expect(resumeStep([...checks, check('projects', 'fail')])).toBe('runtime')
    expect(resumeStep([check('github', 'fail'), check('projects', 'fail')])).toBe('github')
    expect(resumeStep([check('runtime:claude', 'ok'), check('projects', 'ok')])).toBe('review')
  })

  it('counts a step done only when its own checks pass', () => {
    expect(stepDone('runtime', [check('runtime:claude', 'ok')])).toBe(true)
    expect(stepDone('runtime', [check('runtime:claude', 'fail')])).toBe(false)
    expect(stepDone('project', [check('git', 'ok')])).toBe(false)
    expect(stepFails('runtime', [check('runtime:claude', 'fail')])).toBe(true)
    expect(stepFails('github', [check('runtime:claude', 'fail')])).toBe(false)
    expect(stepFails('project', [check('access:me/app', 'fail')])).toBe(true)
  })
})

describe('setup forms', () => {
  const form = {
    repo: ' acme/web ',
    base_branch: '',
    agent: 'claude',
    labels: 'amaru, bot\n',
    assignee: '',
    checks: 'make check\n\nnpm test --silent',
  }

  it('turns the project form into settings', () => {
    const project = projectOf(form)
    expect(project.repo).toBe('acme/web')
    expect(project.base_branch).toBe('main')
    expect(project.intake?.labels).toEqual(['amaru', 'bot'])
    expect(project.intake?.assignee).toBeNull()
    expect(project.checks?.map((c) => c.run)).toEqual(['make check', 'npm test --silent'])
    expect(project.checks?.[1]?.name).toBe('npm test')
  })

  it('asks for a repository and a way to pick issues', () => {
    expect(projectProblem(form)).toBeNull()
    expect(projectProblem({ ...form, repo: 'acme' })).toMatch(/owner\/name/)
    expect(projectProblem({ ...form, labels: '', assignee: '' })).toMatch(/label or an assignee/)
    expect(projectProblem({ ...form, labels: '', assignee: 'bot' })).toBeNull()
  })

  it('writes and reads setup steps, one per line', () => {
    const steps = [
      ['plugin', 'install', 'name@marketplace'],
      ['config', 'set', 'two words', 'say "hi"', 'C:\\x y', "it's", ''],
      ['-c', 'echo a\necho b'],
    ]
    const text = steps.map(stepLine).join('\n')
    expect(text.split('\n')[0]).toBe('plugin install name@marketplace')
    expect(stepsOf(text)).toEqual({ steps, error: null })
    const quoted = ` a  'b c'\n\nd="e f" x\\ y `
    expect(stepsOf(quoted).steps).toEqual([
      ['a', 'b c'],
      ['d=e f', 'x y'],
    ])
    expect(stepsOf('a "b').error).toMatch(/quote/)
    expect(stepsOf('plugin install \\\nname').error).toMatch(/backslash/)
  })

  it('reads NAME=value lines', () => {
    expect(envOf('A=1\n B = two=2 ').env).toEqual({ A: '1', B: 'two=2' })
    expect(envOf('oops').error).toMatch(/oops/)
    const { spec } = runtimeOf({
      name: ' codex ',
      driver: 'codex',
      command: '',
      args: 'a\n\nb',
      env: '',
    })
    expect(spec).toMatchObject({ name: 'codex', args: ['a', 'b'], env: {} })
  })

  it('sends an OpenCode endpoint, and only for OpenCode', () => {
    const endpoint = { url: 'http://llm:8000/v1', keyEnv: 'K', models: 'm', provider: '' }
    const base = { name: 'local', command: '', args: '', env: '', endpoint }
    const opencode = runtimeOf({ ...base, driver: 'opencode' })
    expect(opencode.error).toBeNull()
    expect(opencode.spec.endpoint).toEqual({
      url: 'http://llm:8000/v1',
      key_env: 'K',
      models: ['m'],
      provider: 'custom',
    })
    expect(runtimeOf({ ...base, driver: 'codex' }).spec.endpoint).toBeUndefined()
    const blank = runtimeOf({ ...base, driver: 'opencode', endpoint: { ...endpoint, url: '' } })
    expect(blank.spec.endpoint).toBeUndefined()
    const bad = runtimeOf({ ...base, driver: 'opencode', endpoint: { ...endpoint, models: '' } })
    expect(bad.error).toMatch(/at least one model/)
  })

  it('sees a change of arguments, not of blank lines', () => {
    expect(argsChanged('--a\n--b', '--a\n\n --b ')).toBe(false)
    expect(argsChanged('--a', '--a\n--b')).toBe(true)
  })

  it('checks names as the daemon does', () => {
    expect(isRepo('a/b')).toBe(true)
    expect(isRepo('a/b/c')).toBe(false)
    expect(isRuntimeName('claude-2')).toBe(true)
    expect(isRuntimeName('Claude')).toBe(false)
    expect(isSecretName('GH_TOKEN')).toBe(true)
    expect(isSecretName('AMARU_X')).toBe(false)
    expect(isSecretName('gh')).toBe(false)
  })
})

const runtime = (name: string, driver: Runtime['driver'], installed: boolean): Runtime => ({
  name,
  driver,
  provider: '',
  command: name,
  path: null,
  installed,
  version: installed ? '1.0' : null,
  install_command: null,
  uninstall_command: null,
  install: null,
  diagnosis: null,
  install_notice: null,
  used_by: { projects: [], profiles: [] },
  config: { args: ['--x'], env_names: [], setup: [], instructions: null },
})

const available = (name: string, driver: Runtime['driver'], installed: boolean) => ({
  ...runtime(name, driver, installed),
  package: `@x/${name}`,
})

describe('runtime options', () => {
  const runtimes: Runtimes = {
    configured: [],
    available: [
      available('bob', 'bob', true),
      available('claude', 'claude', false),
      available('codex', 'codex', true),
      available('omp', 'omp', true),
    ],
  }

  it('lists the CLIs in the design order and picks an installed one', () => {
    const options = runtimeOptions(runtimes)
    expect(options.map((o) => o.label)).toEqual(['Claude Code', 'Codex', 'oh-my-pi', 'IBM Bob'])
    expect(defaultOption(options)).toBe('codex')
    expect(options[1]?.args).toEqual(['--dangerously-bypass-approvals-and-sandbox'])
    // omp runs unattended with no extra flags (its default approval is yolo).
    expect(options[2]).toMatchObject({ name: 'omp', args: [] })
  })

  it('prefers a runtime that exists', () => {
    const options = runtimeOptions({
      ...runtimes,
      configured: [runtime('mine', 'opencode', false)],
    })
    expect(options[0]).toMatchObject({ name: 'mine', configured: true, args: ['--x'] })
    expect(defaultOption(options)).toBe('mine')
  })

  it('words the detail line', () => {
    const [claude, codex] = runtimeOptions(runtimes)
    expect(optionDetail(claude!, null)).toBe('Not installed · @x/claude')
    expect(optionDetail(codex!, null)).toBe('1.0 · not a runtime yet · @x/codex')
  })
})

describe('review rows', () => {
  it('words what the setup did', () => {
    const rows = reviewRows({
      bot: 'amaru-bot',
      token: 'stored',
      runtime: 'claude',
      signedIn: true,
      project: { repo: 'acme/web-app', base_branch: 'main', labels: ['amaru'], assignee: null },
      guard: true,
      parallel: 2,
      poll: '1m',
      stateDir: '/data/',
    })
    expect(rows).toEqual([
      ['GitHub', 'amaru-bot · token stored'],
      ['Runtime', 'claude · signed in'],
      ['Project', 'acme/web-app · main · label amaru'],
      ['Policy', 'guard on · 2 at once · every 1m'],
      ['Settings', 'stored in /data/amaru.db'],
    ])
  })
})
