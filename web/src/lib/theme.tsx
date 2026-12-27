import {
  createContext,
  use,
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react'
import { KEYS, load, save } from './storage'
import { useMediaQuery } from './use-media-query'

export type ThemeChoice = 'system' | 'light' | 'dark'
type Resolved = 'light' | 'dark'

interface ThemeState {
  choice: ThemeChoice
  resolved: Resolved
  setChoice: (choice: ThemeChoice) => void
}

const ThemeContext = createContext<ThemeState | null>(null)
const query = '(prefers-color-scheme: dark)'

function saved(): ThemeChoice {
  const value = load(KEYS.theme)
  return value === 'light' || value === 'dark' ? value : 'system'
}

/** Light, dark or the system's, kept in the same storage key as the old page. */
export function ThemeProvider({ children }: { children: ReactNode }) {
  const [choice, setChoiceState] = useState<ThemeChoice>(saved)
  const system: Resolved = useMediaQuery(query) ? 'dark' : 'light'

  const resolved = choice === 'system' ? system : choice

  useEffect(() => {
    const root = document.documentElement
    root.classList.remove('light', 'dark')
    root.classList.add(resolved)
  }, [resolved])

  const setChoice = useCallback((next: ThemeChoice) => {
    setChoiceState(next)
    save(KEYS.theme, next === 'system' ? null : next)
  }, [])

  const value = useMemo(() => ({ choice, resolved, setChoice }), [choice, resolved, setChoice])
  return <ThemeContext value={value}>{children}</ThemeContext>
}

export function useTheme(): ThemeState {
  const state = use(ThemeContext)
  if (!state) throw new Error('useTheme outside ThemeProvider')
  return state
}
