// The effort and plan settings as the page reads and checks them. The daemon
// (src/settings.rs) is the authority; these mirror its labels and the rules it
// enforces, so the page can name a value and refuse a bad one before saving.

import type { Adaptive, EffortSettings, EffortSource, Level, SelfReview } from './api/types'

/** The levels, from least to most effort; the order the daemon's `Level` has. */
export const LEVELS: readonly Level[] = ['lite', 'balanced', 'max']

/** The phases an effort level picks an agent for. */
export const PHASES = ['plan', 'implement', 'review'] as const
export type Phase = (typeof PHASES)[number]

const LEVEL_LABEL: Record<Level, string> = {
  lite: 'Lite',
  balanced: 'Balanced',
  max: 'Max',
}

/** `balanced` reads as "Balanced". */
export function levelLabel(level: Level): string {
  return LEVEL_LABEL[level]
}

/** Where `lite` sits in `lite < balanced < max`; for ordering and clamping. */
export function levelRank(level: Level): number {
  return LEVELS.indexOf(level)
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

const PLAN_LABEL: Record<Adaptive, string> = {
  off: 'Off: no plan phase',
  on: 'On: always plan',
  adaptive: 'Adaptive: triage decides',
}

/** How the `plan` setting reads. */
export function planLabel(plan: Adaptive): string {
  return PLAN_LABEL[plan]
}

const PHASE_LABEL: Record<Phase, string> = {
  plan: 'Plan',
  implement: 'Implement',
  review: 'Review',
}

export function phaseLabel(phase: Phase): string {
  return PHASE_LABEL[phase]
}

/**
 * The agent entries of `effort`, flattened to `[phase, level, agent]`, in
 * phase then level order, so the page can list the matrix without holes.
 */
export function effortAgents(effort: EffortSettings | undefined): [Phase, Level, string][] {
  const rows: [Phase, Level, string][] = []
  for (const phase of PHASES) {
    const byLevel = effort?.agents?.[phase]
    if (!byLevel) continue
    for (const level of LEVELS) {
      const agent = byLevel[level]
      if (agent) rows.push([phase, level, agent])
    }
  }
  return rows
}

/**
 * Why the effort settings cannot be saved, or null. Mirrors the daemon's
 * `validate_effort` in src/settings.rs: `effort.max` must not be below
 * `effort.default`, and `effort.triage` is required when the plan or the self
 * review is adaptive. Agent existence is left to the daemon, which alone knows
 * the configured profiles and runtimes.
 */
export function effortProblem(
  plan: Adaptive,
  self: SelfReview,
  effort: EffortSettings | undefined,
): string | null {
  if (effort && levelRank(effort.max) < levelRank(effort.default)) {
    return 'The effort ceiling (effort.max) must not be below the default (effort.default).'
  }
  if ((plan === 'adaptive' || self === 'adaptive') && !effort?.triage?.trim()) {
    return 'A triage agent (effort.triage) is required when plan or self-review is adaptive.'
  }
  return null
}
