import { HardDrive, ListTodo, Settings, Bot, FolderGit2, type LucideIcon } from 'lucide-react'

export interface NavItem {
  to: '/' | '/projects' | '/agents' | '/disk' | '/settings'
  label: string
  icon: LucideIcon
  description: string
}

export const NAV: NavItem[] = [
  { to: '/', label: 'Tickets', icon: ListTodo, description: 'Issues the daemon works on' },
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
  { to: '/disk', label: 'Disk', icon: HardDrive, description: 'Worktrees and free space' },
  { to: '/settings', label: 'Settings', icon: Settings, description: 'Theme, token and daemon' },
]
