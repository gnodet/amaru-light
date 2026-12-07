import { useQuery } from '@tanstack/react-query'
import { LoaderCircle, Plus, X } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import {
  accountsQuery,
  infoQuery,
  resourcesQuery,
  runtimesQuery,
  useSaveProfile,
} from '@/lib/api/queries'
import type { Profile, ProfileResource, ProfileSpec, Resource, Role } from '@/lib/api/types'
import { extraResources, kindLabel, roleResourceOn, setRoleResource } from '@/lib/agents'
import { Field } from './field'

const DEFAULT = '__default'
const ALL = '__all'
const MODEL = /^[A-Za-z0-9._:/[\]-]*$/

function initial(role: Role, profile?: Profile): ProfileSpec {
  if (profile) {
    const { name, role: r, runtime, model, account, resources } = profile
    return { name, role: r, runtime, model, account, resources }
  }
  return { name: '', role: role.id, runtime: '', model: null, account: null, resources: [] }
}

/** Check the fields the daemon checks too, to say what is wrong before sending. */
function problems(spec: ProfileSpec): Partial<Record<'name' | 'runtime' | 'model', string>> {
  const out: Partial<Record<'name' | 'runtime' | 'model', string>> = {}
  if (!spec.name.trim()) out.name = 'Enter a name.'
  else if (spec.name.trim().length > 80) out.name = 'At most 80 characters.'
  if (!spec.runtime) out.runtime = 'Choose a runtime.'
  const model = spec.model?.trim() ?? ''
  if (model.startsWith('-') || !MODEL.test(model))
    out.model = 'Letters, digits and . _ : / - [ ] only, not starting with -.'
  return out
}

function ExtraRow({
  link,
  resources,
  projects,
  onChange,
  onRemove,
}: {
  link: ProfileResource
  resources: Resource[]
  projects: string[]
  onChange: (link: ProfileResource) => void
  onRemove: () => void
}) {
  return (
    <div className="flex gap-2">
      <Select value={link.resource} onValueChange={(v) => onChange({ ...link, resource: v })}>
        <SelectTrigger aria-label="Extra resource" className="flex-1">
          <SelectValue placeholder="Resource" />
        </SelectTrigger>
        <SelectContent>
          {resources.map((r) => (
            <SelectItem key={r.id} value={r.id}>
              {r.name} · {kindLabel(r.kind)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Select
        value={link.project ?? ALL}
        onValueChange={(v) => onChange({ ...link, project: v === ALL ? null : v })}
      >
        <SelectTrigger aria-label="Applies to" className="w-44">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ALL}>All projects</SelectItem>
          {projects.map((p) => (
            <SelectItem key={p} value={p.toLowerCase()}>
              {p}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Button size="icon" variant="ghost" aria-label="Remove resource" onClick={onRemove}>
        <X />
      </Button>
    </div>
  )
}

/** Create or edit a profile of `role`: runtime, model, account and resources. */
export function ProfileDialog({
  role,
  profile,
  open,
  onOpenChange,
}: {
  role: Role
  profile?: Profile
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const runtimes = useQuery(runtimesQuery).data?.configured ?? []
  const accounts = useQuery(accountsQuery).data ?? []
  const resources = useQuery(resourcesQuery()).data ?? []
  const projects = useQuery(infoQuery).data?.projects.map((p) => p.repo) ?? []
  const save = useSaveProfile(profile?.id)
  const [spec, setSpec] = useState(() => initial(role, profile))
  const [touched, setTouched] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const errors = touched ? problems(spec) : {}
  const set = (patch: Partial<ProfileSpec>) => {
    setRefused(null)
    setSpec((s) => ({ ...s, ...patch }))
  }
  const driver = runtimes.find((r) => r.name === spec.runtime)?.driver
  const fitting = accounts.filter((a) => !a.builtin && !a.error && a.driver === driver)
  const roleResources = resources.filter((r) => role.resources.includes(r.id))
  const extras = extraResources(spec.resources)
  const offs = spec.resources.filter((l) => !l.active)

  const submit = async () => {
    setTouched(true)
    if (Object.keys(problems(spec)).length) return
    try {
      const saved = await save.mutateAsync({
        ...spec,
        name: spec.name.trim(),
        model: spec.model?.trim() || null,
        resources: spec.resources.filter((l) => l.resource),
      })
      toast.success(profile ? `Saved ${saved.name}` : `Created ${saved.name}`, saved.key)
      onOpenChange(false)
    } catch (err) {
      setRefused(errorText(err))
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>{profile ? `Edit ${profile.name}` : 'New agent profile'}</DialogTitle>
          <DialogDescription>
            Runs the {role.name} role on a runtime, with a model and an account. A running session
            keeps what it started with; the next one uses these.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault()
            void submit()
          }}
        >
          <Field id="profile-name" label="Name" error={errors.name}>
            <Input
              id="profile-name"
              value={spec.name}
              placeholder={`${role.name} — my project`}
              onChange={(e) => set({ name: e.target.value })}
              aria-invalid={Boolean(errors.name)}
            />
          </Field>
          <div className="flex flex-col gap-4 sm:flex-row">
            <Field id="profile-runtime" label="Runtime" error={errors.runtime}>
              <Select
                value={spec.runtime}
                onValueChange={(v) => set({ runtime: v, account: null })}
              >
                <SelectTrigger id="profile-runtime" aria-invalid={Boolean(errors.runtime)}>
                  <SelectValue placeholder="Choose a runtime" />
                </SelectTrigger>
                <SelectContent>
                  {runtimes.map((r) => (
                    <SelectItem key={r.name} value={r.name}>
                      {r.name} · {r.provider}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field id="profile-account" label="Account">
              <Select
                value={spec.account ?? DEFAULT}
                onValueChange={(v) => set({ account: v === DEFAULT ? null : v })}
                disabled={!spec.runtime}
              >
                <SelectTrigger id="profile-account">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={DEFAULT}>Default sign-in</SelectItem>
                  {fitting.map((a) => (
                    <SelectItem key={a.id} value={a.id}>
                      {a.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          </div>
          <Field
            id="profile-model"
            label="Model"
            hint="Blank uses the CLI's default model."
            error={errors.model}
          >
            <Input
              id="profile-model"
              className="font-mono"
              value={spec.model ?? ''}
              placeholder="opus"
              onChange={(e) => set({ model: e.target.value })}
              aria-invalid={Boolean(errors.model)}
            />
          </Field>
          <fieldset className="flex flex-col gap-2">
            <legend className="mb-1 text-label">Resources of the role</legend>
            {roleResources.length ? (
              roleResources.map((r) => (
                <label
                  key={r.id}
                  className="flex items-center gap-3 rounded-md border border-border p-2.5"
                >
                  <span className="flex-1 text-body-sm">
                    {r.name} <span className="text-muted-foreground">· v{r.version}</span>
                  </span>
                  <Badge tone="neutral">{kindLabel(r.kind)}</Badge>
                  <Switch
                    checked={roleResourceOn(spec.resources, r.id)}
                    aria-label={`Use ${r.name}`}
                    onCheckedChange={(on) =>
                      set({ resources: setRoleResource(spec.resources, r.id, on) })
                    }
                  />
                </label>
              ))
            ) : (
              <p className="text-label font-normal text-muted-foreground">
                The role links no resource.
              </p>
            )}
          </fieldset>
          <fieldset className="flex flex-col gap-2">
            <legend className="mb-1 text-label">Extra resources</legend>
            {extras.map((link, i) => (
              <ExtraRow
                key={i}
                link={link}
                resources={resources}
                projects={projects}
                onChange={(next) =>
                  set({ resources: [...offs, ...extras.map((l, j) => (j === i ? next : l))] })
                }
                onRemove={() => set({ resources: [...offs, ...extras.filter((_, j) => j !== i)] })}
              />
            ))}
            <div>
              <Button
                size="sm"
                variant="outline"
                disabled={!resources.length}
                onClick={() =>
                  set({
                    resources: [
                      ...spec.resources,
                      { resource: resources[0]?.id ?? '', project: null, active: true },
                    ],
                  })
                }
              >
                <Plus />
                Add a resource
              </Button>
            </div>
          </fieldset>
          {refused ? (
            <p role="alert" className="text-label text-destructive">
              {refused}
            </p>
          ) : null}
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <Button type="submit" variant="primary" disabled={save.isPending}>
              {save.isPending ? <LoaderCircle className="animate-spin" /> : null}
              {profile ? 'Save profile' : 'Create profile'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
