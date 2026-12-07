import { createFileRoute } from '@tanstack/react-router'
import { RolesPage } from '@/features/agents/roles-page'

export const Route = createFileRoute('/agents/')({
  component: RolesPage,
})
