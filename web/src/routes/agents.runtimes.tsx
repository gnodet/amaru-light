import { createFileRoute } from '@tanstack/react-router'
import { RuntimesPage } from '@/features/agents/runtimes-page'

export const Route = createFileRoute('/agents/runtimes')({
  component: RuntimesPage,
})
