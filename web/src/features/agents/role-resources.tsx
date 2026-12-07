import { Link } from '@tanstack/react-router'
import { Unlink } from 'lucide-react'
import { useId, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Command,
  CommandEmpty,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import type { Resource, ResourceKind } from '@/lib/api/types'
import {
  RESOURCE_KINDS,
  filterLinked,
  inPrompt,
  isResourceKind,
  kindLabel,
  searchUnlinked,
} from '@/lib/agents'

const ALL = 'all'

/** Type to find a resource not linked yet; Enter or a click links it. */
function LinkSearch({
  resources,
  linked,
  onLink,
}: {
  resources: Resource[]
  linked: string[]
  onLink: (id: string) => void
}) {
  const id = useId()
  const [query, setQuery] = useState('')
  const results = searchUnlinked(resources, linked, query)
  return (
    <div className="flex max-w-xl flex-col gap-1.5">
      <span className="text-label" aria-hidden="true">
        Link a resource
      </span>
      <Command
        shouldFilter={false}
        label="Link a resource"
        className="rounded-md border border-input bg-card"
      >
        <CommandInput
          className="h-9 text-body-sm"
          value={query}
          onValueChange={setQuery}
          placeholder="Search skills, playbooks, instructions and knowledge by name"
          aria-describedby={`${id}-hint`}
        />
        {query.trim() ? (
          <CommandList aria-label="Resources to link">
            <CommandEmpty>
              No unlinked resource matches “{query.trim()}”.{' '}
              <Link to="/agents/resources" className="text-primary underline">
                Create one
              </Link>
            </CommandEmpty>
            {results.map((r) => (
              <CommandItem
                key={r.id}
                value={r.id}
                onSelect={() => {
                  onLink(r.id)
                  setQuery('')
                }}
              >
                <span className="min-w-0 flex-1 truncate">{r.name}</span>
                <Badge tone="neutral">{kindLabel(r.kind)}</Badge>
                <span className="text-label font-normal text-muted-foreground">v{r.version}</span>
              </CommandItem>
            ))}
          </CommandList>
        ) : null}
      </Command>
      <p id={`${id}-hint`} className="text-label font-normal text-muted-foreground">
        Type part of a name, then pick a result. Linked resources are not offered again.
      </p>
    </div>
  )
}

/** The resources linked to a role: search to link one, a filtered table to review or unlink. */
export function RoleResources({
  resources,
  linked,
  onChange,
}: {
  resources: Resource[]
  linked: string[]
  onChange: (ids: string[]) => void
}) {
  const [name, setName] = useState('')
  const [kind, setKind] = useState<ResourceKind | undefined>()
  const rows = filterLinked(resources, linked, { name, kind })
  const total = resources.filter((r) => linked.includes(r.id)).length
  const filtered = Boolean(name.trim() || kind)
  return (
    <div className="flex flex-col gap-6">
      <LinkSearch
        resources={resources}
        linked={linked}
        onLink={(id) => onChange([...linked, id])}
      />
      <div className="overflow-hidden rounded-md border border-border">
        <div className="flex flex-wrap items-center gap-3 px-4 py-2.5">
          <Input
            className="w-64"
            value={name}
            placeholder="Filter by name"
            aria-label="Filter linked resources by name"
            onChange={(e) => setName(e.target.value)}
          />
          <Select
            value={kind ?? ALL}
            onValueChange={(v) => setKind(isResourceKind(v) ? v : undefined)}
          >
            <SelectTrigger className="w-48" aria-label="Filter linked resources by kind">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={ALL}>All kinds</SelectItem>
              {RESOURCE_KINDS.map((k) => (
                <SelectItem key={k.kind} value={k.kind}>
                  {k.plural}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p className="text-label font-normal text-muted-foreground" aria-live="polite">
            {filtered ? `${rows.length} of ${total} linked` : `${total} linked`}
          </p>
        </div>
        {rows.length ? (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-body-sm">
              <thead className="bg-secondary text-label text-muted-foreground">
                <tr>
                  <th scope="col" className="px-4 py-2 font-semibold">
                    Name
                  </th>
                  <th scope="col" className="w-44 px-4 py-2 font-semibold">
                    Kind
                  </th>
                  <th scope="col" className="w-20 px-4 py-2 font-semibold">
                    Version
                  </th>
                  <th scope="col" className="w-44 px-4 py-2 font-semibold">
                    Reaches the agent
                  </th>
                  <th scope="col" className="w-28 px-4 py-2">
                    <span className="sr-only">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {rows.map((r) => (
                  <tr key={r.id} className="border-t border-border">
                    <td className="px-4 py-3">
                      <Link
                        to="/agents/resources/$id"
                        params={{ id: r.id }}
                        className="text-control hover:underline"
                      >
                        {r.name}
                      </Link>
                      {r.description || r.source ? (
                        <p className="text-label font-normal text-muted-foreground">
                          {r.description || r.source}
                        </p>
                      ) : null}
                    </td>
                    <td className="px-4 py-3">
                      <Badge tone="primary">{kindLabel(r.kind)}</Badge>
                    </td>
                    <td className="px-4 py-3 tabular-nums">v{r.version}</td>
                    <td className="px-4 py-3 text-muted-foreground">
                      {inPrompt(r.kind) ? 'In the prompt' : 'Read when needed'}
                    </td>
                    <td className="px-4 py-3 text-right">
                      <Button
                        size="sm"
                        variant="ghost"
                        aria-label={`Unlink ${r.name}`}
                        onClick={() => onChange(linked.filter((id) => id !== r.id))}
                      >
                        <Unlink />
                        Unlink
                      </Button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="border-t border-border px-4 py-6 text-center text-body-sm text-muted-foreground">
            {filtered
              ? 'No linked resource matches the filters.'
              : 'No resources linked yet. Search above to link one.'}
          </p>
        )}
      </div>
    </div>
  )
}
