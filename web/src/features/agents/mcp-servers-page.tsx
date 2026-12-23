import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  BookMarked,
  ExternalLink,
  Globe,
  Plug,
  Plus,
  Search,
  ShieldCheck,
  Terminal,
} from 'lucide-react'
import { useState } from 'react'
import { Callout, EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { infoQuery, mcpServersQuery } from '@/lib/api/queries'
import type { McpServer } from '@/lib/api/types'
import { MCP_CATALOG_URL, address, gatewayStatus, serverStatus, wanakuUiUrl } from '@/lib/mcp'
import { McpCatalogDialog } from './mcp-catalog-dialog'
import { McpServerDialog } from './mcp-server-dialog'

function Row({ server: s }: { server: McpServer }) {
  const Icon = s.transport === 'http' ? Globe : Terminal
  const status = serverStatus(s)
  const gateway = gatewayStatus(s)
  return (
    <li className="border-b border-border last:border-b-0">
      <Link
        to="/agents/mcp/$id"
        params={{ id: s.id }}
        className="flex items-center gap-3 px-4 py-3 transition-colors hover:bg-secondary/50"
      >
        <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="text-control">{s.name}</span>
          <span className="truncate font-mono text-label font-normal text-muted-foreground">
            {address(s)}
          </span>
        </span>
        <Badge tone="muted">{s.transport === 'http' ? 'HTTP' : 'stdio'}</Badge>
        <Badge tone={s.catalog ? 'primary' : 'neutral'}>{s.catalog ? 'Catalog' : 'Custom'}</Badge>
        <Badge tone={status.tone}>{status.label}</Badge>
        {gateway ? <Badge tone={gateway.tone}>{gateway.label}</Badge> : null}
        <span className="hidden w-48 truncate text-right text-label font-normal text-muted-foreground md:block">
          {s.used_by.length ? s.used_by.join(', ') : 'Not used'}
        </span>
      </Link>
    </li>
  )
}

/** Agents → MCP servers: the shared servers roles and profiles link. */
export function McpServersPage({
  query,
  onQuery,
}: {
  query: string
  onQuery: (query: string) => void
}) {
  const servers = useQuery(mcpServersQuery)
  const wanaku = useQuery(infoQuery).data?.wanaku
  const [dialog, setDialog] = useState<'catalog' | 'custom' | null>(null)
  const needle = query.trim().toLowerCase()
  const shown = servers.data?.filter(
    (s) =>
      !needle ||
      s.name.toLowerCase().includes(needle) ||
      s.description.toLowerCase().includes(needle) ||
      address(s).toLowerCase().includes(needle),
  )
  const actions = (size?: 'sm') => (
    <>
      <Button size={size} variant="outline" onClick={() => setDialog('catalog')}>
        <BookMarked />
        Add from catalog
      </Button>
      <Button
        size={size}
        variant={size ? 'outline' : 'primary'}
        onClick={() => setDialog('custom')}
      >
        <Plus />
        Add server
      </Button>
    </>
  )
  return (
    <div className="flex flex-col gap-4">
      {wanaku ? (
        <Callout icon={ShieldCheck} title="Agents reach these servers through Wanaku">
          Every agent gets every enabled HTTP server, whatever its role, and Wanaku records each
          call. Stdio servers reach no agent while Wanaku is on.{' '}
          <a href={wanakuUiUrl(wanaku)} target="_blank" rel="noreferrer" className="underline">
            Open the Wanaku Admin UI
          </a>
        </Callout>
      ) : null}
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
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
            aria-label="Search MCP servers by name, description or address"
            onChange={(e) => onQuery(e.target.value)}
          />
        </div>
        <div className="flex flex-wrap gap-2">
          <Button variant="ghost" asChild>
            <a href={MCP_CATALOG_URL} target="_blank" rel="noreferrer">
              <ExternalLink />
              mcpcatalog.dev
            </a>
          </Button>
          {actions()}
        </div>
      </div>
      {servers.isPending ? (
        <Skeleton className="h-48" />
      ) : !servers.data ? (
        <ErrorState error={servers.error} retry={() => void servers.refetch()} />
      ) : shown?.length ? (
        <Card className="overflow-hidden p-0">
          <ul>
            {shown.map((s) => (
              <Row key={s.id} server={s} />
            ))}
          </ul>
        </Card>
      ) : (
        <Card>
          <EmptyState
            icon={Plug}
            title={needle ? `No MCP server matches “${query.trim()}”` : 'No MCP servers yet'}
          >
            {needle ? null : (
              <p className="max-w-md text-body-sm">
                Add one from the catalog, or paste an install line from mcpcatalog.dev. Then link it
                to roles.
              </p>
            )}
            {needle ? (
              <Button size="sm" variant="outline" onClick={() => onQuery('')}>
                Clear search
              </Button>
            ) : (
              <div className="flex gap-2">{actions('sm')}</div>
            )}
          </EmptyState>
        </Card>
      )}
      {dialog === 'catalog' ? (
        <McpCatalogDialog
          open
          onOpenChange={(o) => setDialog(o ? 'catalog' : null)}
          onCustom={() => setDialog('custom')}
        />
      ) : null}
      {dialog === 'custom' ? (
        <McpServerDialog open onOpenChange={(o) => setDialog(o ? 'custom' : null)} />
      ) : null}
    </div>
  )
}
