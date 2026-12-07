import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { LoaderCircle, Pencil, Plus, Save, Trash2, Users } from 'lucide-react'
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
import { cleanList, optionSummary, roleSpec } from '@/lib/agents'
import { Field } from './field'
import { ListEditor } from './list-editor'
import { ProfileDialog } from './profile-dialog'

const SECTIONS = [
  ['overview', 'Overview'],
  ['instructions', 'Instructions'],
  ['skills', 'Skills'],
  ['playbooks', 'Playbooks'],
  ['knowledge', 'Knowledge Bases'],
  ['permissions', 'Capabilities and Permissions'],
  ['evaluation', 'Evaluation Criteria'],
  ['profiles', 'Agent Profiles'],
] as const

function Section({
  id,
  title,
  description,
  children,
}: {
  id: string
  title: string
  description?: string
  children: ReactNode
}) {
  return (
    <Card id={`role-${id}`} className="flex scroll-mt-4 flex-col gap-4 p-5">
      <div className="flex flex-col gap-1">
        <h2 className="text-subheading">{title}</h2>
        {description ? <p className="text-body-sm text-muted-foreground">{description}</p> : null}
      </div>
      {children}
    </Card>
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
  value,
  options,
  onChange,
}: {
  id: string
  label: string
  value: T
  options: [T, string][]
  onChange: (v: T) => void
}) {
  return (
    <Field id={id} label={label}>
      <Select value={value} onValueChange={(v) => onChange(v as T)}>
        <SelectTrigger id={id}>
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

function scrollTo(id: string) {
  document.getElementById(`role-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' })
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

function RoleEditor({ role }: { role: Role }) {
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
  const setEval = (patch: Partial<RoleSpec['evaluation']>) =>
    set({ evaluation: { ...spec.evaluation, ...patch } })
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
      <div className="flex flex-col gap-6 lg:flex-row lg:items-start">
        <nav
          aria-label="Role sections"
          className="flex [scrollbar-width:none] gap-1 overflow-x-auto lg:sticky lg:top-4 lg:w-56 lg:shrink-0 lg:flex-col"
        >
          {SECTIONS.map(([id, label]) => (
            <Button
              key={id}
              variant="ghost"
              size="sm"
              className="justify-start whitespace-nowrap"
              onClick={() => scrollTo(id)}
            >
              {label}
            </Button>
          ))}
        </nav>
        <div className="flex min-w-0 flex-1 flex-col gap-4">
          <Section id="overview" title="Overview">
            <div className="flex flex-col gap-4 md:flex-row">
              <Field id="role-name" label="Name" error={nameError}>
                <Input
                  id="role-name"
                  value={spec.name}
                  onChange={(e) => set({ name: e.target.value })}
                  aria-invalid={Boolean(nameError)}
                />
              </Field>
              <Field id="role-description" label="Description">
                <Input
                  id="role-description"
                  value={spec.description}
                  onChange={(e) => set({ description: e.target.value })}
                />
              </Field>
            </div>
            <div className="flex flex-col gap-4 xl:flex-row">
              <ListEditor
                label="Responsibilities"
                items={spec.responsibilities}
                onChange={(v) => set({ responsibilities: v })}
              />
              <ListEditor
                label="Expected outcomes"
                items={spec.outcomes}
                onChange={(v) => set({ outcomes: v })}
              />
              <ListEditor
                label="Decision boundaries"
                items={spec.boundaries}
                onChange={(v) => set({ boundaries: v })}
              />
            </div>
          </Section>
          <Section
            id="instructions"
            title="Instructions"
            description="Behaviour, guidelines and principles, written into the prompt after Amaru's own rules. Linked agent instructions follow them."
          >
            <div className="flex flex-col gap-4 xl:flex-row">
              {(
                [
                  ['instructions', 'Instructions'],
                  ['guidelines', 'Behavioral guidelines'],
                  ['principles', 'Engineering principles'],
                ] as const
              ).map(([key, label]) => (
                <Field key={key} id={`role-${key}-text`} label={label}>
                  <Textarea
                    id={`role-${key}-text`}
                    rows={5}
                    value={spec[key]}
                    onChange={(e) => set({ [key]: e.target.value })}
                  />
                </Field>
              ))}
            </div>
            <ResourceLinks
              kinds={['instructions']}
              resources={resources}
              linked={linked}
              onChange={setLinked}
            />
          </Section>
          <Section
            id="skills"
            title="Skills"
            description="Written to .amaru/context/skills/ and read when a task needs them."
          >
            <ResourceLinks
              kinds={['skill']}
              resources={resources}
              linked={linked}
              onChange={setLinked}
            />
          </Section>
          <Section
            id="playbooks"
            title="Playbooks"
            description="Step-by-step procedures, put into the prompt."
          >
            <ResourceLinks
              kinds={['playbook']}
              resources={resources}
              linked={linked}
              onChange={setLinked}
            />
          </Section>
          <Section
            id="knowledge"
            title="Knowledge Bases"
            description="Reference material written to .amaru/context/knowledge/ and read when relevant."
          >
            <ResourceLinks
              kinds={['knowledge']}
              resources={resources}
              linked={linked}
              onChange={setLinked}
            />
          </Section>
          <Section
            id="permissions"
            title="Capabilities and Permissions"
            description="What the role may do. Amaru's rules and the project's checks still apply."
          >
            <div className="flex flex-col gap-4 md:flex-row">
              <Choice
                id="role-files"
                label="Files"
                value={spec.files}
                options={FILES}
                onChange={(files) => set({ files })}
              />
              <Choice
                id="role-commands"
                label="Commands"
                value={spec.commands}
                options={COMMANDS}
                onChange={(commands) => set({ commands })}
              />
            </div>
            <div className="flex flex-col gap-4 xl:flex-row">
              <ListEditor
                label="Capabilities"
                items={spec.capabilities}
                onChange={(v) => set({ capabilities: v })}
              />
              <ListEditor
                label="Constraints"
                items={spec.constraints}
                onChange={(v) => set({ constraints: v })}
              />
              <ListEditor
                label="Ask for approval before"
                items={spec.approvals}
                onChange={(v) => set({ approvals: v })}
              />
            </div>
          </Section>
          <Section
            id="evaluation"
            title="Evaluation Criteria"
            description="How the work is judged: quality bars, deliverables, review requirements and success conditions."
          >
            <div className="grid gap-4 md:grid-cols-2">
              <ListEditor
                label="Quality standards"
                items={spec.evaluation.quality}
                onChange={(v) => setEval({ quality: v })}
              />
              <ListEditor
                label="Expected deliverables"
                items={spec.evaluation.deliverables}
                onChange={(v) => setEval({ deliverables: v })}
              />
              <ListEditor
                label="Review criteria"
                items={spec.evaluation.review}
                onChange={(v) => setEval({ review: v })}
              />
              <ListEditor
                label="Success conditions"
                items={spec.evaluation.success}
                onChange={(v) => setEval({ success: v })}
              />
            </div>
          </Section>
          <Section
            id="profiles"
            title="Agent Profiles"
            description="Profiles run this role on a runtime, with a model and an account. Projects and tickets choose a profile."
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
            <div>
              <Button variant="outline" onClick={() => setCreating(true)}>
                <Plus />
                New profile
              </Button>
            </div>
            {creating ? <ProfileDialog role={role} open onOpenChange={setCreating} /> : null}
          </Section>
        </div>
      </div>
    </>
  )
}

export function RolePage({ id }: { id: string }) {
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
  return <RoleEditor key={role.data.updated_at} role={role.data} />
}
