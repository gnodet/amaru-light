import {
  Calendar,
  DollarSign,
  HardDrive,
  ListTodo,
  MessagesSquare,
  Settings,
  Bot,
  FolderGit2,
  type LucideIcon,
} from 'lucide-react'

export interface NavItem {
  to: '/' | '/discussions' | '/projects' | '/agents' | '/costs' | '/cron' | '/disk' | '/settings'
  label: string
  icon: LucideIcon
  description: string
  /** Shown at the foot of the sidebar, apart from the pages. */
  foot?: boolean
}

export const NAV: NavItem[] = [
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
