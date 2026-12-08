import { describe, expect, it } from 'vitest'
import type { SetupCheck } from './api/types'
import {
  argsChanged,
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
