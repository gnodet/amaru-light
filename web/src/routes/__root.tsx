import { createRootRoute, Link, Outlet } from '@tanstack/react-router'
import { MapPinOff } from 'lucide-react'
import { AppShell } from '@/components/app/app-shell'
import { EmptyState, PageHeader } from '@/components/app/page'
import { TokenGate } from '@/components/app/token-gate'

function NotFound() {
  return (
    <>
      <PageHeader title="Page not found" />
      <EmptyState icon={MapPinOff} title="There is nothing at this address">
        <Link to="/" className="text-primary underline">
          Back to the tickets
        </Link>
      </EmptyState>
    </>
  )
}

export const Route = createRootRoute({
  component: () => (
    <TokenGate>
      <AppShell>
        <Outlet />
      </AppShell>
    </TokenGate>
  ),
  notFoundComponent: NotFound,
})
