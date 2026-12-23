// Helpers for the MCP server pages: status, specs and secret references.

import type { McpServer, McpServerSpec, ProfileMcpServer, WanakuUi } from './api/types'

/** Where operators find more servers; it has no API, so the page links to it. */
export const MCP_CATALOG_URL = 'https://mcpcatalog.dev/'

/**
 * The link to Wanaku's Admin UI: `ui_url` when the daemon has one, else
 * `/admin/` on its port of the host this page was reached by, so that the
 * link works from another machine too. (`hostname` keeps an IPv6 address's
 * brackets.)
 */
export function wanakuUiUrl(
  wanaku: WanakuUi,
  page?: Pick<Location, 'protocol' | 'hostname'>,
): string {
  if (wanaku.ui_url) return wanaku.ui_url
  const { protocol, hostname } = page ?? window.location
  return `${protocol}//${hostname}:${wanaku.ui_port}/admin/`
}

export type Tone = 'success' | 'warning' | 'destructive' | 'muted'

/** What the list and the page say about a server, most pressing first. */
export function serverStatus(s: McpServer): { tone: Tone; label: string } {
  if (!s.enabled) return { tone: 'muted', label: 'Disabled' }
  if (s.missing_secrets.length) {
    return { tone: 'warning', label: `Needs ${s.missing_secrets.join(', ')}` }
  }
  if (!s.last_test) return { tone: 'muted', label: 'Not tested' }
  if (!s.last_test.ok) return { tone: 'destructive', label: 'Test failed' }
  const n = s.last_test.tools.length
  return { tone: 'success', label: `${n} tool${n === 1 ? '' : 's'}` }
}

/**
 * How a server reaches agents while Wanaku is on, or null while it is off
 * (or the server is disabled). `detail` says why, or which tools Wanaku
 * skipped because another server has their names.
 */
export function gatewayStatus(
  s: McpServer,
): { tone: Tone; label: string; detail: string | null } | null {
  const g = s.gateway
  if (!g || g.state === 'disabled') return null
  const detail = g.message ?? null
  switch (g.state) {
    case 'unsupported':
      return { tone: 'warning', label: 'Not through Wanaku', detail }
    case 'unknown':
      return { tone: 'warning', label: 'Wanaku did not answer', detail }
    case 'missing':
      return { tone: 'warning', label: 'No Wanaku forward', detail }
    case 'unavailable':
      return { tone: 'destructive', label: 'Wanaku cannot list its tools', detail }
    case 'available':
      return detail
        ? { tone: 'warning', label: 'Through Wanaku, tools skipped', detail }
        : { tone: 'success', label: 'Through Wanaku', detail }
  }
}

/** The editable part of a server. */
export function specOf(s: McpServer): McpServerSpec {
  return {
    name: s.name,
    description: s.description,
    transport: s.transport,
    command: s.command,
    args: [...s.args],
    url: s.url,
    env: { ...s.env },
    headers: { ...s.headers },
    docs_url: s.docs_url,
    enabled: s.enabled,
  }
}

/** The command line or URL, as one line. */
export function address(s: Pick<McpServerSpec, 'transport' | 'command' | 'args' | 'url'>): string {
  return s.transport === 'http' ? s.url : [s.command, ...s.args].join(' ')
}

const REFERENCE = /\$\{([^}]*)\}/g

/** The secrets a spec names, each once, in order. */
export function referencedSecrets(spec: McpServerSpec): string[] {
  const texts = [
    spec.command,
    spec.url,
    ...spec.args,
    ...Object.values(spec.env),
    ...Object.values(spec.headers),
  ]
  const out: string[] = []
  for (const text of texts) {
    for (const m of text.matchAll(REFERENCE)) {
      if (m[1] && !out.includes(m[1])) out.push(m[1])
    }
  }
  return out
}

/** A reason the form cannot be saved yet, or null. Mirrors `McpServerSpec::clean`. */
export function specProblem(spec: McpServerSpec): string | null {
  if (!spec.name.trim()) return 'Enter a name.'
  if (spec.name.trim().length > 80) return 'The name is at most 80 characters.'
  if (spec.transport === 'stdio' && !spec.command.trim()) return 'Enter the command that starts it.'
  if (spec.transport === 'http') {
    const url = spec.url.trim()
    const local = /^http:\/\/(localhost|127\.0\.0\.1|\[::1\])([:/]|$)/.test(url)
    if (!url.startsWith('https://') && !local)
      return 'The URL starts with https:// (http:// only for localhost).'
  }
  if (spec.docs_url && !spec.docs_url.trim().startsWith('https://')) {
    return 'The docs page is an https:// address.'
  }
  for (const name of referencedSecrets(spec)) {
    if (!/^[A-Z_][A-Z0-9_]*$/.test(name))
      return `\${${name}} does not name a secret: use A-Z, 0-9 and _.`
  }
  return null
}

/** The spec as the API takes it: trimmed, with fields of the other transport left out. */
export function cleanSpec(spec: McpServerSpec): McpServerSpec {
  const stdio = spec.transport === 'stdio'
  return {
    ...spec,
    name: spec.name.trim(),
    description: spec.description.trim(),
    command: stdio ? spec.command.trim() : '',
    args: stdio ? spec.args.map((a) => a.trim()).filter(Boolean) : [],
    url: stdio ? '' : spec.url.trim(),
    env: stdio ? spec.env : {},
    headers: stdio ? {} : spec.headers,
    docs_url: spec.docs_url?.trim() || null,
  }
}

/** Whether a profile keeps a role's server on, for every project. */
export function roleServerOn(links: ProfileMcpServer[], id: string): boolean {
  return !links.some((l) => l.server === id && l.project === null && !l.active)
}

/** Switch a role's server on or off for every project. */
export function setRoleServer(
  links: ProfileMcpServer[],
  id: string,
  on: boolean,
): ProfileMcpServer[] {
  const rest = links.filter((l) => !(l.server === id && l.project === null && !l.active))
  return on ? rest : [...rest, { server: id, project: null, active: false }]
}
