import { useQuery } from '@tanstack/react-query'
import { Link, useRouterState } from '@tanstack/react-router'
import { ExternalLink, Menu, MessagesSquare, Plus, Search, Timer } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { Button } from '@/components/ui/button'
import { Kbd } from '@/components/ui/kbd'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import { Tooltip } from '@/components/ui/tooltip'
import { ClaimDialog } from '@/features/tickets/claim-dialog'
import { StartDiscussionDialog } from '@/features/tickets/discussion-dialog'
import { spanLabel } from '@/lib/settings'
import { infoQuery, ticketCountsQuery } from '@/lib/api/queries'
import { countsToGroups } from '@/lib/tickets'
import { cn } from '@/lib/utils'
import { CommandPalette } from './command-palette'
import { ConnectionIndicator } from './connection'
import { isLink, navItems } from './nav'
import { ShellContext } from './shell-context'
import { ThemeToggle } from './theme-toggle'

function Brand() {
  return (
    <Link to="/" className="flex items-center gap-2.5 rounded-md px-2 py-1.5">
      <img src="/amaru-light-logo.png" alt="" className="size-8" width={32} height={32} />
      <span className="flex flex-col leading-tight">
        <span className="text-control">Amaru Light</span>
        <span className="text-caption text-muted-foreground">Issues to pull requests</span>
      </span>
    </Link>
  )
}

const navClass =
  'group flex items-center gap-3 rounded-md px-3 py-2 text-control text-sidebar-foreground/80 transition-colors duration-(--duration-fast) hover:bg-sidebar-accent hover:text-sidebar-accent-foreground data-[status=active]:bg-sidebar-accent data-[status=active]:text-sidebar-primary'

function NavLinks({ onNavigate, foot = false }: { onNavigate?: () => void; foot?: boolean }) {
  const { data: counts } = useQuery(ticketCountsQuery())
  const { data: info } = useQuery(infoQuery)
  const blocked = counts ? countsToGroups(counts.by_state, info?.states).blocked : 0
  const waiting = info?.projects.some((p) => p.waiting_for_sign_in.length) ?? false
  const marks: Partial<Record<string, ReactNode>> = {
    '/': blocked ? (
      <span
        className="ml-auto rounded-sm bg-warning/15 px-1.5 text-label text-warning"
        title={`${blocked} blocked`}
      >
        {blocked}
      </span>
    ) : null,
    '/agents': waiting ? (
      <span
        className="ml-auto size-2 rounded-full bg-destructive"
        title="An agent is not signed in"
      />
    ) : null,
  }
  return (
    <nav aria-label={foot ? 'Settings' : 'Main'} className="flex flex-col gap-0.5">
      {navItems(info?.wanaku)
        .filter((n) => Boolean(n.foot) === foot)
        .map((item) => {
          const Icon = item.icon
          if (isLink(item)) {
            return (
              <a
                key={item.href}
                href={item.href}
                target="_blank"
                rel="noreferrer"
                title={item.description}
                onClick={onNavigate}
                className={navClass}
              >
                <Icon className="size-4 shrink-0" aria-hidden="true" />
                {item.label}
                <ExternalLink className="ml-auto size-3.5 shrink-0 opacity-60" aria-hidden="true" />
                <span className="sr-only">(opens in a new tab)</span>
              </a>
            )
          }
          return (
            <Link
              key={item.to}
              to={item.to}
              onClick={onNavigate}
              activeOptions={{ exact: item.to === '/', includeSearch: false }}
              className={navClass}
            >
              <Icon className="size-4 shrink-0" aria-hidden="true" />
              {item.label}
              {marks[item.to]}
            </Link>
          )
        })}
    </nav>
  )
}

/** The GitHub mark: Lucide no longer ships brand icons. */
export function GitHubMark({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true" className={className}>
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8" />
    </svg>
  )
}

export const REPO_URL = 'https://github.com/amaru-oss/amaru-light'

function DaemonFooter() {
  const { data: info } = useQuery(infoQuery)
  if (!info) return null
  const poll = `Polls every ${spanLabel(info.daemon.poll_interval)} · up to ${info.max_parallel} ${
    info.max_parallel === 1 ? 'ticket' : 'tickets'
  } at once`
  return (
    <div className="flex items-center gap-1 pl-3 text-caption text-muted-foreground">
      <span className="min-w-0 flex-1 truncate">Amaru Light {info.version}</span>
      <Tooltip content={poll}>
        <Button variant="ghost" size="icon-sm" aria-label={poll}>
          <Timer />
        </Button>
      </Tooltip>
      <Tooltip content="Amaru Light on GitHub">
        <Button variant="ghost" size="icon-sm" asChild>
          <a href={REPO_URL} target="_blank" rel="noreferrer" aria-label="Amaru Light on GitHub">
            <GitHubMark className="size-4" />
          </a>
        </Button>
      </Tooltip>
    </div>
  )
}

function Sidebar({ className, onNavigate }: { className?: string; onNavigate?: () => void }) {
  return (
    <div className={cn('flex h-full flex-col gap-6 px-3 py-4', className)}>
      <Brand />
      <NavLinks onNavigate={onNavigate} />
      <div className="mt-auto flex flex-col gap-2 border-t border-sidebar-border pt-2">
        <NavLinks onNavigate={onNavigate} foot />
        <DaemonFooter />
      </div>
    </div>
  )
}

/** Sidebar, top bar and page area, with the palette and the claim dialog. */
export function AppShell({ children }: { children: ReactNode }) {
  const [palette, setPalette] = useState(false)
  const [claim, setClaim] = useState(false)
  const [discuss, setDiscuss] = useState(false)

  // The navigation sheet belongs to the page it was opened on: any change
  // of page closes it.
  const href = useRouterState({ select: (s) => s.location.href })
  const [menuOn, setMenuOn] = useState<string | null>(null)
  const menu = menuOn === href
  const setMenu = (open: boolean) => setMenuOn(open ? href : null)

  const openPalette = useCallback(() => setPalette(true), [])
  const openClaim = useCallback(() => setClaim(true), [])
  const openDiscussion = useCallback(() => setDiscuss(true), [])
  const actions = useMemo(
    () => ({ openPalette, openClaim, openDiscussion }),
    [openPalette, openClaim, openDiscussion],
  )

  useEffect(() => {
    const keys = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setPalette((open) => !open)
      }
    }
    window.addEventListener('keydown', keys)
    return () => window.removeEventListener('keydown', keys)
  }, [])

  return (
    <ShellContext value={actions}>
      <a
        href="#main"
        className="sr-only z-50 rounded-md bg-primary px-3 py-2 text-primary-foreground focus:not-sr-only focus:fixed focus:top-2 focus:left-2"
        onClick={(e) => {
          e.preventDefault()
          document.getElementById('main')?.focus()
        }}
      >
        Skip to content
      </a>
      <div className="flex min-h-dvh">
        <aside className="sticky top-0 hidden h-dvh w-64 shrink-0 border-r border-sidebar-border bg-sidebar lg:block">
          <Sidebar />
        </aside>
        <Sheet open={menu} onOpenChange={setMenu}>
          <SheetContent>
            <SheetTitle className="sr-only">Navigation</SheetTitle>
            <SheetDescription className="sr-only">Pages of Amaru Light</SheetDescription>
            <Sidebar onNavigate={() => setMenu(false)} />
          </SheetContent>
        </Sheet>
        <div className="flex min-w-0 flex-1 flex-col">
          <header className="sticky top-0 z-30 flex h-14 items-center gap-2 border-b border-border bg-background/85 px-(--layout-gutter) backdrop-blur supports-[backdrop-filter]:bg-background/70">
            <Button
              variant="ghost"
              size="icon"
              className="lg:hidden"
              aria-label="Open navigation"
              onClick={() => setMenu(true)}
            >
              <Menu />
            </Button>
            <Link to="/" className="flex items-center gap-2 lg:hidden" aria-label="Amaru Light">
              <img src="/amaru-light-logo.png" alt="" className="size-7" width={28} height={28} />
            </Link>
            <Button
              variant="outline"
              onClick={openPalette}
              className="min-w-0 flex-1 justify-start px-3 text-body-sm font-normal text-muted-foreground sm:max-w-sm"
            >
              <Search className="size-4 shrink-0" aria-hidden="true" />
              <span className="truncate">Search tickets and pages…</span>
              <span className="ml-auto hidden items-center gap-0.5 sm:flex">
                <Kbd>Ctrl</Kbd>
                <Kbd>K</Kbd>
              </span>
            </Button>
            <div className="ml-auto flex items-center gap-1">
              <ConnectionIndicator className="mr-2" />
              <Button
                variant="outline"
                size="sm"
                onClick={openDiscussion}
                className="hidden sm:inline-flex"
              >
                <MessagesSquare />
                New discussion
              </Button>
              <Button
                variant="ghost"
                size="icon-sm"
                onClick={openDiscussion}
                className="sm:hidden"
                aria-label="New discussion"
              >
                <MessagesSquare />
              </Button>
              <Button
                variant="primary"
                size="sm"
                onClick={openClaim}
                className="hidden sm:inline-flex"
              >
                <Plus />
                Claim work
              </Button>
              <Button
                variant="primary"
                size="icon-sm"
                onClick={openClaim}
                className="sm:hidden"
                aria-label="Claim work"
              >
                <Plus />
              </Button>
              <ThemeToggle />
            </div>
          </header>
          <main
            id="main"
            tabIndex={-1}
            className="flex w-full flex-1 flex-col gap-6 px-(--layout-gutter) py-8 outline-none"
          >
            {children}
          </main>
        </div>
      </div>
      <CommandPalette open={palette} onOpenChange={setPalette} />
      <ClaimDialog open={claim} onOpenChange={setClaim} />
      <StartDiscussionDialog open={discuss} onOpenChange={setDiscuss} />
    </ShellContext>
  )
}
