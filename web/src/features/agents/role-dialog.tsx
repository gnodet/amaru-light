import { useForm } from '@tanstack/react-form'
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
import { useCreateRole } from '@/lib/api/queries'
import type { Role } from '@/lib/api/types'
import { emptyRole, roleSpec } from '@/lib/agents'
import { Field, fieldError } from './field'

const BLANK = '__blank'

/** Create a role, blank or as a copy of another; then open it. */
export function RoleDialog({
  open,
  onOpenChange,
  roles,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  roles: Role[]
}) {
  const create = useCreateRole()
  const navigate = useNavigate()
  const [refused, setRefused] = useState<string | null>(null)
  const form = useForm({
    defaultValues: { name: '', description: '', from: BLANK },
    onSubmit: async ({ value, formApi }) => {
      const source = roles.find((r) => r.id === value.from)
      const base = source ? roleSpec(source) : emptyRole()
      try {
        const role = await create.mutateAsync({
          ...base,
          name: value.name.trim(),
          description: value.description.trim(),
        })
        toast.success(`Created ${role.name}`)
        formApi.reset()
        onOpenChange(false)
        void navigate({ to: '/agents/roles/$id', params: { id: role.id } })
      } catch (err) {
        setRefused(errorText(err))
      }
    },
  })
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>New role</DialogTitle>
          <DialogDescription>
            A role says what the agent is responsible for. Runtime, model and account belong to the
            profiles made from it.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          <form.Field
            name="name"
            validators={{
              onChange: ({ value }) =>
                !value.trim()
                  ? 'Enter a name.'
                  : value.trim().length > 80
                    ? 'At most 80 characters.'
                    : undefined,
            }}
          >
            {(field) => (
              <Field
                id="role-name"
                label="Name"
                hint="1–80 characters; the id is made from it."
                error={fieldError(field.state.meta, refused)}
              >
                <Input
                  id="role-name"
                  value={field.state.value}
                  placeholder="Release Manager"
                  onChange={(e) => {
                    setRefused(null)
                    field.handleChange(e.target.value)
                  }}
                  onBlur={field.handleBlur}
                  aria-invalid={Boolean(fieldError(field.state.meta, refused))}
                />
              </Field>
            )}
          </form.Field>
          <form.Field name="description">
            {(field) => (
              <Field id="role-description" label="Description">
                <Textarea
                  id="role-description"
                  rows={3}
                  value={field.state.value}
                  onChange={(e) => field.handleChange(e.target.value)}
                />
              </Field>
            )}
          </form.Field>
          <form.Field name="from">
            {(field) => (
              <Field id="role-from" label="Start from">
                <Select value={field.state.value} onValueChange={field.handleChange}>
                  <SelectTrigger id="role-from" aria-label="Start from">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={BLANK}>Blank role</SelectItem>
                    {roles.map((r) => (
                      <SelectItem key={r.id} value={r.id}>
                        Copy of {r.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </Field>
            )}
          </form.Field>
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <form.Subscribe selector={(s) => [s.canSubmit, s.isSubmitting] as const}>
              {([canSubmit, submitting]) => (
                <Button type="submit" variant="primary" disabled={!canSubmit || submitting}>
                  {submitting ? <LoaderCircle className="animate-spin" /> : null}
                  Create role
                </Button>
              )}
            </form.Subscribe>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
