import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { BookOpen, FileText, Library, ListChecks, Plus, Sparkles } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { resourcesQuery } from '@/lib/api/queries'
import type { Resource, ResourceKind } from '@/lib/api/types'
import { RESOURCE_KINDS, kindLabel } from '@/lib/agents'
import { ResourceDialog } from './resource-dialog'

const ICONS = {
  skill: Sparkles,
  instructions: FileText,
  playbook: ListChecks,
  knowledge: BookOpen,
} as const

function Row({ resource: r }: { resource: Resource }) {
  const Icon = ICONS[r.kind]
  return (
    <li className="border-b border-border last:border-b-0">
      <Link
        to="/agents/resources/$id"
        params={{ id: r.id }}
        className="flex items-center gap-3 px-4 py-3 transition-colors hover:bg-secondary/50"
      >
        <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="text-control">{r.name}</span>
          <span className="truncate text-label font-normal text-muted-foreground">
            {r.description || r.source || 'No description'}
          </span>
        </span>
        <Badge tone="primary">{kindLabel(r.kind)}</Badge>
        <Badge tone="neutral">v{r.version}</Badge>
        <span className="hidden w-48 truncate text-right text-label font-normal text-muted-foreground md:block">
          {r.used_by.length ? r.used_by.join(', ') : 'Not used'}
        </span>
      </Link>
    </li>
  )
}

export function ResourcesPage({
  kind,
  onKind,
}: {
  kind?: ResourceKind
  onKind: (kind?: ResourceKind) => void
}) {
  const resources = useQuery(resourcesQuery(kind))
  const [open, setOpen] = useState(false)
  const label = kind ? RESOURCE_KINDS.find((k) => k.kind === kind)?.plural : 'resources'
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <fieldset className="flex flex-wrap gap-1">
          <legend className="sr-only">Kind</legend>
          <Button
            size="sm"
            variant={kind ? 'ghost' : 'secondary'}
            aria-pressed={!kind}
            onClick={() => onKind(undefined)}
          >
            All
          </Button>
          {RESOURCE_KINDS.map((k) => (
            <Button
              key={k.kind}
              size="sm"
              variant={kind === k.kind ? 'secondary' : 'ghost'}
              aria-pressed={kind === k.kind}
              onClick={() => onKind(k.kind)}
            >
              {k.plural}
            </Button>
          ))}
        </fieldset>
        <Button variant="primary" onClick={() => setOpen(true)}>
          <Plus />
          New resource
        </Button>
      </div>
      {resources.isPending ? (
        <Skeleton className="h-48" />
      ) : !resources.data ? (
        <ErrorState error={resources.error} retry={() => void resources.refetch()} />
      ) : resources.data.length ? (
        <Card className="overflow-hidden p-0">
          <ul>
            {resources.data.map((r) => (
              <Row key={r.id} resource={r} />
            ))}
          </ul>
        </Card>
      ) : (
        <Card>
          <EmptyState icon={Library} title={`No ${label?.toLowerCase()} yet`}>
            <Button size="sm" variant="outline" onClick={() => setOpen(true)}>
              <Plus />
              New resource
            </Button>
          </EmptyState>
        </Card>
      )}
      {open ? <ResourceDialog open onOpenChange={setOpen} kind={kind} /> : null}
    </div>
  )
}
