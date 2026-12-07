import { useNavigate } from '@tanstack/react-router'
import { LoaderCircle } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/app/page'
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
import { useCreateResource } from '@/lib/api/queries'
import type { ResourceKind } from '@/lib/api/types'
import { RESOURCE_KINDS, kindLabel, sourceProblem } from '@/lib/agents'
import { Field } from './field'

/** Create a resource; then open it. */
export function ResourceDialog({
  open,
  onOpenChange,
  kind: preset,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  kind?: ResourceKind
}) {
  const create = useCreateResource()
  const navigate = useNavigate()
  const [kind, setKind] = useState<ResourceKind>(preset ?? 'skill')
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [source, setSource] = useState('')
  const [content, setContent] = useState('')
  const [touched, setTouched] = useState(false)
  const [refused, setRefused] = useState<string | null>(null)
  const nameError = !touched
    ? null
    : !name.trim()
      ? 'Enter a name.'
      : name.trim().length > 80
        ? 'At most 80 characters.'
        : null
  const sourceError = kind === 'knowledge' ? sourceProblem(source) : null

  const submit = async () => {
    setTouched(true)
    if (!name.trim() || name.trim().length > 80 || sourceError) return
    try {
      const r = await create.mutateAsync({
        kind,
        name: name.trim(),
        description: description.trim(),
        content,
        source: kind === 'knowledge' ? source.trim() || null : null,
      })
      toast.success(`Created ${r.name}`, 'Version 1')
      onOpenChange(false)
      void navigate({ to: '/agents/resources/$id', params: { id: r.id } })
    } catch (err) {
      setRefused(errorText(err))
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>New {kindLabel(kind).toLowerCase()}</DialogTitle>
          <DialogDescription>
            Shared by every role and profile that links it. Each content change saves a new version.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault()
            void submit()
          }}
        >
          <div className="flex flex-col gap-4 sm:flex-row">
            <Field id="resource-kind" label="Kind" hint="It cannot change later.">
              <Select value={kind} onValueChange={(v) => setKind(v as ResourceKind)}>
                <SelectTrigger id="resource-kind">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {RESOURCE_KINDS.map((k) => (
                    <SelectItem key={k.kind} value={k.kind}>
                      {k.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field id="resource-name" label="Name" error={nameError}>
              <Input
                id="resource-name"
                value={name}
                onChange={(e) => {
                  setRefused(null)
                  setName(e.target.value)
                }}
                aria-invalid={Boolean(nameError)}
              />
            </Field>
          </div>
          <Field id="resource-description" label="Description">
            <Input
              id="resource-description"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </Field>
          {kind === 'knowledge' ? (
            <Field
              id="resource-source"
              label="Source"
              hint="Optional: a path in the repository, such as docs/adr, or an https:// address."
              error={sourceError}
            >
              <Input
                id="resource-source"
                className="font-mono"
                value={source}
                onChange={(e) => setSource(e.target.value)}
                aria-invalid={Boolean(sourceError)}
              />
            </Field>
          ) : null}
          <Field id="resource-content" label="Content (Markdown)">
            <Textarea
              id="resource-content"
              rows={8}
              className="font-mono text-code"
              value={content}
              onChange={(e) => setContent(e.target.value)}
            />
          </Field>
          {refused ? (
            <p role="alert" className="text-label text-destructive">
              {refused}
            </p>
          ) : null}
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <Button type="submit" variant="primary" disabled={create.isPending}>
              {create.isPending ? <LoaderCircle className="animate-spin" /> : null}
              Create
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
