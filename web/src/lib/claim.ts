import type { AdoptMode } from '@/lib/api/types'

/** Derived state for the claim dialog's adoption-mode selector. */

export interface AdoptChoice {
  /** Show the Takeover / Babysit selector: a real choice exists. */
  show: boolean
  /** Adopt in babysit mode without asking: the daemon's own work. */
  implicitBabysit: boolean
}

/**
 * How the claim dialog treats the adoption mode for a resolved reference.
 *
 * Adoption only comes up for a pull request, or for an issue that already has
 * pull requests. When it does, the selector is hidden and babysit is implicit
 * only on positive evidence of the daemon's own work (`own`): a pull request it
 * authored, or an issue whose existing pull requests are all on its own
 * repository — there is nothing to choose, as it can always push to its own
 * branch. For external work, and whenever ownership is unknown, the selector is
 * shown so takeover stays reachable.
 */
export function adoptChoice(ref: {
  isPr: boolean
  hasExistingPr: boolean
  own: boolean
}): AdoptChoice {
  const adopts = ref.isPr || ref.hasExistingPr
  return { show: adopts && !ref.own, implicitBabysit: adopts && ref.own }
}

/** What the claim dialog's reference allows. */
export interface ClaimContext {
  isPr: boolean
  hasExistingPr: boolean
  own: boolean
  /** An existing ticket waits for a person to choose an adoption mode. */
  awaitingMode: boolean
}

/** Whether "Analyze only" can apply: an analysis is of an issue, and a
 * ticket that waits for an adoption mode is settled by choosing one. */
export function canAnalyze(ctx: ClaimContext): boolean {
  return !ctx.isPr && !ctx.awaitingMode
}

/**
 * The adoption choice once "Analyze only" is taken into account: an analysis
 * changes no code and adopts no pull request, so it asks for no mode and
 * sends none (the daemon refuses `analyze` together with a mode).
 */
export function claimChoice(ctx: ClaimContext, analyze: boolean): AdoptChoice {
  if (analyze && canAnalyze(ctx)) return { show: false, implicitBabysit: false }
  return adoptChoice(ctx)
}

/** The `analyze` and `adopt_mode` fields of the claim request. */
export function claimModes(
  ctx: ClaimContext,
  values: { analyze: boolean; adopt_mode: '' | AdoptMode },
): { analyze: boolean; adopt_mode?: AdoptMode } {
  const analyze = values.analyze && canAnalyze(ctx)
  if (analyze) return { analyze, adopt_mode: undefined }
  const choice = adoptChoice(ctx)
  const chosen = choice.show ? values.adopt_mode : ''
  return { analyze, adopt_mode: chosen || (choice.implicitBabysit ? 'babysit' : undefined) }
}
