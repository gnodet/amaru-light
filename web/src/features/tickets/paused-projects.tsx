import { Link } from '@tanstack/react-router'
import { PauseCircle } from 'lucide-react'
import { Callout } from '@/components/app/page'
import type { AgentPlace, Info, Project } from '@/lib/api/types'

/** Where an agent could not take work, named: the daemon's own machine, or
 *  a host. An agent reaches `waiting_for_sign_in` only when every place is
 *  out, so this lists them all. */
function placesOut(p: Project, agent: string): AgentPlace[] {
  return (p.agent_places[agent] ?? []).filter((place) => !place.ready)
}

/** What to do about it, which depends on where it is out: the page signs
 *  the daemon's own machine in, but a host's CLI lives on that machine. */
function remedy(p: Project): 'local' | 'host' | 'both' {
  const out = p.waiting_for_sign_in.flatMap((a) => placesOut(p, a))
  const local = out.some((place) => place.name === 'local')
  const host = out.some((place) => place.name !== 'local')
  if (local && host) return 'both'
  return host ? 'host' : 'local'
}

function AgentsLink() {
  return (
    <>
      Sign in on the{' '}
      <Link to="/agents" className="text-primary underline">
        Agents
      </Link>{' '}
      page
    </>
  )
}

function Remedy({ project: p }: { project: Project }) {
  const where = remedy(p)
  if (where === 'host') {
    return <>Sign the CLI in on the host itself; the daemon picks work up on its next poll.</>
  }
  if (where === 'both') {
    return (
      <>
        <AgentsLink />, and sign the CLI in on each host; the daemon picks work up on its next poll.
      </>
    )
  }
  return (
    <>
      <AgentsLink />; the daemon picks work up again on its next poll.
    </>
  )
}

/** The daemon is paused: no step starts anywhere until it is resumed. */
function DaemonPaused() {
  return (
    <Callout tone="warning" icon={PauseCircle} title="The daemon is paused">
      No step starts on any machine, and no issue is claimed. Resume it in the{' '}
      <Link to="/settings" className="text-primary underline">
        Settings
      </Link>
      ; the waiting tickets then go on.
    </Callout>
  )
}

/** Projects whose agent is signed out everywhere: the daemon takes no work
 *  for them. An agent signed out on one host only is not listed — the work
 *  runs in the places that are left. A paused daemon says so first. */
export function PausedProjects({ info, repo }: { info: Info | undefined; repo?: string }) {
  const waiting =
    info?.projects.filter(
      (p) => p.waiting_for_sign_in.length && (!repo || p.repo.toLowerCase() === repo.toLowerCase()),
    ) ?? []
  const paused = info?.daemon.paused ?? false
  if (!waiting.length && !paused) return null
  return (
    <div className="flex flex-col gap-2">
      {paused ? <DaemonPaused /> : null}
      {waiting.map((p) => {
        const names = p.waiting_for_sign_in.join(' and ')
        const verb = p.waiting_for_sign_in.length === 1 ? 'is' : 'are'
        const places = p.waiting_for_sign_in.flatMap((a) => p.agent_places[a] ?? [])
        // Without hosts the daemon's machine is the only place: no need to
        // name it.
        const hosted = places.some((place) => place.name !== 'local')
        const where = hosted
          ? [...new Set(p.waiting_for_sign_in.flatMap((a) => placesOut(p, a)).map((x) => x.name))]
          : []
        if (!places.length) {
          // `max_parallel: 0` and no host online that takes new tickets.
          return (
            <Callout
              key={p.repo}
              tone="destructive"
              icon={PauseCircle}
              title={`Not taking work for ${p.repo}`}
            >
              No host that takes new tickets is online, and this machine takes no new ticket
              (max_parallel is 0). Start a host; the daemon picks work up on its next poll.
            </Callout>
          )
        }
        return (
          <Callout
            key={p.repo}
            tone="destructive"
            icon={PauseCircle}
            title={`Not taking work for ${p.repo}`}
          >
            Agent {names} {verb} not signed in
            {where.length ? ` in any place (${where.join(', ')})` : ''}. <Remedy project={p} />
          </Callout>
        )
      })}
    </div>
  )
}
