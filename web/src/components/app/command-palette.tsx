import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { FolderGit2, MessagesSquare, Plus } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Dialog as DialogPrimitive } from 'radix-ui'
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command'
import { overlayClass } from '@/components/ui/dialog'
import { infoQuery, ticketPageQuery } from '@/lib/api/queries'
import { plainTitle } from '@/lib/format'
import { useTheme } from '@/lib/theme'
import { IssueTitle } from './issue-title'
import { NAV } from './nav'
import { useShell } from './shell-context'
import { StateBadge } from './state-badge'
import { badgeLabel, isHeld } from '@/lib/tickets'
import { THEMES } from './theme-toggle'

/** Ctrl/Cmd+K: go to a page or a ticket, claim an issue, change the theme. */
export function CommandPalette({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const navigate = useNavigate()
  const { openClaim, openDiscussion } = useShell()
  const { setChoice } = useTheme()
  const [search, setSearch] = useState('')
  const [asked, setAsked] = useState('')
  // The daemon searches every ticket; ask it once typing pauses.
  useEffect(() => {
    const timer = setTimeout(() => setAsked(search.trim()), 200)
    return () => clearTimeout(timer)
  }, [search])
  const params = new URLSearchParams({ page: '1', per_page: '8' })
  if (asked) params.set('q', asked)
  const { data: found } = useQuery({ ...ticketPageQuery(params.toString()), enabled: open })
  const tickets = found?.tickets
  const { data: info } = useQuery({ ...infoQuery, enabled: open })

  const run = (action: () => void) => {
    onOpenChange(false)
    action()
  }

  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className={overlayClass} />
        <DialogPrimitive.Content
          className="fixed top-[12vh] left-1/2 z-50 w-[calc(100%-2rem)] max-w-xl -translate-x-1/2 overflow-hidden rounded-xl border border-border bg-popover shadow-lg data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-[0.98]"
          aria-describedby={undefined}
        >
          <DialogPrimitive.Title className="sr-only">Command palette</DialogPrimitive.Title>
          <Command loop>
            <CommandInput
              placeholder="Type a ticket, page or action…"
              value={search}
              onValueChange={setSearch}
            />
            <CommandList>
              <CommandEmpty>Nothing matches.</CommandEmpty>
              <CommandGroup heading="Actions">
                <CommandItem value="claim work issue pr adopt" onSelect={() => run(openClaim)}>
                  <Plus />
                  Claim work…
                </CommandItem>
                <CommandItem value="new discussion chat topic" onSelect={() => run(openDiscussion)}>
                  <MessagesSquare />
                  New discussion…
                </CommandItem>
              </CommandGroup>
              <CommandGroup heading="Pages">
                {NAV.map((item) => {
                  const Icon = item.icon
                  const go = () => void navigate({ to: item.to })
                  return (
                    <CommandItem
                      key={item.label}
                      value={`page ${item.label}`}
                      keywords={[item.description]}
                      onSelect={() => run(go)}
                    >
                      <Icon />
                      {item.label}
                      <span className="ml-auto truncate text-label text-muted-foreground">
                        {item.description}
                      </span>
                    </CommandItem>
                  )
                })}
              </CommandGroup>
              {info?.projects.length ? (
                <CommandGroup heading="Projects">
                  {info.projects.map((p) => {
                    const [owner = '', name = ''] = p.repo.split('/')
                    return (
                      <CommandItem
                        key={p.repo}
                        value={`project ${p.repo}`}
                        onSelect={() =>
                          run(
                            () =>
                              void navigate({
                                to: '/projects/$owner/$name',
                                params: { owner, name },
                              }),
                          )
                        }
                      >
                        <FolderGit2 />
                        <span className="font-mono">{p.repo}</span>
                      </CommandItem>
                    )
                  })}
                </CommandGroup>
              ) : null}
              {tickets?.length ? (
                <CommandGroup heading={asked ? 'Tickets found' : 'Recent tickets'}>
                  {tickets.map((t) => (
                    <CommandItem
                      key={t.id}
                      value={`ticket ${t.id} ${t.reference} ${plainTitle(t.title)}`}
                      keywords={[asked, t.branch ?? '', t.reason ?? '', t.agent ?? '', t.state]}
                      onSelect={() =>
                        run(() => void navigate({ to: '/tickets/$id', params: { id: t.id } }))
                      }
                    >
                      <span className="w-10 shrink-0 font-mono text-label text-muted-foreground">
                        {t.id}
                      </span>
                      <span className="min-w-0 flex-1 truncate">
                        <IssueTitle title={t.title || t.reference} />
                      </span>
                      <StateBadge state={t.state} waits={isHeld(t)} label={badgeLabel(t)} />
                    </CommandItem>
                  ))}
                </CommandGroup>
              ) : null}
              <CommandGroup heading="Theme">
                {THEMES.map(({ value, label, icon: Icon }) => (
                  <CommandItem
                    key={value}
                    value={`theme ${label}`}
                    onSelect={() => run(() => setChoice(value))}
                  >
                    <Icon />
                    {label} theme
                  </CommandItem>
                ))}
              </CommandGroup>
            </CommandList>
          </Command>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
