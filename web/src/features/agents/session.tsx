import { LoaderCircle, Square } from 'lucide-react'
import type { ReactNode } from 'react'
import { StreamOutput } from '@/components/app/stream-output'
import { Button } from '@/components/ui/button'
import type { LoginView } from '@/lib/api/types'
import { relative } from '@/lib/format'

/** A command the daemon runs, with its output as it comes. */
export function Session({
  title,
  view,
  onStop,
  stopping,
  children,
}: {
  title: string
  view: LoginView
  onStop: () => void
  stopping: boolean
  children?: ReactNode
}) {
  return (
    <div className="flex flex-col gap-2 rounded-md border border-border bg-muted/40 p-3">
      <div className="flex items-center justify-between gap-2 text-label">
        <span className="flex items-center gap-2">
          {view.running ? (
            <LoaderCircle className="size-3.5 animate-spin text-info" aria-hidden="true" />
          ) : null}
          <strong className="text-control">
            {view.running ? title : `${title}: ${view.exit ?? 'ended'}`}
          </strong>
          <span className="text-muted-foreground">· started {relative(view.started_at)}</span>
        </span>
        {view.running ? (
          <Button size="sm" variant="destructive" onClick={onStop} disabled={stopping}>
            <Square />
            Stop
          </Button>
        ) : null}
      </div>
      <StreamOutput text={view.output || (view.running ? '' : '(no output)')} />
      {children}
    </div>
  )
}
