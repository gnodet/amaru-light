import { useQuery } from '@tanstack/react-query'
import {
  ArrowUpFromLine,
  Ban,
  Check,
  FastForward,
  LoaderCircle,
  Play,
  RotateCcw,
  Upload,
} from 'lucide-react'
import type { ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import { Tooltip } from '@/components/ui/tooltip'
import {
  infoQuery,
  useChooseAgent,
  useForkFirst,
  useTicketAction,
  type TicketAction,
} from '@/lib/api/queries'
import type { Ticket } from '@/lib/api/types'
import { optionLabel } from '@/lib/agents'
import { offersForkFirst, offersPromote, workFork } from '@/lib/promotion'
import {
  awaitedMode,
  canPublish,
  canResolve,
  canRetry,
  canSkipChecks,
  canUnblock,
  isDiscussion,
  isOpen,
  projectOf,
} from '@/lib/tickets'
import { AgentSelect } from '../agent-select'

const DONE: Record<TicketAction, string> = {
  unblock: 'Unblocked: the ticket continues at the next poll.',
  publish: 'Publishing: checks, then the branch and the pull request.',
  'skip-checks': 'The checks are skipped this time.',
  promote: 'Promoting: the agent drafts the upstream text, then waits for your approval.',
  retry: 'Retrying: the ticket is picked up at the next poll.',
  cancel: 'Cancelled.',
  resolve: 'Resolved.',
}

function AgentSwitch({ ticket }: { ticket: Ticket }) {
  const { data: info } = useQuery(infoQuery)
  const choose = useChooseAgent(ticket.id)
  const options = info?.agent_options ?? []
  if (!isOpen(ticket) || !ticket.agent || options.length < 2) return null
  return (
    <Tooltip content="Another agent takes over at the next agent turn, in a new session that starts from the commits so far.">
      <div className="w-52">
        <AgentSelect
          options={options}
          project={{
            repo: ticket.repo,
            ownAccountsOnly: projectOf(info?.projects, ticket.repo)?.own_accounts_only,
          }}
          value={ticket.agent}
          label="Agent for this ticket"
          disabled={choose.isPending}
          onChange={(agent) => {
            if (!agent || agent === ticket.agent) return
            choose.mutate(agent, {
              onSuccess: () => {
                const next =
                  ticket.state !== 'BLOCKED'
                    ? ''
                    : ticket.answer_on_page
                      ? ' The ticket still waits for an answer to its workflow request.'
                      : awaitedMode(ticket) !== null
                        ? ' The ticket still waits for babysit or takeover.'
                        : ' The ticket still waits for Unblock or guidance.'
                toast.success(
                  `${optionLabel(options, agent)} works on this ticket`,
                  ticket.session_id
                    ? `It takes over at the next agent turn, in a new session that starts from the commits so far.${next}`
                    : next.trim() || undefined,
                )
              },
              onError: (e) => toast.error('Could not switch the agent', errorText(e)),
            })
          }}
        />
      </div>
    </Tooltip>
  )
}

/** A control that cannot act now but stays focusable, so its reason can be read. */
const UNAVAILABLE = 'aria-disabled:cursor-not-allowed aria-disabled:opacity-50'

/** "Work on the fork first": changes only until the ticket's workflow starts. */
function ForkFirstSwitch({ ticket }: { ticket: Ticket }) {
  const { data: info } = useQuery(infoQuery)
  const project = projectOf(info?.projects, ticket.repo)
  const change = useForkFirst(ticket.id)
  if (!offersForkFirst(ticket, project)) return null
  const fork = workFork(ticket) ?? project?.fork
  const refusal = ticket.fork_first_refusal
  const id = `fork-first-${ticket.id}`
  const reasonId = `${id}-reason`
  return (
    <span className="flex items-center gap-2">
      <Tooltip
        content={
          refusal ??
          `The pull request opens inside ${fork ?? 'the fork'} first, and upstream only once you promote it and approve its text.`
        }
      >
        {/* Unavailable, not disabled: it stays focusable, so the tooltip and the
            description give the reason to keyboard and screen reader users too. */}
        <Switch
          id={id}
          checked={ticket.fork_first}
          disabled={change.isPending}
          aria-disabled={refusal ? true : undefined}
          aria-describedby={refusal ? reasonId : undefined}
          className={UNAVAILABLE}
          onCheckedChange={(on) => {
            if (refusal) return
            change.mutate(on, {
              onSuccess: () =>
                toast.success(
                  on ? 'The ticket works on the fork first' : 'The ticket works upstream',
                ),
              onError: (e) => toast.error('The daemon refused', errorText(e)),
            })
          }}
        />
      </Tooltip>
      <Label htmlFor={id} className="font-normal">
        Work on the fork first
      </Label>
      {refusal ? (
        <span id={reasonId} className="sr-only">
          {refusal}
        </span>
      ) : null}
    </span>
  )
}

/** Ends the review on the fork: the agent drafts the upstream text for your approval. */
function PromoteButton({
  ticket,
  disabled,
  pending,
  onPromote,
}: {
  ticket: Ticket
  /** Another action of the ticket runs. */
  disabled: boolean
  pending: boolean
  onPromote: () => void
}) {
  if (!offersPromote(ticket)) return null
  const refusal = ticket.promote_refusal
  const reasonId = `promote-${ticket.id}-reason`
  const button = (
    <Button
      variant="primary"
      disabled={disabled}
      aria-disabled={refusal ? true : undefined}
      aria-describedby={refusal ? reasonId : undefined}
      className={UNAVAILABLE}
      onClick={refusal ? (e) => e.preventDefault() : undefined}
    >
      {pending ? <LoaderCircle className="animate-spin" /> : <ArrowUpFromLine />}
      Promote
    </Button>
  )
  if (refusal) {
    // Unavailable, not disabled: it stays focusable, so the tooltip and the
    // description give the reason to keyboard and screen reader users too.
    return (
      <>
        <Tooltip content={refusal}>{button}</Tooltip>
        <span id={reasonId} className="sr-only">
          {refusal}
        </span>
      </>
    )
  }
  return (
    <Confirm
      title={`Promote ticket ${ticket.id} upstream?`}
      description={
        <div className="flex flex-col gap-2">
          <p>
            The review on {workFork(ticket) ?? 'the fork'} ends. The agent drafts the upstream pull
            request{ticket.kind.startsWith('fork:') ? ' and issue' : ''} from the work and its
            review.
          </p>
          <p>
            {ticket.kind.startsWith('fork:')
              ? 'Nothing opens upstream until you approve the drafts on this page.'
              : 'The upstream pull request opens only once you approve the drafts on this page: until then, the upstream issue only links to the work on the fork.'}{' '}
            Rejecting them, with a comment, sends the work back to the fork.
          </p>
        </div>
      }
      confirm="Draft the upstream text"
      onConfirm={onPromote}
      trigger={button}
    />
  )
}

/** What the operator can do with the ticket now. */
export function TicketActions({ ticket }: { ticket: Ticket }) {
  const action = useTicketAction(ticket.id)
  const { data: info } = useQuery(infoQuery)
  const project = projectOf(info?.projects, ticket.repo)
  const run = (what: TicketAction) =>
    action.mutate(what, {
      onSuccess: () => toast.success(DONE[what]),
      onError: (e) => toast.error('The daemon refused', errorText(e)),
    })
  const busy = (what: TicketAction) => action.isPending && action.variables === what
  const icon = (what: TicketAction, idle: ReactNode) =>
    busy(what) ? <LoaderCircle className="animate-spin" /> : idle

  return (
    <>
      <AgentSwitch ticket={ticket} />
      <ForkFirstSwitch ticket={ticket} />
      <PromoteButton
        ticket={ticket}
        disabled={action.isPending}
        pending={busy('promote')}
        onPromote={() => run('promote')}
      />
      {canUnblock(ticket) ? (
        <Tooltip content="The ticket continues from where it stopped.">
          <Button variant="primary" disabled={action.isPending} onClick={() => run('unblock')}>
            {icon('unblock', <Play />)}
            Unblock
          </Button>
        </Tooltip>
      ) : null}
      {canPublish(ticket) ? (
        <Tooltip content="Run the checks (unless skipped), then push the branch and open or update the pull request, without another agent turn.">
          <Button disabled={action.isPending} onClick={() => run('publish')}>
            {icon('publish', <Upload />)}
            Publish
          </Button>
        </Tooltip>
      ) : null}
      {canSkipChecks(ticket, project) ? (
        <Tooltip content="The ticket goes on as if the checks passed, this time only. Running checks stop; the pull request says they were skipped.">
          <Button disabled={action.isPending} onClick={() => run('skip-checks')}>
            {icon('skip-checks', <FastForward />)}
            Skip checks
          </Button>
        </Tooltip>
      ) : null}
      {canRetry(ticket) ? (
        <Tooltip content="Clear the error backoff and let the scheduler pick the ticket up again, or revive a cancelled ticket.">
          <Button disabled={action.isPending} onClick={() => run('retry')}>
            {icon('retry', <RotateCcw />)}
            Retry
          </Button>
        </Tooltip>
      ) : null}
      {canResolve(ticket) ? (
        <Tooltip content="Mark the discussion done. You can still reopen it by sending a message.">
          <Button variant="primary" disabled={action.isPending} onClick={() => run('resolve')}>
            {icon('resolve', <Check />)}
            Resolve
          </Button>
        </Tooltip>
      ) : null}
      {isOpen(ticket) ? (
        <Confirm
          title={
            isDiscussion(ticket) ? `Close discussion ${ticket.id}?` : `Cancel ticket ${ticket.id}?`
          }
          description={
            isDiscussion(ticket)
              ? 'A running agent turn is stopped. You can reopen it later by sending a message.'
              : 'A running agent is stopped. The branch and the pull request stay. It is not picked up again by itself: retry or guide this ticket to go on.'
          }
          confirm={isDiscussion(ticket) ? 'Close discussion' : 'Cancel ticket'}
          destructive
          onConfirm={() => run('cancel')}
          trigger={
            <Button variant="destructive" disabled={action.isPending}>
              {icon('cancel', <Ban />)}
              {isDiscussion(ticket) ? 'Close' : 'Cancel'}
            </Button>
          }
        />
      ) : null}
    </>
  )
}
