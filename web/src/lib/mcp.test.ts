import { describe, expect, it } from 'vitest'
import { isLink, NAV, navItems } from '@/components/app/nav'
import type { McpServer } from './api/types'
import { gatewayStatus, wanakuUiUrl } from './mcp'

function server(extra: Partial<McpServer> = {}): McpServer {
  return {
    id: 'docs',
    catalog: null,
    name: 'Docs',
    description: '',
    transport: 'http',
    command: '',
    args: [],
    url: 'https://docs.example.test/mcp',
    env: {},
    headers: {},
    docs_url: null,
    enabled: true,
    last_test: null,
    roles: [],
    used_by: [],
    missing_secrets: [],
    created_at: '',
    updated_at: '',
    ...extra,
  }
}

describe('gatewayStatus', () => {
  it('says nothing while Wanaku is off or the server is disabled', () => {
    expect(gatewayStatus(server())).toBeNull()
    expect(gatewayStatus(server({ gateway: { state: 'disabled' } }))).toBeNull()
  })

  it('tells a server that reaches agents from one that does not', () => {
    expect(gatewayStatus(server({ gateway: { state: 'available' } }))).toEqual({
      tone: 'success',
      label: 'Through Wanaku',
      detail: null,
    })
    const skipped = gatewayStatus(
      server({ gateway: { state: 'available', message: 'skipped 1 discovered entries' } }),
    )
    expect(skipped?.tone).toBe('warning')
    expect(skipped?.detail).toContain('skipped')
    const stdio = gatewayStatus(
      server({ transport: 'stdio', gateway: { state: 'unsupported', message: 'stdio' } }),
    )
    expect(stdio).toEqual({ tone: 'warning', label: 'Not through Wanaku', detail: 'stdio' })
    expect(gatewayStatus(server({ gateway: { state: 'unavailable' } }))?.tone).toBe('destructive')
  })
})

describe('navItems', () => {
  it('adds the Wanaku link before the foot only while Wanaku is on', () => {
    expect(navItems(null)).toEqual(NAV)
    const items = navItems({ ui_port: 8080, ui_url: 'https://wanaku.example.test/admin/' })
    const links = items.filter(isLink)
    expect(links).toHaveLength(1)
    expect(links[0]?.href).toBe('https://wanaku.example.test/admin/')
    expect(items.at(-1)?.foot).toBe(true)
    expect(items.at(-2)).toBe(links[0])
  })
})

describe('wanakuUiUrl', () => {
  it('links to the port on the host the page was reached by', () => {
    const triton = { protocol: 'http:', hostname: 'triton' }
    expect(wanakuUiUrl({ ui_port: 8867, ui_url: null }, triton)).toBe('http://triton:8867/admin/')
    const v6 = { protocol: 'https:', hostname: '[::1]' }
    expect(wanakuUiUrl({ ui_port: 8080, ui_url: null }, v6)).toBe('https://[::1]:8080/admin/')
  })

  it('keeps an address the daemon was given', () => {
    const ui = { ui_port: 8080, ui_url: 'https://wanaku.example.test/admin/' }
    expect(wanakuUiUrl(ui, { protocol: 'http:', hostname: 'triton' })).toBe(ui.ui_url)
  })
})
