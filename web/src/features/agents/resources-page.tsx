import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { BookOpen, FileText, Library, ListChecks, Plus, Search, Sparkles } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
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
  query,
  onKind,
  onQuery,
}: {
  kind?: ResourceKind
  query: string
  onKind: (kind?: ResourceKind) => void
  onQuery: (query: string) => void
}) {
  const resources = useQuery(resourcesQuery(kind))
  const needle = query.trim().toLowerCase()
  const shown = resources.data?.filter(
    (r) =>
      !needle ||
      r.name.toLowerCase().includes(needle) ||
      r.description.toLowerCase().includes(needle),
  )
  const [open, setOpen] = useState(false)
  const label = kind ? RESOURCE_KINDS.find((k) => k.kind === kind)?.plural : 'resources'
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="flex flex-wrap items-center gap-3">
          <div className="relative w-64">
            <Search
              className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              type="search"
              className="pl-9"
              value={query}
              placeholder="Search by name"
              aria-label="Search resources by name or description"
              onChange={(e) => onQuery(e.target.value)}
            />
          </div>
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
        </div>
        <Button variant="primary" onClick={() => setOpen(true)}>
          <Plus />
          New resource
        </Button>
      </div>
      {resources.isPending ? (
        <Skeleton className="h-48" />
      ) : !resources.data ? (
        <ErrorState error={resources.error} retry={() => void resources.refetch()} />
      ) : shown?.length ? (
        <Card className="overflow-hidden p-0">
          <ul>
            {shown.map((r) => (
              <Row key={r.id} resource={r} />
            ))}
          </ul>
        </Card>
      ) : (
        <Card>
          <EmptyState
            icon={Library}
            title={
              needle
                ? `No ${label?.toLowerCase()} match “${query.trim()}”`
                : `No ${label?.toLowerCase()} yet`
            }
          >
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
