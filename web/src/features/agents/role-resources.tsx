import { Link } from '@tanstack/react-router'
import { Unlink } from 'lucide-react'
import { useId, useState } from 'react'
import { Button } from '@/components/ui/button'
import {
  Command,
  CommandEmpty,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command'
import { Input } from '@/components/ui/input'
import type { Resource, ResourceKind } from '@/lib/api/types'
import { filterLinked, inPrompt, kindLabel, kindPlural, searchUnlinked } from '@/lib/agents'

/** Type to find a resource not linked yet; Enter or a click links it. */
function LinkSearch({
  kind,
  resources,
  linked,
  onLink,
}: {
  kind: ResourceKind
  resources: Resource[]
  linked: string[]
  onLink: (id: string) => void
}) {
  const id = useId()
  const [query, setQuery] = useState('')
  const results = searchUnlinked(resources, linked, query)
  const noun = kindLabel(kind).toLowerCase()
  const plural = kindPlural(kind).toLowerCase()
  return (
    <div className="flex max-w-xl flex-col gap-1.5">
      <span className="text-label" aria-hidden="true">
        Link {noun}
      </span>
      <Command
        shouldFilter={false}
        label={`Link ${noun}`}
        className="rounded-md border border-input bg-card"
      >
        <CommandInput
          className="h-9 text-body-sm"
          value={query}
          onValueChange={setQuery}
          placeholder={`Search ${plural} by name`}
          aria-describedby={`${id}-hint`}
        />
        {query.trim() ? (
          <CommandList aria-label={`${kindPlural(kind)} to link`}>
            <CommandEmpty>
              No unlinked {noun} matches “{query.trim()}”.{' '}
              <Link to="/agents/resources" search={{ kind }} className="text-primary underline">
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
                <span className="text-label font-normal text-muted-foreground">v{r.version}</span>
              </CommandItem>
            ))}
          </CommandList>
        ) : null}
      </Command>
      <p id={`${id}-hint`} className="text-label font-normal text-muted-foreground">
        Type part of a name, then pick a result. Linked {plural} are not offered again.
      </p>
    </div>
  )
}

/** The resources of one kind linked to a role: search to link one, a table to review or unlink. */
export function RoleResources({
  kind,
  resources,
  linked,
  onChange,
}: {
  kind: ResourceKind
  resources: Resource[]
  linked: string[]
  onChange: (ids: string[]) => void
}) {
  const [name, setName] = useState('')
  const ofKind = resources.filter((r) => r.kind === kind)
  const rows = filterLinked(ofKind, linked, { name })
  const total = ofKind.filter((r) => linked.includes(r.id)).length
  const filtered = Boolean(name.trim())
  const plural = kindPlural(kind).toLowerCase()
  const knowledge = kind === 'knowledge'
  return (
    <div className="flex flex-col gap-6">
      <LinkSearch
        kind={kind}
        resources={ofKind}
        linked={linked}
        onLink={(id) => onChange([...linked, id])}
      />
      <div className="overflow-hidden rounded-md border border-border">
        <div className="flex flex-wrap items-center gap-3 px-4 py-2.5">
          <Input
            className="w-64"
            value={name}
            placeholder={`Filter ${plural}`}
            aria-label={`Filter linked ${plural} by name`}
            onChange={(e) => setName(e.target.value)}
          />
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
                  <th scope="col" className="w-20 px-4 py-2 font-semibold">
                    Version
                  </th>
                  <th scope="col" className="w-44 px-4 py-2 font-semibold">
                    {knowledge ? 'Source' : 'Reaches the agent'}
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
                      {r.description ? (
                        <p className="text-label font-normal text-muted-foreground">
                          {r.description}
                        </p>
                      ) : null}
                    </td>
                    <td className="px-4 py-3 tabular-nums">v{r.version}</td>
                    <td className="px-4 py-3 break-all text-muted-foreground">
                      {knowledge
                        ? r.source || 'No source'
                        : inPrompt(r.kind)
                          ? 'In the prompt'
                          : 'Read when needed'}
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
              ? `No linked ${kindLabel(kind).toLowerCase()} matches “${name.trim()}”.`
              : `No ${plural} linked yet. Search above to link one.`}
          </p>
        )}
      </div>
    </div>
  )
}
