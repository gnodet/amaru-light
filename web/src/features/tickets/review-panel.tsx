import { useNavigate } from '@tanstack/react-router'
import { ExternalLink, GitPullRequest, LoaderCircle } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { toast } from '@/components/ui/toast'
import { useClaim } from '@/lib/api/queries'
import { relative, stamp } from '@/lib/format'
import { useTimeZone } from '@/lib/time-zone'
import type { AdoptMode, PostedRound, Ticket } from '@/lib/api/types'
import { adoptionLink, linesText, roundsOf, verdictText } from '@/lib/reviews'
import { isOpen, stateLabel } from '@/lib/tickets'
import { AdoptModeField } from './adopt-mode-field'
import { TicketLink } from './ticket-link'

/** One posted round: its number, the commit it read, the verdict and the review on GitHub. */
function Round({ round }: { round: PostedRound }) {
  const lines = linesText(round.lines)
  const zone = useTimeZone()
  return (
    <li className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-3 text-body-sm">
      <span className="font-medium">Round {round.round}</span>
      <code className="font-mono text-code text-muted-foreground">{round.head.slice(0, 7)}</code>
      <span>{verdictText(round.verdict)}</span>
      {lines ? <span className="text-muted-foreground">{lines}</span> : null}
      <span className="text-label text-muted-foreground" title={stamp(round.at, zone)}>
        {relative(round.at)}
      </span>
      {round.url ? (
        <a
          href={round.url}
          target="_blank"
          rel="noopener noreferrer"
          className="ml-auto inline-flex items-center gap-1 text-label text-primary hover:underline"
        >
          Open the review
          <ExternalLink className="size-3.5" aria-hidden="true" />
        </a>
      ) : null}
    </li>
  )
}

/** The rounds a review ticket posted, oldest first. */
function Rounds({ rounds }: { rounds: PostedRound[] }) {
  return (
    <Card>
      {rounds.length === 0 ? (
        <p className="px-5 py-4 text-body-sm text-muted-foreground">No round posted yet.</p>
      ) : (
        <ol className="divide-y divide-border">
          {rounds.map((r) => (
            <Round key={r.round} round={r} />
          ))}
        </ol>
      )}
    </Card>
  )
}

/** The other tickets of the same pull request: the one that adopted the review,
 * the review a ticket came from, and those still working on it. */
function Linked({ ticket }: { ticket: Ticket }) {
  const link = adoptionLink(ticket)
  const others = (ticket.pull_owners ?? []).filter((o) => o.id !== link?.id)
  if (!link && others.length === 0) return null
  return (
    <ul className="flex flex-col gap-1 text-body-sm">
      {link ? (
        <li>
          {link.label}{' '}
          <TicketLink id={link.id} className="font-medium text-primary hover:underline">
            ticket {link.id}
          </TicketLink>
        </li>
      ) : null}
      {others.map((o) => (
        <li key={o.id}>
          Also on this pull request:{' '}
          <TicketLink id={o.id} className="font-medium text-primary hover:underline">
            ticket {o.id}
          </TicketLink>{' '}
          <span className="text-muted-foreground">
            ({o.goal}, {stateLabel(o.state)})
          </span>
        </li>
      ))}
    </ul>
  )
}

/** The review's rounds and the tickets it is linked to; for a ticket that came
 * from a review, only the link back. */
export function ReviewPanel({ ticket }: { ticket: Ticket }) {
  const review = ticket.goal === 'review'
  if (!review && !adoptionLink(ticket) && !ticket.pull_owners?.length) return null
  return (
    <section aria-labelledby="review-title" className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 id="review-title" className="text-subheading">
          {review ? 'Review rounds' : 'Pull request'}
        </h2>
        {review && isOpen(ticket) ? <AdoptReview ticket={ticket} /> : null}
      </div>
      <Linked ticket={ticket} />
      {review ? <Rounds rounds={roundsOf(ticket)} /> : null}
    </section>
  )
}

/** Adopt the reviewed pull request: the review ends and a ticket of its own
 * babysits the pull request or takes it over, with the findings of the last round. */
function AdoptReview({ ticket }: { ticket: Ticket }) {
  const [open, setOpen] = useState(false)
  const [mode, setMode] = useState<'' | AdoptMode>('')
  const claim = useClaim()
  const navigate = useNavigate()
  const adopt = async () => {
    if (!mode) return
    const body = { issue: ticket.reference, agent: '', analyze: false, review: false }
    try {
      const { outcome, ticket: t } = await claim.mutateAsync({ ...body, adopt_mode: mode })
      setOpen(false)
      if (outcome === 'queued') toast.success(`Adopted in ticket ${t.id}`, 'The review is over.')
      else toast.info(`Ticket ${t.id} already works on the pull request`)
      void navigate({ to: '/tickets/$id', params: { id: t.id } })
    } catch {
      // `claim.error` says why, in the dialog.
    }
  }
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
        <GitPullRequest aria-hidden="true" />
        Adopt
      </Button>
      <AdoptDialog
        ticket={ticket}
        mode={mode}
        setMode={setMode}
        pending={claim.isPending}
        error={claim.isError ? errorText(claim.error) : null}
        onAdopt={() => void adopt()}
      />
    </Dialog>
  )
}

function AdoptDialog(props: {
  ticket: Ticket
  mode: '' | AdoptMode
  setMode: (mode: '' | AdoptMode) => void
  pending: boolean
  error: string | null
  onAdopt: () => void
}) {
  return (
    <DialogContent>
      <DialogHeader>
        <DialogTitle>
          Adopt pull request #{props.ticket.pr_number ?? props.ticket.number}
        </DialogTitle>
        <DialogDescription>
          The review ends, and a new ticket works on the pull request with the findings of the last
          round.
        </DialogDescription>
      </DialogHeader>
      <AdoptModeField
        value={props.mode}
        onChange={props.setMode}
        canBabysit
        disabled={props.pending}
      />
      {props.error ? (
        <p role="alert" className="text-label text-destructive">
          {props.error}
        </p>
      ) : null}
      <DialogFooter>
        <Button variant="primary" disabled={!props.mode || props.pending} onClick={props.onAdopt}>
          {props.pending ? <LoaderCircle className="animate-spin" /> : null}
          End the review and adopt
        </Button>
      </DialogFooter>
    </DialogContent>
  )
}
