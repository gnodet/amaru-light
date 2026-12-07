import { useNavigate } from '@tanstack/react-router'
import { KeyRound, LoaderCircle, Plus } from 'lucide-react'
import { useState, type FormEvent, type ReactNode } from 'react'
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
import { Input, Textarea } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { toast } from '@/components/ui/toast'
import { Field } from '@/features/agents/field'
import { useSaveProject, useSaveRuntime, useSetSecret } from '@/lib/api/config-queries'
import type { AgentOption, Driver } from '@/lib/api/types'
import {
  emptyRuntime,
  isRuntimeName,
  isSecretName,
  projectOf,
  projectProblem,
  runtimeOf,
  UNATTENDED,
  type RuntimeForm,
} from '@/lib/setup'
import { emptyProject, ProjectFields } from './project-form'

/** A dialog with a form: its submit button shows progress and the daemon's refusal. */
function FormDialog({
  open,
  onOpenChange,
  title,
  description,
  submit,
  icon,
  busy,
  error,
  onSubmit,
  children,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description: ReactNode
  submit: string
  icon: ReactNode
  busy: boolean
  error: string | null
  onSubmit: () => void
  children: ReactNode
}) {
  const send = (e: FormEvent) => {
    e.preventDefault()
    onSubmit()
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <form className="flex flex-col gap-4" onSubmit={send}>
          {children}
          {error ? (
            <p role="alert" className="text-label text-destructive">
              {error}
            </p>
          ) : null}
          <DialogFooter>
            <Button type="button" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={busy}>
              {busy ? <LoaderCircle className="animate-spin" /> : icon}
              {submit}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** Add a project from the web page; then open it. */
export function AddProjectDialog({
  open,
  onOpenChange,
  options,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  options: AgentOption[]
}) {
  const save = useSaveProject()
  const navigate = useNavigate()
  const [form, setForm] = useState(() => emptyProject(options[0]?.key ?? ''))
  const [error, setError] = useState<string | null>(null)
  const submit = () => {
    const problem = projectProblem(form)
    if (problem) return setError(problem)
    save.mutate(projectOf(form), {
      onSuccess: (p) => {
        toast.success(`Added ${p.repo}`)
        onOpenChange(false)
        setForm(emptyProject(options[0]?.key ?? ''))
        const [owner = '', name = ''] = p.repo.split('/')
        void navigate({ to: '/projects/$owner/$name', params: { owner, name } })
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Add project"
      description="A repository Amaru takes issues from. It applies at once, without a restart."
      submit="Add project"
      icon={<Plus />}
      busy={save.isPending}
      error={error}
      onSubmit={submit}
    >
      <ProjectFields
        value={form}
        options={options}
        onChange={(next) => {
          setError(null)
          setForm(next)
        }}
      />
    </FormDialog>
  )
}

const DRIVERS: { value: Driver; label: string }[] = [
  { value: 'claude', label: 'Claude Code' },
  { value: 'codex', label: 'Codex' },
  { value: 'opencode', label: 'OpenCode' },
  { value: 'bob', label: 'IBM Bob' },
]

/** The fields of a runtime; the name only when it is new. */
export function RuntimeFields({
  value,
  onChange,
  withName,
}: {
  value: RuntimeForm
  onChange: (next: RuntimeForm) => void
  withName: boolean
}) {
  const set = (key: keyof RuntimeForm) => (v: string) => onChange({ ...value, [key]: v })
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-col gap-4 sm:flex-row">
        {withName ? (
          <Field id="runtime-name" label="Name" hint="Projects and profiles use it.">
            <Input
              id="runtime-name"
              value={value.name}
              autoComplete="off"
              onChange={(e) => set('name')(e.target.value)}
            />
          </Field>
        ) : null}
        <Field id="runtime-driver" label="CLI">
          <Select
            value={value.driver}
            onValueChange={(d) =>
              onChange({ ...value, driver: d as Driver, args: UNATTENDED[d as Driver].join('\n') })
            }
          >
            <SelectTrigger id="runtime-driver" aria-label="CLI">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {DRIVERS.map((d) => (
                <SelectItem key={d.value} value={d.value}>
                  {d.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </div>
      <Field id="runtime-command" label="Command" hint="Leave blank for the usual one.">
        <Input
          id="runtime-command"
          value={value.command}
          placeholder={value.driver}
          onChange={(e) => set('command')(e.target.value)}
        />
      </Field>
      <Field id="runtime-args" label="Arguments" hint="One per line.">
        <Textarea
          id="runtime-args"
          rows={2}
          className="font-mono"
          value={value.args}
          onChange={(e) => set('args')(e.target.value)}
        />
      </Field>
      <Field
        id="runtime-env"
        label="Environment"
        hint="NAME=value per line. Put keys in Secrets, not here."
      >
        <Textarea
          id="runtime-env"
          rows={2}
          className="font-mono"
          value={value.env}
          onChange={(e) => set('env')(e.target.value)}
        />
      </Field>
    </div>
  )
}

/** Add a runtime, or change one set on the web page (`name`). */
export function RuntimeDialog({
  open,
  onOpenChange,
  name,
  initial,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  name?: string
  initial?: RuntimeForm
}) {
  const save = useSaveRuntime(name)
  const [form, setForm] = useState<RuntimeForm>(() => initial ?? emptyRuntime('claude'))
  const [error, setError] = useState<string | null>(null)
  const submit = () => {
    const { spec, error: bad } = runtimeOf(form)
    if (bad) return setError(bad)
    if (!name && !isRuntimeName(form.name))
      return setError('A name is lowercase letters, digits, - and _, starting with a letter.')
    save.mutate(spec, {
      onSuccess: () => {
        toast.success(name ? `Saved ${name}` : `Added ${spec.name ?? ''}`)
        onOpenChange(false)
      },
      onError: (e) => setError(errorText(e)),
    })
  }
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      title={name ? `Edit ${name}` : 'Add runtime'}
      description="A runtime is one agent CLI Amaru can drive. Install it and sign in from its card."
      submit={name ? 'Save' : 'Add runtime'}
      icon={<Plus />}
      busy={save.isPending}
      error={error}
      onSubmit={submit}
    >
      <RuntimeFields
        value={form}
        withName={!name}
        onChange={(next) => {
          setError(null)
          setForm(next)
        }}
      />
    </FormDialog>
  )
}

/** Set a secret; the value is never shown again. */
export function SecretDialog({
  open,
  onOpenChange,
  name: fixed,
  inEnv = false,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  name?: string
  inEnv?: boolean
}) {
  const set = useSetSecret()
  const [name, setName] = useState(fixed ?? '')
  const [value, setValue] = useState('')
  const [error, setError] = useState<string | null>(null)
  const submit = () => {
    if (!isSecretName(name)) return setError('A name is A-Z, 0-9 and _, not AMARU_*.')
    if (!value.trim()) return setError('Enter the value.')
    set.mutate(
      { name, value },
      {
        onSuccess: () => {
          toast.success(`Saved ${name}`)
          setValue('')
          onOpenChange(false)
        },
        onError: (e) => setError(errorText(e)),
      },
    )
  }
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      title={fixed ? `Set ${fixed}` : 'Set secret'}
      description="Every process Amaru starts gets it as an environment variable. The value is never shown again."
      submit="Save secret"
      icon={<KeyRound />}
      busy={set.isPending}
      error={error}
      onSubmit={submit}
    >
      {fixed ? null : (
        <Field id="secret-name" label="Name" hint="Like an environment variable: JIRA_TOKEN.">
          <Input
            id="secret-name"
            value={name}
            autoComplete="off"
            onChange={(e) => {
              setError(null)
              setName(e.target.value.toUpperCase())
            }}
          />
        </Field>
      )}
      <Field id="secret-value" label="Value">
        <Input
          id="secret-value"
          type="password"
          autoComplete="off"
          value={value}
          onChange={(e) => {
            setError(null)
            setValue(e.target.value)
          }}
        />
      </Field>
      {inEnv ? (
        <p className="flex items-center gap-2 text-label font-normal text-muted-foreground">
          <Badge tone="warning">in environment</Badge>
          The daemon's environment sets {name}; it wins over the stored value.
        </p>
      ) : null}
    </FormDialog>
  )
}
