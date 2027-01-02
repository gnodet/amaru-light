// How the page words settings.

const UNITS: Record<string, [string, string]> = {
  s: ['second', 'seconds'],
  m: ['minute', 'minutes'],
  h: ['hour', 'hours'],
  d: ['day', 'days'],
}

/** `45m` → `45 minutes`, `forever` stays; anything else is shown as is. */
export function spanLabel(span: string): string {
  const match = /^(\d+)([smhd])$/.exec(span.trim())
  if (!match) return span
  const [, digits = '', unit = ''] = match
  const names = UNITS[unit]
  if (!names) return span
  const count = Number(digits)
  return `${count} ${count === 1 ? names[0] : names[1]}`
}

/** The title of the banner for what the daemon file still declares. */
export function importedText(count: number, file: string | null): string {
  const name = file?.split('/').pop() || 'the daemon file'
  return count === 1
    ? `1 entity was imported from ${name}. Remove it from the file.`
    : `${count} entities were imported from ${name}. Remove them from the file.`
}

/** What the daemon's machine takes on: up to `maxParallel` tickets at once;
 *  at 0 none that is new, while it finishes those already there; nothing
 *  while paused. */
export function capacityText(maxParallel: number, finishing: number, paused: boolean): string {
  if (paused) return 'paused: no step starts'
  if (maxParallel === 0) {
    if (!finishing) return 'no new ticket'
    return `no new ticket · finishing ${finishing} ${finishing === 1 ? 'ticket' : 'tickets'}`
  }
  return `up to ${maxParallel} ${maxParallel === 1 ? 'ticket' : 'tickets'} at once`
}

/** A command line as the operator would type it. */
export function commandLine(parts: readonly string[]): string {
  return parts
    .map((p) => (/^[\w@%+=:,./-]+$/.test(p) ? p : `'${p.replace(/'/g, `'\\''`)}'`))
    .join(' ')
}
