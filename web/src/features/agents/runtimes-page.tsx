import { useQuery } from '@tanstack/react-query'
import { Copy, RefreshCw, Terminal } from 'lucide-react'
import { EmptyState, ErrorState, errorText } from '@/components/app/page'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { runtimesQuery } from '@/lib/api/queries'
import type { AvailableRuntime } from '@/lib/api/types'
import { RuntimeCard } from './runtime-card'

function Available({ runtime: r }: { runtime: AvailableRuntime }) {
  const copy = () =>
    void navigator.clipboard
      .writeText(r.snippet)
      .then(() => toast.success('Copied the snippet'))
      .catch(() => toast.error('Could not copy', 'Select the text and copy it instead.'))
  return (
    <Card className="flex flex-col gap-2 p-5">
      <h2 className="text-control">
        {r.command} <span className="text-muted-foreground">· {r.provider}</span>
      </h2>
      <p className="text-body-sm text-muted-foreground">
        {r.path ? `Found at ${r.path}, but` : 'Not found on the PATH, and'} not defined in the
        daemon file. Add it and restart <code className="text-code">amaru serve</code> to use it.
      </p>
      <pre className="rounded-md border border-border bg-canvas p-3 text-code">{r.snippet}</pre>
      <div>
        <Button size="sm" variant="outline" onClick={copy}>
          <Copy />
          Copy snippet
        </Button>
      </div>
    </Card>
  )
}

export function RuntimesPage() {
  const runtimes = useQuery(runtimesQuery)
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
      <div className="flex justify-end">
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
        configured.map((r) => <RuntimeCard key={r.name} runtime={r} />)
      ) : (
        <Card>
          <EmptyState icon={Terminal} title="The daemon file defines no runtime" />
        </Card>
      )}
      {available.length ? (
        <section className="flex flex-col gap-3" aria-labelledby="available-runtimes">
          <h2 id="available-runtimes" className="text-control text-muted-foreground">
            Not in the daemon file
          </h2>
          {available.map((r) => (
            <Available key={r.driver} runtime={r} />
          ))}
        </section>
      ) : null}
    </div>
  )
}
