import { useQuery } from '@tanstack/react-query'
import { Ban, Check, FastForward, LoaderCircle, Play, RotateCcw, Upload } from 'lucide-react'
import type { ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { toast } from '@/components/ui/toast'
import { Tooltip } from '@/components/ui/tooltip'
import { infoQuery, useChooseAgent, useTicketAction, type TicketAction } from '@/lib/api/queries'
import type { Ticket } from '@/lib/api/types'
import { optionLabel } from '@/lib/agents'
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
