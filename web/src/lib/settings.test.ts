import { describe, expect, it } from 'vitest'
import { capacityText, commandLine, importedText, spanLabel } from './settings'
import { canSkipChecks, roundsText } from './tickets'

describe('capacityText', () => {
  it('says how many tickets run at once', () => {
    expect(capacityText(1, 0, false)).toBe('up to 1 ticket at once')
    expect(capacityText(3, 2, false)).toBe('up to 3 tickets at once')
  })

  it('says why a machine at 0 still works', () => {
    expect(capacityText(0, 3, false)).toBe('no new ticket · finishing 3 tickets')
    expect(capacityText(0, 1, false)).toBe('no new ticket · finishing 1 ticket')
    expect(capacityText(0, 0, false)).toBe('no new ticket')
  })

  it('says that nothing starts while paused', () => {
    expect(capacityText(2, 0, true)).toBe('paused: no step starts')
    expect(capacityText(0, 3, true)).toBe('paused: no step starts')
  })
})

describe('settings values', () => {
  it('words durations as the files write them', () => {
    expect(spanLabel('45m')).toBe('45 minutes')
    expect(spanLabel('1h')).toBe('1 hour')
    expect(spanLabel('7d')).toBe('7 days')
    expect(spanLabel('forever')).toBe('forever')
  })

  it('counts what a daemon file still declares', () => {
    expect(importedText(3, '/etc/amaru/amaru.yaml')).toBe(
      '3 entities were imported from amaru.yaml. Remove them from the file.',
    )
    expect(importedText(1, null)).toBe(
      '1 entity was imported from the daemon file. Remove it from the file.',
    )
  })

  it('quotes command arguments only when needed', () => {
    expect(commandLine(['npm', 'install', '--global', '@openai/codex'])).toBe(
      'npm install --global @openai/codex',
    )
    expect(commandLine(['sh', '-c', 'make check'])).toBe("sh -c 'make check'")
  })

  it('counts rounds against the project limit', () => {
    expect(roundsText(1, 3)).toBe('1 of 3')
    expect(roundsText(2, undefined)).toBe('2')
  })

  it('offers no check skip to a project without checks', () => {
    const ticket = { state: 'IMPLEMENTING', blocked_from: null, kind: 'github' } as const
    expect(canSkipChecks(ticket, { checks: [] })).toBe(false)
    expect(
      canSkipChecks(ticket, {
        checks: [{ name: 'test', run: 'make', timeout: '1h', remote: false }],
      }),
    ).toBe(true)
    expect(canSkipChecks(ticket)).toBe(true)
  })
})
