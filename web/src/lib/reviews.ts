import type { Origin, PostedRound, PostedVerdict, Ticket } from '@/lib/api/types'

/** The rounds a review ticket posted, oldest first; none for another ticket. */
export function roundsOf(t: Ticket): PostedRound[] {
  return t.pr_review?.rounds ?? []
}

/** The last round a review ticket posted, if any. */
export function lastRound(t: Ticket): PostedRound | undefined {
  return roundsOf(t).at(-1)
}

const VERDICTS: Record<PostedVerdict, string> = {
  approve: 'Approved',
  request_changes: 'Changes requested',
  comment: 'Commented',
}

/** A verdict as people read it. */
export function verdictText(verdict: PostedVerdict): string {
  return VERDICTS[verdict]
}

/** How a review started: the intake took it, or a person asked for it. */
export function startedText(origin: Origin): string {
  return origin === 'autonomous' ? 'By the project' : 'By a person'
}

/** Who opened the reviewed pull request; `—` when the review does not know. */
export function authorText(t: Ticket): string {
  return t.pr_review?.author || (t.data.goal === 'review' ? t.data.author : null) || '—'
}

/** What a round's line comments come to: `2 line comments`; empty when unknown. */
export function linesText(lines: number | null): string {
  if (lines === null) return ''
  return lines === 1 ? '1 line comment' : `${lines} line comments`
}

/** The ticket of the same pull request that `t` links to: the one that adopted a
 * review, or the review a ticket came from. */
export function adoptionLink(t: Ticket): { id: number; label: string } | null {
  if (t.data.goal === 'review' && t.data.adopted_in) {
    return { id: t.data.adopted_in, label: 'Adopted in' }
  }
  if (t.data.goal === 'implement' && t.data.from_review) {
    return { id: t.data.from_review, label: 'Adopted from the review' }
  }
  return null
}
