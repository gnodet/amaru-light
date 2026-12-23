import { useQuery } from '@tanstack/react-query'
import { CircleCheck, CircleX } from 'lucide-react'
import { Mono, none, Section, Setting, Tags, YesNo } from '@/components/app/settings-list'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { infoQuery } from '@/lib/api/queries'
import type { AgentConfig, Info, Readiness } from '@/lib/api/types'
import { relative } from '@/lib/format'
import { commandLine, spanLabel } from '@/lib/settings'

function Daemon({ info }: { info: Info }) {
  const d = info.daemon
  return (
    <Section title="Daemon">
      <Setting name="Version">{info.version}</Setting>
      <Setting name="Polls every" yaml="poll_interval">
        {spanLabel(d.poll_interval)}
      </Setting>
      <Setting name="Tickets at once" yaml="max_parallel">
        {d.max_parallel}
      </Setting>
      <Setting name="State" yaml="state_dir">
        <Mono value={d.state_dir} />
      </Setting>
      <Setting name="GitHub CLI" yaml="gh">
        <Mono value={d.gh} />
      </Setting>
      <Setting name="GitHub host" yaml="github_host">
        <Mono value={d.github_host} />
      </Setting>
      <Setting name="Bot login" yaml="bot_login">
        {d.bot_login ?? none}
      </Setting>
      <Setting name="Web page" yaml="web.listen">
        <Mono value={d.web.listen} />
      </Setting>
    </Section>
  )
}

function Guard({ info }: { info: Info }) {
  const g = info.daemon.guard
  return (
    <Section title="Prompt guard">
      <Setting name="Enabled" yaml="guard.enabled">
        <Badge tone={g.enabled ? 'success' : 'warning'}>{g.enabled ? 'on' : 'off'}</Badge>
      </Setting>
      <Setting name="Command" yaml="guard.command">
        <Mono value={g.command} />
      </Setting>
      <Setting name="Config" yaml="guard.config">
        <Mono value={g.config} />
      </Setting>
      <Setting name="Checks" yaml="guard.inputs">
        <Tags values={g.inputs} />
      </Setting>
      <Setting name="On error" yaml="guard.on_error">
        <YesNo value={g.on_error === 'block'} yes="Block the ticket" no="Let the text through" />
      </Setting>
      <Setting name="Timeout" yaml="guard.timeout">
        {spanLabel(g.timeout)}
      </Setting>
    </Section>
  )
}

function ReadinessBadge({ readiness: r }: { readiness: Readiness | undefined }) {
  if (!r) return <Badge tone="muted">not checked yet</Badge>
  return (
    <span className="flex flex-wrap items-center gap-2">
      <Badge tone={r.ready ? 'success' : 'warning'} title={r.detail}>
        {r.ready ? <CircleCheck aria-hidden="true" /> : <CircleX aria-hidden="true" />}
        {r.ready ? 'ready' : 'not ready'}
      </Badge>
      {r.checked_at ? (
        <span className="text-label text-muted-foreground">checked {relative(r.checked_at)}</span>
      ) : null}
    </span>
  )
}

function Agent({ name, agent: a, info }: { name: string; agent: AgentConfig; info: Info }) {
  const key = `agents.${name}`
  return (
    <Section title={`Agent ${name}`}>
      <Setting name="Signed in">
        <ReadinessBadge readiness={info.agents[name]} />
      </Setting>
      <Setting name="Driver" yaml={`${key}.driver`}>
        {a.driver}
      </Setting>
      <Setting name="Command" yaml={`${key}.command`}>
        <Mono value={commandLine([a.command, ...a.args])} />
      </Setting>
      <Setting name="Environment" yaml={`${key}.env`}>
        <Tags values={a.env_names} />
      </Setting>
      <Setting name="Instructions" yaml={`${key}.instructions`}>
        <Mono value={a.instructions} />
      </Setting>
      <Setting name="Setup" yaml={`${key}.setup`}>
        {a.setup.length ? (
          <ul className="flex flex-col gap-1">
            {a.setup.map((step) => (
              <li key={step.join(' ')}>
                <Mono value={commandLine(step)} />
              </li>
            ))}
          </ul>
        ) : (
          none
        )}
      </Setting>
      <Setting name="Install" yaml={`${key}.install`}>
        {a.install === null ? (
          'the default'
        ) : a.install.length ? (
          <Mono value={commandLine(a.install)} />
        ) : (
          'turned off'
        )}
      </Setting>
    </Section>
  )
}

/** The settings in effect, read only: every key with its value, defaults included. */
export function DaemonSettingsCard() {
  const { data: info } = useQuery(infoQuery)
  return (
    <Card>
      <CardHeader>
        <CardTitle>In effect</CardTitle>
        <CardDescription>
          Every setting the daemon runs with, defaults included, with its key in the daemon file.
          Environment variables show by name only.
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col">
        {!info ? (
          <Skeleton className="h-64" />
        ) : (
          <>
            <Daemon info={info} />
            <Guard info={info} />
            {Object.entries(info.daemon.agents).map(([name, agent]) => (
              <Agent key={name} name={name} agent={agent} info={info} />
            ))}
          </>
        )}
      </CardContent>
    </Card>
  )
}
