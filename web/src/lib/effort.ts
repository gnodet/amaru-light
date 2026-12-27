// The ticket's effort as the page reads it. The daemon (src/ticket.rs and
// src/lifecycle) is the authority; these only mirror its labels so the ticket
// page can name a level and where it came from.

import type { EffortLevel, EffortSource } from './api/types'

const LEVEL_LABEL: Record<EffortLevel, string> = {
  lite: 'Lite',
  balanced: 'Balanced',
  max: 'Max',
}

/** `balanced` reads as "Balanced". */
export function levelLabel(level: EffortLevel): string {
  return LEVEL_LABEL[level]
}

const SOURCE_LABEL: Record<EffortSource, string> = {
  default: 'the project default',
  user: 'a person',
  triage: 'triage',
  rules: 'the diff rules',
  escalated: 'escalation',
}

/** `triage` reads as "triage"; what set the ticket's level. */
export function effortSourceLabel(source: EffortSource): string {
  return SOURCE_LABEL[source]
}
