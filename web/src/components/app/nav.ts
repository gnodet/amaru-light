import {
  Calendar,
  ChartColumn,
  DollarSign,
  HardDrive,
  ListTodo,
  MessagesSquare,
  Settings,
  Bot,
  FolderGit2,
  GitPullRequest,
  Plug,
  Puzzle,
  type LucideIcon,
} from 'lucide-react'

/** A page of this web interface. */
export interface NavPage {
  to:
    | '/'
    | '/discussions'
    | '/reviews'
    | '/projects'
    | '/agents'
    | '/mcp'
    | '/plugins'
    | '/insights'
    | '/costs'
    | '/cron'
    | '/disk'
    | '/settings'
  label: string
  icon: LucideIcon
  description: string
  /** Shown at the foot of the sidebar, apart from the pages. */
  foot?: boolean
}

export const NAV: NavPage[] = [
  { to: '/', label: 'Tickets', icon: ListTodo, description: 'Issues the daemon works on' },
  {
    to: '/reviews',
    label: 'Reviews',
    icon: GitPullRequest,
    description: 'Pull requests the daemon reviews',
  },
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
  {
    to: '/mcp',
    label: 'MCP',
    icon: Plug,
    description: 'Servers, tools, resources, prompts, forwards',
  },
  {
    to: '/plugins',
    label: 'Plugins',
    icon: Puzzle,
    description: 'Extra workflow steps and where they come from',
  },
  {
    to: '/insights',
    label: 'Insights',
    icon: ChartColumn,
    description: 'What got merged, how fast, and what it needed',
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
