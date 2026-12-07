import { createFileRoute } from '@tanstack/react-router'
import { AccountsPage } from '@/features/agents/accounts-page'

export const Route = createFileRoute('/agents/accounts')({
  component: AccountsPage,
})
