import { describe, expect, it } from 'vitest'
import type { PostedRound, Ticket } from '@/lib/api/types'
import {
  adoptionLink,
  authorText,
  lastRound,
  linesText,
  roundsOf,
  startedText,
  verdictText,
} from './reviews'

const round = (n: number, verdict: PostedRound['verdict']): PostedRound => ({
  round: n,
  head: 'abc1234',
  verdict,
  url: null,
  lines: n,
  at: '2026-12-01T10:00:00Z',
})

const ticket = (over: Partial<Ticket>): Ticket => ({ ...({} as Ticket), ...over })

describe('reviews', () => {
  it('reads the rounds of a review ticket and none of another', () => {
    const review = ticket({
      data: { goal: 'review', author: 'alice' },
      pr_review: { author: 'alice', rounds: [round(1, 'request_changes'), round(2, 'approve')] },
    })
    expect(roundsOf(review)).toHaveLength(2)
    expect(lastRound(review)?.verdict).toBe('approve')
    expect(authorText(review)).toBe('alice')
    const other = ticket({ data: { goal: 'implement' } })
    expect(roundsOf(other)).toEqual([])
    expect(lastRound(other)).toBeUndefined()
    expect(authorText(other)).toBe('—')
  })

  it('says verdicts, beginnings and line comments as people read them', () => {
    expect(verdictText('request_changes')).toBe('Changes requested')
    expect(startedText('autonomous')).toBe('By the project')
    expect(startedText('manual')).toBe('By a person')
    expect(linesText(1)).toBe('1 line comment')
    expect(linesText(0)).toBe('0 line comments')
    expect(linesText(null)).toBe('')
  })

  it('links the review and the ticket that adopted its pull request', () => {
    const review = ticket({ data: { goal: 'review', adopted_in: 7 } })
    expect(adoptionLink(review)).toEqual({ id: 7, label: 'Adopted in' })
    const adopted = ticket({ data: { goal: 'implement', from_review: 3 } })
    expect(adoptionLink(adopted)).toEqual({ id: 3, label: 'Adopted from the review' })
    expect(adoptionLink(ticket({ data: { goal: 'implement' } }))).toBeNull()
  })
})
