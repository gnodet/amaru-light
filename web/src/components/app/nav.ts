import {
  Calendar,
  DollarSign,
  HardDrive,
  ListTodo,
  MessagesSquare,
  Settings,
  Bot,
  FolderGit2,
  ShieldCheck,
  type LucideIcon,
} from 'lucide-react'
import type { WanakuUi } from '@/lib/api/types'
import { wanakuUiUrl } from '@/lib/mcp'

interface NavBase {
  label: string
  icon: LucideIcon
  description: string
  /** Shown at the foot of the sidebar, apart from the pages. */
  foot?: boolean
}

/** A page of this web interface. */
export interface NavPage extends NavBase {
  to: '/' | '/discussions' | '/projects' | '/agents' | '/costs' | '/cron' | '/disk' | '/settings'
}

/** A page elsewhere, opened in a new tab: the CSP keeps it out of a frame. */
export interface NavLink extends NavBase {
  href: string
}

export type NavItem = NavPage | NavLink

export function isLink(item: NavItem): item is NavLink {
  return 'href' in item
}

export const NAV: NavPage[] = [
  { to: '/', label: 'Tickets', icon: ListTodo, description: 'Issues the daemon works on' },
  {
    to: '/discussions',
    label: 'Discussions',
    icon: MessagesSquare,
    description: 'Conversations with the agent',
  },
  {
    to: '/projects',
    label: 'Projects',
    icon: FolderGit2,
    description: 'Repositories and their agent',
  },
  {
    to: '/agents',
    label: 'Agents',
    icon: Bot,
    description: 'Roles, profiles, runtimes, accounts, resources',
  },
  { to: '/costs', label: 'Costs', icon: DollarSign, description: 'Agent session costs' },
  { to: '/cron', label: 'Cron', icon: Calendar, description: 'Periodic tasks on a schedule' },
  { to: '/disk', label: 'Disk', icon: HardDrive, description: 'Worktrees and free space' },
  {
    to: '/settings',
    label: 'Settings',
    icon: Settings,
    description: 'Theme, token and daemon',
    foot: true,
  },
]

/**
 * The pages, with the links the daemon reports after them: Wanaku's Admin
 * UI while Wanaku is on.
 */
export function navItems(wanaku: WanakuUi | null | undefined): NavItem[] {
  if (!wanaku) return NAV
  const link: NavLink = {
    href: wanakuUiUrl(wanaku),
    label: 'Wanaku',
    icon: ShieldCheck,
    description: 'MCP gateway and audit log, in a new tab',
  }
  const main = NAV.filter((n) => !n.foot)
  return [...main, link, ...NAV.filter((n) => n.foot)]
}
