import { useQuery, useQueryClient } from '@tanstack/react-query'
import { CircleCheck, CircleX, Download, LoaderCircle, TriangleAlert, Trash2 } from 'lucide-react'
import { useEffect, useRef, type ComponentProps, type ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { Linkified } from '@/components/app/linkified'
import { Callout, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { toast } from '@/components/ui/toast'
import { installQuery, keys, useInstall, useUninstall } from '@/lib/api/queries'
import type { Runtime } from '@/lib/api/types'
import { diagnosisTitle } from '@/lib/agents'
import { RuntimeArgs } from './runtime-args'
import { Session } from './session'

function StatusBadge({ runtime, running }: { runtime: Runtime; running: boolean }) {
  if (running) {
    return (
      <Badge tone="info">
        <LoaderCircle className="animate-spin" aria-hidden="true" />
        working…
      </Badge>
    )
  }
  return runtime.installed ? (
    <Badge tone="success">
      <CircleCheck aria-hidden="true" />
      installed
    </Badge>
  ) : (
    <Badge tone="warning">
      <CircleX aria-hidden="true" />
      not installed
    </Badge>
  )
}

function usedBy(r: Runtime): string {
  const parts = [
    r.used_by.projects.length ? `projects ${r.used_by.projects.join(', ')}` : null,
    r.used_by.profiles.length ? `profiles ${r.used_by.profiles.join(', ')}` : null,
  ].filter(Boolean)
  return parts.length ? `Used by ${parts.join(' · ')}` : 'Not used by a project or profile'
}

/** Refresh the runtimes when an install or uninstall ends: the CLI may have moved. */
function useRefreshWhenDone(running: boolean | undefined) {
  const client = useQueryClient()
  const was = useRef(running)
  useEffect(() => {
    const ended = was.current && !running
    was.current = running
    if (!ended) return undefined
    const timer = setTimeout(() => {
      void client.invalidateQueries({ queryKey: keys.runtimes })
      void client.invalidateQueries({ queryKey: keys.accounts })
    }, 1000)
    return () => clearTimeout(timer)
  }, [running, client])
}

/**
 * One runtime: install state, version, path, who uses it, and why an install failed.
 * `children` replaces the "used by" line, for a CLI the daemon file does not define.
 */
export function RuntimeCard({ runtime: r, children }: { runtime: Runtime; children?: ReactNode }) {
  const initial = r.install ? { view: r.install, diagnosis: r.diagnosis } : null
  const result = useQuery(installQuery(r.name, initial)).data
  const install = useInstall(r.name)
  const uninstall = useUninstall(r.name)
  const running = result?.view.running ?? false
  useRefreshWhenDone(result?.view.running)
  const busy = install.isPending || uninstall.isPending || running

  const startInstall = () =>
    install.mutate('', { onError: (e) => toast.error('Could not start the install', errorText(e)) })
  const installButton = (props: ComponentProps<typeof Button>) => (
    <Button variant={r.installed ? 'outline' : 'primary'} disabled={busy} {...props}>
      <Download />
      {r.installed ? 'Update' : 'Install'}
    </Button>
  )

  return (
    <Card className="flex flex-col gap-4 p-5">
      <div className="flex flex-col gap-3 md:flex-row md:items-start md:justify-between">
        <div className="flex min-w-0 flex-col gap-1">
          <h2 className="flex flex-wrap items-center gap-2 text-subheading">
            {r.name}
            <Badge tone="muted">{r.provider}</Badge>
            <StatusBadge runtime={r} running={running} />
          </h2>
          <p className="text-body-sm break-words text-muted-foreground">
            {r.installed ? (
              <>
                {r.version ?? 'version unknown'} ·{' '}
                <code className="text-code">{r.path ?? r.command}</code>
              </>
            ) : (
              <>
                <code className="text-code">{r.command}</code> not found on the PATH the daemon uses
              </>
            )}
          </p>
          {children ?? <p className="text-label font-normal text-muted-foreground">{usedBy(r)}</p>}
        </div>
        <div className="flex flex-wrap gap-2">
          {r.install_command ? (
            r.install_notice ? (
              <Confirm
                title={`${r.installed ? 'Update' : 'Install'} ${r.name}?`}
                description={
                  <>
                    <Linkified text={r.install_notice} />
                    {'\n\n'}Runs <code className="text-code">{r.install_command}</code>.
                  </>
                }
                confirm="Run it"
                cancel="Not now"
                onConfirm={startInstall}
                trigger={installButton({})}
              />
            ) : (
              installButton({ onClick: startInstall })
            )
          ) : null}
          {r.installed && r.uninstall_command ? (
            <Confirm
              title={`Uninstall ${r.name}?`}
              description={
                <>
                  Runs <code className="text-code">{r.uninstall_command}</code> on the daemon host.
                  Accounts and their sign-ins are kept.
                </>
              }
              confirm="Uninstall"
              destructive
              onConfirm={() =>
                uninstall.mutate(undefined, {
                  onError: (e) => toast.error(`Could not uninstall ${r.name}`, errorText(e)),
                })
              }
              trigger={
                <Button variant="ghost" disabled={busy}>
                  <Trash2 />
                  Uninstall
                </Button>
              }
            />
          ) : null}
        </div>
      </div>
      {children ? null : <RuntimeArgs runtime={r} />}
      {!r.installed && r.install_notice ? (
        <p className="text-label font-normal text-muted-foreground">
          <Linkified text={r.install_notice} />
        </p>
      ) : null}
      {result ? (
        <Session
          title="Running"
          view={result.view}
          stopping={install.isPending}
          onStop={() => install.mutate('/cancel')}
        />
      ) : null}
      {result?.diagnosis ? (
        <Callout tone="warning" icon={TriangleAlert} title={diagnosisTitle(result.diagnosis)}>
          {result.diagnosis.summary} {result.diagnosis.hint}
        </Callout>
      ) : null}
    </Card>
  )
}
