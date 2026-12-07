import { useQuery } from '@tanstack/react-query'
import { Copy, Lock, Plus, RefreshCw, Terminal, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { EmptyState, ErrorState, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { runtimesQuery } from '@/lib/api/queries'
import { RuntimeDialog } from '@/features/setup/dialogs'
import { useDeleteRuntime, useSaveRuntime } from '@/lib/api/config-queries'
import type { AvailableRuntime, Runtime } from '@/lib/api/types'
import { UNATTENDED } from '@/lib/setup'
import { RuntimeCard } from './runtime-card'

function Available({ runtime: r }: { runtime: AvailableRuntime }) {
  const add = useSaveRuntime()
  const copy = () =>
    void navigator.clipboard
      .writeText(r.snippet)
      .then(() => toast.success('Copied the snippet'))
      .catch(() => toast.error('Could not copy', 'Select the text and copy it instead.'))
  return (
    <RuntimeCard runtime={r}>
      <p className="text-label font-normal text-muted-foreground">
        Not a runtime yet. Add it here to run agents on it at once, or put the snippet in the daemon
        file.
      </p>
      <pre className="rounded-md border border-border bg-canvas p-3 text-code">{r.snippet}</pre>
      <div className="flex flex-wrap gap-2">
        <Button
          size="sm"
          variant="primary"
          disabled={add.isPending}
          onClick={() =>
            add.mutate(
              { name: r.name, driver: r.driver, args: UNATTENDED[r.driver] },
              {
                onSuccess: () => toast.success(`Added ${r.name}`),
                onError: (e) => toast.error(`Could not add ${r.name}`, errorText(e)),
              },
            )
          }
        >
          <Plus />
          Add runtime
        </Button>
        <Button size="sm" variant="outline" onClick={copy}>
          <Copy />
          Copy snippet
        </Button>
      </div>
    </RuntimeCard>
  )
}

function usedBy(r: Runtime): string[] {
  return [...r.used_by.projects, ...r.used_by.profiles.map((p) => `profile ${p}`)]
}

/** Who owns a runtime, and the delete of one set on the web page. */
function Owner({ runtime: r }: { runtime: Runtime }) {
  const remove = useDeleteRuntime(r.name)
  if (r.source === 'file') {
    return (
      <Badge tone="muted" title="Defined in the daemon file; change it there.">
        <Lock aria-hidden="true" />
        daemon file
      </Badge>
    )
  }
  const users = usedBy(r)
  return (
    <span className="flex items-center gap-2">
      <Badge tone="info">web page</Badge>
      <Confirm
        title={`Delete ${r.name}?`}
        description={
          users.length
            ? `It is used by ${users.join(', ')}; the daemon refuses until they use another.`
            : 'Projects and profiles can no longer choose it. The CLI stays installed.'
        }
        confirm="Delete"
        destructive
        onConfirm={() =>
          remove.mutate(undefined, {
            onSuccess: () => toast.success(`Deleted ${r.name}`),
            onError: (e) => toast.error(`Could not delete ${r.name}`, errorText(e)),
          })
        }
        trigger={
          <Button size="sm" variant="ghost" disabled={remove.isPending}>
            <Trash2 />
            Delete runtime
          </Button>
        }
      />
    </span>
  )
}

export function RuntimesPage() {
  const runtimes = useQuery(runtimesQuery)
  const [adding, setAdding] = useState(false)
  if (runtimes.isPending) {
    return (
      <div className="flex flex-col gap-4">
        <Skeleton className="h-36" />
        <Skeleton className="h-36" />
      </div>
    )
  }
  if (!runtimes.data) {
    return <ErrorState error={runtimes.error} retry={() => void runtimes.refetch()} />
  }
  const { configured, available } = runtimes.data
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="primary" onClick={() => setAdding(true)}>
          <Plus />
          Add runtime
        </Button>
        {adding ? <RuntimeDialog open onOpenChange={setAdding} /> : null}
        <Button
          variant="outline"
          disabled={runtimes.isFetching}
          onClick={() =>
            void runtimes
              .refetch()
              .then((r) => (r.error ? toast.error('Could not check', errorText(r.error)) : null))
          }
        >
          <RefreshCw className={runtimes.isFetching ? 'animate-spin' : undefined} />
          Check again
        </Button>
      </div>
      {configured.length ? (
        configured.map((r) => (
          <div key={r.name} className="flex flex-col gap-1">
            <Owner runtime={r} />
            <RuntimeCard runtime={r} />
          </div>
        ))
      ) : (
        <Card>
          <EmptyState icon={Terminal} title="No runtime yet" />
        </Card>
      )}
      {available.length ? (
        <section className="flex flex-col gap-3" aria-labelledby="available-runtimes">
          <h2 id="available-runtimes" className="text-control text-muted-foreground">
            Known CLIs
          </h2>
          {available.map((r) => (
            <Available key={r.name} runtime={r} />
          ))}
        </section>
      ) : null}
    </div>
  )
}
