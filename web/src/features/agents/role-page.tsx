import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  Bot,
  ClipboardCheck,
  FileText,
  Library,
  LoaderCircle,
  Pencil,
  Plus,
  Save,
  ScrollText,
  ShieldCheck,
  Trash2,
  Users,
  type LucideIcon,
} from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { EmptyState, ErrorState, PageHeader, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { Input, Textarea } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { toast } from '@/components/ui/toast'
import {
  profilesQuery,
  resourcesQuery,
  roleQuery,
  useDeleteProfile,
  useDeleteRole,
  useSaveRole,
} from '@/lib/api/queries'
import type {
  CommandAccess,
  FileAccess,
  Profile,
  Resource,
  ResourceKind,
  Role,
  RoleSpec,
} from '@/lib/api/types'
import { cleanList, optionSummary, roleSpec, type RoleTab } from '@/lib/agents'
import { Field } from './field'
import { ListEditor } from './list-editor'
import { ProfileDialog } from './profile-dialog'

/** A tab's panel: heading, then its fields in one readable column. */
function Panel({
  title,
  description,
  action,
  children,
}: {
  title: string
  description: string
  action?: ReactNode
  children: ReactNode
}) {
  return (
    <Card className="flex flex-col gap-6 p-6">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex max-w-3xl flex-col gap-1">
          <h2 className="text-subheading">{title}</h2>
          <p className="text-body-sm text-muted-foreground">{description}</p>
        </div>
        {action}
      </div>
      <div className="flex max-w-3xl flex-col gap-6">{children}</div>
    </Card>
  )
}

/** A titled group of resource links inside a panel. */
function Group({
  title,
  description,
  children,
}: {
  title: string
  description: string
  children: ReactNode
}) {
  return (
    <section className="flex flex-col gap-2.5" aria-label={title}>
      <div className="flex flex-col gap-0.5">
        <h3 className="text-control">{title}</h3>
        <p className="text-label font-normal text-muted-foreground">{description}</p>
      </div>
      {children}
    </section>
  )
}

/** Resources of some kinds, each with a checkbox: linked to the role or not. */
function ResourceLinks({
  kinds,
  resources,
  linked,
  onChange,
}: {
  kinds: ResourceKind[]
  resources: Resource[]
  linked: string[]
  onChange: (ids: string[]) => void
}) {
  const list = resources.filter((r) => kinds.includes(r.kind))
  if (!list.length) {
    return (
      <p className="text-body-sm text-muted-foreground">
        None yet.{' '}
        <Link to="/agents/resources" search={{ kind: kinds[0] }} className="text-primary underline">
          Create one on the Resources tab
        </Link>
        .
      </p>
    )
  }
  return (
    <ul className="flex flex-col gap-2">
      {list.map((r) => {
        const on = linked.includes(r.id)
        return (
          <li key={r.id}>
            <div className="flex items-center gap-3 rounded-md border border-border p-2.5">
              <Checkbox
                id={`link-${r.id}`}
                checked={on}
                onCheckedChange={(v) =>
                  onChange(v === true ? [...linked, r.id] : linked.filter((id) => id !== r.id))
                }
              />
              <label htmlFor={`link-${r.id}`} className="flex min-w-0 flex-1 flex-col">
                <span className="text-control">{r.name}</span>
                <span className="text-label font-normal text-muted-foreground">
                  {on ? 'Linked' : 'Not linked'} · v{r.version}
                  {r.source ? ` · ${r.source}` : ''}
                </span>
              </label>
              <Link
                to="/agents/resources/$id"
                params={{ id: r.id }}
                className="text-label text-primary hover:underline"
              >
                Open
              </Link>
            </div>
          </li>
        )
      })}
    </ul>
  )
}

function ProfileCard({ profile, role }: { profile: Profile; role: Role }) {
  const remove = useDeleteProfile(profile.id)
  const [editing, setEditing] = useState(false)
  return (
    <Card className="flex flex-col gap-2 p-4">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="flex min-w-0 flex-col">
          <h3 className="text-control">{profile.name}</h3>
          <code className="text-code text-muted-foreground">{profile.key}</code>
        </div>
        <div className="flex gap-1">
          <Button size="sm" variant="ghost" onClick={() => setEditing(true)}>
            <Pencil />
            Edit
          </Button>
          <Confirm
            title={`Delete ${profile.name}?`}
            description="Projects and tickets can no longer choose it. A profile in use cannot be deleted."
            confirm="Delete"
            destructive
            onConfirm={() =>
              remove.mutate(undefined, {
                onSuccess: () => toast.success(`Deleted ${profile.name}`),
                onError: (e) => toast.error(`Could not delete ${profile.name}`, errorText(e)),
              })
            }
            trigger={
              <Button size="sm" variant="ghost" disabled={remove.isPending}>
                <Trash2 />
                Delete
              </Button>
            }
          />
        </div>
      </div>
      <p className="text-body-sm text-muted-foreground">
        {optionSummary({
          key: profile.key,
          label: profile.name,
          kind: 'profile',
          runtime: profile.runtime,
          model: profile.model,
          account: profile.account_name,
        })}
      </p>
      <p className="text-label font-normal text-muted-foreground">
        {profile.used_by.length ? `Used by ${profile.used_by.join(', ')}` : 'Not used yet'} ·{' '}
        {profile.resources.filter((r) => r.active).length} extra ·{' '}
        {profile.resources.filter((r) => !r.active).length} off
      </p>
      {editing ? (
        <ProfileDialog role={role} profile={profile} open onOpenChange={setEditing} />
      ) : null}
    </Card>
  )
}

const FILES: [FileAccess, string][] = [
  ['read_write', 'Read and change files'],
  ['read_only', 'Read only'],
]
const COMMANDS: [CommandAccess, string][] = [
  ['any', 'Any command its work needs'],
  ['project_checks', 'Project checks only'],
  ['none', 'No commands'],
]

function Choice<T extends string>({
  id,
  label,
  hint,
  value,
  options,
  onChange,
}: {
  id: string
  label: string
  hint: string
  value: T
  options: [T, string][]
  onChange: (v: T) => void
}) {
  return (
    <Field id={id} label={label} hint={hint}>
      <Select value={value} onValueChange={(v) => onChange(v as T)}>
        <SelectTrigger id={id} aria-describedby={`${id}-hint`}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map(([v, l]) => (
            <SelectItem key={v} value={v}>
              {l}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Field>
  )
}

function clean(spec: RoleSpec): RoleSpec {
  const e = spec.evaluation
  return {
    ...spec,
    responsibilities: cleanList(spec.responsibilities),
    outcomes: cleanList(spec.outcomes),
    boundaries: cleanList(spec.boundaries),
    capabilities: cleanList(spec.capabilities),
    constraints: cleanList(spec.constraints),
    approvals: cleanList(spec.approvals),
    evaluation: {
      quality: cleanList(e.quality),
      deliverables: cleanList(e.deliverables),
      review: cleanList(e.review),
      success: cleanList(e.success),
    },
  }
}

type Set = (patch: Partial<RoleSpec>) => void

const TABS: { value: RoleTab; label: string; icon: LucideIcon }[] = [
  { value: 'overview', label: 'Overview', icon: FileText },
  { value: 'instructions', label: 'Instructions', icon: ScrollText },
  { value: 'resources', label: 'Resources', icon: Library },
  { value: 'permissions', label: 'Permissions', icon: ShieldCheck },
  { value: 'evaluation', label: 'Evaluation', icon: ClipboardCheck },
  { value: 'profiles', label: 'Profiles', icon: Bot },
]

function OverviewPanel({
  spec,
  set,
  nameError,
}: {
  spec: RoleSpec
  set: Set
  nameError: string | null
}) {
  return (
    <Panel title="Overview" description="Who this role is and what it is accountable for.">
      <Field
        id="role-name"
        label="Name"
        hint="Shown in agent pickers and on profiles. Up to 80 characters."
        error={nameError}
      >
        <Input
          id="role-name"
          className="max-w-md"
          value={spec.name}
          maxLength={80}
          placeholder="e.g. Code Reviewer"
          onChange={(e) => set({ name: e.target.value })}
          aria-invalid={Boolean(nameError)}
          aria-describedby={nameError ? 'role-name-error' : 'role-name-hint'}
        />
      </Field>
      <Field
        id="role-description"
        label="Description"
        hint="One sentence on what the role is for. Shown on the role card."
      >
        <Textarea
          id="role-description"
          rows={2}
          className="min-h-16"
          value={spec.description}
          placeholder="e.g. Reviews changes for correctness, clarity and risk."
          onChange={(e) => set({ description: e.target.value })}
          aria-describedby="role-description-hint"
        />
      </Field>
      <ListEditor
        label="Responsibilities"
        hint="What this role owns. One item each, starting with a verb."
        placeholder="e.g. Check that new code has tests"
        items={spec.responsibilities}
        onChange={(v) => set({ responsibilities: v })}
      />
      <ListEditor
        label="Expected outcomes"
        hint="What a good run leaves behind."
        placeholder="e.g. A review with no open questions"
        items={spec.outcomes}
        onChange={(v) => set({ outcomes: v })}
      />
      <ListEditor
        label="Decision boundaries"
        hint="What the role decides alone, and what it leaves to people."
        placeholder="e.g. Never approves its own changes"
        items={spec.boundaries}
        onChange={(v) => set({ boundaries: v })}
      />
    </Panel>
  )
}

const TEXTS = [
  {
    key: 'instructions',
    label: 'Instructions',
    hint: 'How the role works, step by step.',
    placeholder:
      "e.g. Read the issue and the whole diff before commenting.\nRun the project's checks.",
    rows: 6,
  },
  {
    key: 'guidelines',
    label: 'Behavioral guidelines',
    hint: 'How it communicates and behaves.',
    placeholder: 'e.g. Be direct and kind. Quote the line you mean.',
    rows: 4,
  },
  {
    key: 'principles',
    label: 'Engineering principles',
    hint: 'What it values when trade-offs come up.',
    placeholder: 'e.g. Correctness before style. Prefer small, reversible changes.',
    rows: 4,
  },
] as const

function InstructionsPanel({
  spec,
  set,
  resources,
  linked,
  onLinked,
}: {
  spec: RoleSpec
  set: Set
  resources: Resource[]
  linked: string[]
  onLinked: (ids: string[]) => void
}) {
  return (
    <Panel
      title="Instructions"
      description="Written into the prompt after Amaru's own rules, in this order. Markdown works."
    >
      {TEXTS.map(({ key, label, hint, placeholder, rows }) => (
        <Field key={key} id={`role-${key}-text`} label={label} hint={hint}>
          <Textarea
            id={`role-${key}-text`}
            rows={rows}
            value={spec[key]}
            placeholder={placeholder}
            onChange={(e) => set({ [key]: e.target.value })}
            aria-describedby={`role-${key}-text-hint`}
          />
        </Field>
      ))}
      <Group
        title="Agent instructions"
        description="Shared instructions from the Resources tab. Linked ones follow the text above."
      >
        <ResourceLinks
          kinds={['instructions']}
          resources={resources}
          linked={linked}
          onChange={onLinked}
        />
      </Group>
    </Panel>
  )
}

function ResourcesPanel({
  resources,
  linked,
  onLinked,
}: {
  resources: Resource[]
  linked: string[]
  onLinked: (ids: string[]) => void
}) {
  const groups: [ResourceKind, string, string][] = [
    [
      'skill',
      'Skills',
      'Written to .amaru/context/skills/; the agent reads one when a task needs it.',
    ],
    ['playbook', 'Playbooks', 'Step-by-step procedures, put into the prompt.'],
    ['knowledge', 'Knowledge bases', 'Reference material written to .amaru/context/knowledge/.'],
  ]
  return (
    <Panel
      title="Resources"
      description="Link shared resources to the role. Each profile can switch a linked one off, or add more."
    >
      {groups.map(([kind, title, description]) => (
        <Group key={kind} title={title} description={description}>
          <ResourceLinks kinds={[kind]} resources={resources} linked={linked} onChange={onLinked} />
        </Group>
      ))}
    </Panel>
  )
}

function PermissionsPanel({ spec, set }: { spec: RoleSpec; set: Set }) {
  return (
    <Panel
      title="Permissions"
      description="What the role may do. Amaru's own rules and the project's checks always apply."
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <Choice
          id="role-files"
          label="Files"
          hint="Whether the agent may change files in the worktree."
          value={spec.files}
          options={FILES}
          onChange={(files) => set({ files })}
        />
        <Choice
          id="role-commands"
          label="Commands"
          hint="Which commands it may run."
          value={spec.commands}
          options={COMMANDS}
          onChange={(commands) => set({ commands })}
        />
      </div>
      <ListEditor
        label="Capabilities"
        hint="What the role is able to do."
        placeholder="e.g. Read the CI logs"
        items={spec.capabilities}
        onChange={(v) => set({ capabilities: v })}
      />
      <ListEditor
        label="Constraints"
        hint="Limits it must respect."
        placeholder="e.g. Keep the public API unchanged"
        items={spec.constraints}
        onChange={(v) => set({ constraints: v })}
      />
      <ListEditor
        label="Ask for approval before"
        hint="Actions that need a person's OK first."
        placeholder="e.g. Deleting a branch"
        items={spec.approvals}
        onChange={(v) => set({ approvals: v })}
      />
    </Panel>
  )
}

const CRITERIA = [
  [
    'quality',
    'Quality standards',
    'The bar every change must meet.',
    'e.g. Tests cover the change',
  ],
  ['deliverables', 'Expected deliverables', 'What the role hands over.', 'e.g. A summary comment'],
  [
    'review',
    'Review criteria',
    'What a reviewer checks before accepting.',
    'e.g. Findings are reproducible',
  ],
  ['success', 'Success conditions', 'When the work counts as done.', 'e.g. No open findings'],
] as const

function EvaluationPanel({ spec, set }: { spec: RoleSpec; set: Set }) {
  return (
    <Panel
      title="Evaluation"
      description="How the work is judged. Used in the prompt and in self-review."
    >
      {CRITERIA.map(([key, label, hint, placeholder]) => (
        <ListEditor
          key={key}
          label={label}
          hint={hint}
          placeholder={placeholder}
          items={spec.evaluation[key]}
          onChange={(v) => set({ evaluation: { ...spec.evaluation, [key]: v } })}
        />
      ))}
    </Panel>
  )
}

function RoleEditor({
  role,
  tab,
  onTab,
}: {
  role: Role
  tab: RoleTab
  onTab: (tab: RoleTab) => void
}) {
  const navigate = useNavigate()
  const resources = useQuery(resourcesQuery()).data ?? []
  const profiles = (useQuery(profilesQuery).data ?? []).filter((p) => p.role === role.id)
  const save = useSaveRole(role.id)
  const remove = useDeleteRole(role.id)
  const [spec, setSpec] = useState(() => roleSpec(role))
  const [linked, setLinked] = useState(() => [...role.resources])
  const [creating, setCreating] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const dirty =
    JSON.stringify(clean(spec)) !== JSON.stringify(roleSpec(role)) ||
    linked.toSorted().join() !== role.resources.toSorted().join()
  const set = (patch: Partial<RoleSpec>) => {
    setRefused(null)
    setSpec((s) => ({ ...s, ...patch }))
  }
  const nameError = !spec.name.trim()
    ? 'Enter a name.'
    : spec.name.trim().length > 80
      ? 'At most 80 characters.'
      : null
  const onSave = () =>
    save.mutate(
      { spec: clean(spec), resources: linked },
      {
        onSuccess: (r) => {
          setSpec(roleSpec(r))
          setLinked([...r.resources])
          toast.success('Role saved')
        },
        onError: (e) => setRefused(errorText(e)),
      },
    )

  return (
    <>
      <PageHeader
        title={role.name}
        documentTitle={role.name}
        crumbs={[{ label: 'Agents', to: '/agents' }, { label: role.name }]}
        description={role.description || undefined}
        actions={
          <>
            {!role.builtin ? (
              <Confirm
                title={`Delete ${role.name}?`}
                description="A role used by a profile cannot be deleted."
                confirm="Delete"
                destructive
                onConfirm={() =>
                  remove.mutate(undefined, {
                    onSuccess: () => {
                      toast.success(`Deleted ${role.name}`)
                      void navigate({ to: '/agents' })
                    },
                    onError: (e) => toast.error(`Could not delete ${role.name}`, errorText(e)),
                  })
                }
                trigger={
                  <Button variant="ghost" disabled={remove.isPending}>
                    <Trash2 />
                    Delete role
                  </Button>
                }
              />
            ) : (
              <Badge tone="muted">Built-in: editable, not deletable</Badge>
            )}
            <Button
              variant="primary"
              disabled={!dirty || Boolean(nameError) || save.isPending}
              onClick={onSave}
            >
              {save.isPending ? <LoaderCircle className="animate-spin" /> : <Save />}
              Save changes
            </Button>
          </>
        }
      />
      {refused ? (
        <p role="alert" className="text-body-sm text-destructive">
          {refused}
        </p>
      ) : null}
      <Tabs value={tab} onValueChange={(v) => onTab(v as RoleTab)} activationMode="manual">
        <TabsList aria-label="Role">
          {TABS.map(({ value, label, icon: Icon }) => (
            <TabsTrigger key={value} value={value}>
              <Icon aria-hidden="true" />
              {label}
              {value === 'overview' && nameError ? (
                <span className="size-1.5 rounded-full bg-destructive" aria-label="has an error" />
              ) : null}
              {value === 'resources' && linked.length ? (
                <Badge tone="muted">{linked.length}</Badge>
              ) : null}
              {value === 'profiles' && profiles.length ? (
                <Badge tone="muted">{profiles.length}</Badge>
              ) : null}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value="overview">
          <OverviewPanel spec={spec} set={set} nameError={nameError} />
        </TabsContent>
        <TabsContent value="instructions">
          <InstructionsPanel
            spec={spec}
            set={set}
            resources={resources}
            linked={linked}
            onLinked={setLinked}
          />
        </TabsContent>
        <TabsContent value="resources">
          <ResourcesPanel resources={resources} linked={linked} onLinked={setLinked} />
        </TabsContent>
        <TabsContent value="permissions">
          <PermissionsPanel spec={spec} set={set} />
        </TabsContent>
        <TabsContent value="evaluation">
          <EvaluationPanel spec={spec} set={set} />
        </TabsContent>
        <TabsContent value="profiles">
          <Panel
            title="Agent profiles"
            description="Each profile runs this role on a runtime, with a model and an account. Projects and tickets choose a profile. Profiles save on their own."
            action={
              <Button variant="outline" onClick={() => setCreating(true)}>
                <Plus />
                New profile
              </Button>
            }
          >
            {profiles.length ? (
              <div className="grid gap-3 md:grid-cols-2">
                {profiles.map((p) => (
                  <ProfileCard key={p.id} profile={p} role={role} />
                ))}
              </div>
            ) : (
              <p className="text-body-sm text-muted-foreground">No profile runs this role yet.</p>
            )}
          </Panel>
          {creating ? <ProfileDialog role={role} open onOpenChange={setCreating} /> : null}
        </TabsContent>
      </Tabs>
    </>
  )
}

export function RolePage({
  id,
  tab,
  onTab,
}: {
  id: string
  tab: RoleTab
  onTab: (tab: RoleTab) => void
}) {
  const role = useQuery(roleQuery(id))
  if (role.isPending) {
    return (
      <>
        <PageHeader title="Role" crumbs={[{ label: 'Agents', to: '/agents' }, { label: id }]} />
        <Skeleton className="h-96" />
      </>
    )
  }
  if (!role.data) {
    const missing = role.error && 'status' in role.error && role.error.status === 404
    return (
      <>
        <PageHeader title={id} crumbs={[{ label: 'Agents', to: '/agents' }, { label: id }]} />
        {missing ? (
          <Card>
            <EmptyState icon={Users} title={`No role ${id}`}>
              <Link to="/agents" className="text-primary hover:underline">
                See the roles
              </Link>
            </EmptyState>
          </Card>
        ) : (
          <ErrorState error={role.error} retry={() => void role.refetch()} />
        )}
      </>
    )
  }
  return <RoleEditor key={role.data.updated_at} role={role.data} tab={tab} onTab={onTab} />
}
