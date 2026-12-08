import { Link, Outlet, useLocation } from '@tanstack/react-router'
import { KeyRound, Library, Terminal, Users } from 'lucide-react'
import { PageHeader } from '@/components/app/page'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'

const TABS = [
  {
    value: 'roles',
    label: 'Roles',
    icon: Users,
    to: '/agents',
    description:
      'Roles say what an agent is responsible for. A profile runs a role on a runtime, with a model and an account; projects and tickets choose a profile or a runtime.',
  },
  {
    value: 'runtimes',
    label: 'Runtimes',
    icon: Terminal,
    to: '/agents/runtimes',
    description:
      'Runtimes are the agent CLIs Amaru drives, from the daemon file or added here. Installing one does not sign it in: accounts do that.',
  },
  {
    value: 'accounts',
    label: 'Accounts',
    icon: KeyRound,
    to: '/agents/accounts',
    description:
      'Accounts sign a runtime in. Each account has its own directory, so two accounts of one provider never share credentials.',
  },
  {
    value: 'resources',
    label: 'Resources',
    icon: Library,
    to: '/agents/resources',
    description:
      'Skills, agent instructions, playbooks and knowledge bases. Shared by every role and profile that links them, and versioned.',
  },
] as const

type Tab = (typeof TABS)[number]['value']

/** The tab the address names: /agents/<tab>; a role's page is under Roles. */
function tabOf(pathname: string): Tab {
  const segment = pathname.split('/')[2]
  return TABS.find((t) => t.value === segment)?.value ?? 'roles'
}

/** Whether the address is a role's or a resource's own page, with its own header. */
function isDetail(pathname: string): boolean {
  const parts = pathname.split('/').filter(Boolean)
  return parts.length >= 3 && (parts[1] === 'roles' || parts[1] === 'resources')
}

/** The Agents area: roles, runtimes, accounts and resources, one tab each. */
export function AgentsLayout() {
  const pathname = useLocation({ select: (l) => l.pathname })
  if (isDetail(pathname)) return <Outlet />
  const tab = tabOf(pathname)
  const description = TABS.find((t) => t.value === tab)?.description
  return (
    <>
      <PageHeader title="Agents" description={description} />
      <Tabs value={tab} activationMode="manual">
        <TabsList aria-label="Agents">
          {TABS.map(({ value, label, icon: Icon, to }) => (
            <TabsTrigger key={value} value={value} asChild>
              <Link to={to}>
                <Icon aria-hidden="true" />
                {label}
              </Link>
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value={tab}>
          <Outlet />
        </TabsContent>
      </Tabs>
    </>
  )
}
