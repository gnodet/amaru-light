import { createFileRoute } from '@tanstack/react-router'
import { AgentsLayout } from '@/features/agents/agents-layout'

export const Route = createFileRoute('/agents')({
  component: AgentsLayout,
})
