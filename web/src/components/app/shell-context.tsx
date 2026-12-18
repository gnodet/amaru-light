import { createContext, use } from 'react'

export interface ShellActions {
  openPalette: () => void
  openClaim: () => void
  openDiscussion: () => void
}

export const ShellContext = createContext<ShellActions | null>(null)

export function useShell(): ShellActions {
  const actions = use(ShellContext)
  if (!actions) throw new Error('useShell outside AppShell')
  return actions
}
