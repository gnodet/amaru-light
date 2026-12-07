import { useQuery } from '@tanstack/react-query'
import { createRootRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router'
import { MapPinOff } from 'lucide-react'
import { useEffect } from 'react'
import { AppShell } from '@/components/app/app-shell'
import { EmptyState } from '@/components/app/page'
import { TokenGate } from '@/components/app/token-gate'
import { infoQuery } from '@/lib/api/queries'
import { useDocumentTitle } from '@/lib/use-document-title'

/** Shown alone, without the app shell, for an address that leads nowhere. */
function NotFound() {
  useDocumentTitle('Page not found')
  return (
    <main className="flex min-h-dvh flex-col items-center justify-center gap-2 bg-background p-4">
      <h1 className="text-heading">Page not found</h1>
      <EmptyState icon={MapPinOff} title="There is nothing at this address">
        <Link to="/" className="text-primary underline">
          Back to the tickets
        </Link>
      </EmptyState>
    </main>
  )
}

/** Lead a daemon that was never set up to the setup, once per visit. */
let ledToSetup = false
function SetupRedirect() {
  const needed = useQuery(infoQuery).data?.setup_needed
  const navigate = useNavigate()
  useEffect(() => {
    if (!needed || ledToSetup) return
    ledToSetup = true
    void navigate({ to: '/setup' })
  }, [needed, navigate])
  return null
}

/** The app shell, except on the not-found page: an address the router does
 *  not know (`_notFound`) or a route that threw `notFound()`. */
function Root() {
  const notFound = useRouterState({
    // The router marks an unknown address only with its typed `_notFound` flag.
    // oxlint-disable-next-line no-underscore-dangle
    select: (s) => s.matches.some((m) => m._notFound || m.status === 'notFound'),
  })
  return (
    <TokenGate>
      {notFound ? (
        <Outlet />
      ) : (
        <AppShell>
          <SetupRedirect />
          <Outlet />
        </AppShell>
      )}
    </TokenGate>
  )
}

export const Route = createRootRoute({
  component: Root,
  notFoundComponent: NotFound,
})
