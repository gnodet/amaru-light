import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Plus, Search, SearchX, Users, X } from 'lucide-react'
import { useState } from 'react'
import { EmptyState, ErrorState } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { profilesQuery, rolesQuery } from '@/lib/api/queries'
import type { Profile, Role } from '@/lib/api/types'
import { RoleDialog } from './role-dialog'

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? '' : 's'}`
}

function RoleCard({ role, profiles }: { role: Role; profiles: Profile[] }) {
  const used = profiles.filter((p) => p.role === role.id).length
  // The card is one link to the role, stretched over the card from its
  // title, so that the profiles badge can be a link of its own, to the
  // Profiles tab: a link cannot hold another.
  return (
    <Card className="relative flex h-full flex-col gap-2 p-4 transition-colors hover:bg-secondary/50">
      <h2 className="flex flex-wrap items-center gap-2 text-control">
        <Link
          to="/agents/roles/$id"
          params={{ id: role.id }}
          className="after:absolute after:inset-0 after:rounded-lg focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-ring"
        >
          {role.name}
        </Link>
        {role.builtin ? <Badge tone="muted">Built-in</Badge> : null}
      </h2>
      <p className="flex-1 text-body-sm text-muted-foreground">
        {role.description || 'No description yet.'}
      </p>
      <div className="flex flex-wrap gap-2">
        <Badge tone="neutral">{plural(role.resources.length, 'resource')}</Badge>
        <Link
          to="/agents/roles/$id"
          params={{ id: role.id }}
          search={{ tab: 'profiles' }}
          aria-label={`${plural(used, 'profile')} of ${role.name}`}
          className="relative inline-flex rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          <Badge tone={used ? 'primary' : 'neutral'} className="transition-colors hover:underline">
            {plural(used, 'profile')}
          </Badge>
        </Link>
      </div>
    </Card>
  )
}

export function RolesPage() {
  const roles = useQuery(rolesQuery)
  const profiles = useQuery(profilesQuery)
  const [query, setQuery] = useState('')
  const [open, setOpen] = useState(false)
  if (roles.isPending) {
    return (
      <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
        {Array.from({ length: 6 }, (_, i) => (
          <Skeleton key={i} className="h-32" />
        ))}
      </div>
    )
  }
  if (!roles.data) return <ErrorState error={roles.error} retry={() => void roles.refetch()} />
  const list = roles.data.filter((r) => r.name.toLowerCase().includes(query.trim().toLowerCase()))
  const custom = roles.data.filter((r) => !r.builtin).length
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center">
        <div className="relative sm:w-80">
          <Search
            className="absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search roles"
            aria-label="Search roles"
            className="pl-8"
          />
        </div>
        <p className="flex-1 text-label font-normal text-muted-foreground">
          {roles.data.length - custom} built-in · {custom} custom ·{' '}
          {plural(profiles.data?.length ?? 0, 'profile')}
        </p>
        <Button variant="primary" onClick={() => setOpen(true)}>
          <Plus />
          New role
        </Button>
      </div>
      {list.length ? (
        <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          {list.map((r) => (
            <RoleCard key={r.id} role={r} profiles={profiles.data ?? []} />
          ))}
        </div>
      ) : (
        <Card>
          {query.trim() ? (
            <EmptyState icon={SearchX} title={`No role matches “${query.trim()}”`}>
              <p>Try another word, or clear the search to see all roles.</p>
              <Button variant="outline" onClick={() => setQuery('')}>
                <X />
                Clear search
              </Button>
            </EmptyState>
          ) : (
            <EmptyState icon={Users} title="No roles yet">
              <p>A role says what an agent is responsible for. Create one to get started.</p>
              <Button variant="primary" onClick={() => setOpen(true)}>
                <Plus />
                New role
              </Button>
            </EmptyState>
          )}
        </Card>
      )}
      <RoleDialog open={open} onOpenChange={setOpen} roles={roles.data} />
    </div>
  )
}
