import { useForm } from '@tanstack/react-form'
import { LoaderCircle, ShieldCheck } from 'lucide-react'
import { useState } from 'react'
import { Callout, errorText } from '@/components/app/page'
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
import { toast } from '@/components/ui/toast'
import { useCreateAccount } from '@/lib/api/queries'
import type { Runtime, SignInMethod } from '@/lib/api/types'
import { cn } from '@/lib/utils'
import { Field, fieldError } from './field'

const METHODS: { value: SignInMethod; label: string; hint: string }[] = [
  { value: 'browser', label: 'Browser', hint: "Opens the provider's sign-in page" },
  { value: 'api_key', label: 'API key', hint: 'Sent to the CLI once, never stored' },
]

/** Add an account: it signs one runtime in, in its own directory. */
export function AccountDialog({
  open,
  onOpenChange,
  runtimes,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  runtimes: Runtime[]
}) {
  const create = useCreateAccount()
  const [refused, setRefused] = useState<string | null>(null)
  const form = useForm({
    defaultValues: {
      name: '',
      runtime: runtimes[0]?.name ?? '',
      method: 'browser' as SignInMethod,
    },
    onSubmit: async ({ value, formApi }) => {
      const runtime = runtimes.find((r) => r.name === value.runtime)
      if (!runtime) return
      try {
        const account = await create.mutateAsync({
          name: value.name.trim(),
          driver: runtime.driver,
          method: value.method,
        })
        toast.success(`Added ${account.name}`, 'Sign it in from its row.')
        formApi.reset()
        onOpenChange(false)
      } catch (err) {
        setRefused(errorText(err))
      }
    },
  })
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>New account</DialogTitle>
          <DialogDescription>
            An account signs one runtime in, in its own directory, so two accounts of one provider
            never share credentials.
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
              <Field id="account-name" label="Name" error={fieldError(field.state.meta, refused)}>
                <Input
                  id="account-name"
                  value={field.state.value}
                  placeholder="Claude Work"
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
          <form.Field name="runtime">
            {(field) => (
              <Field id="account-runtime" label="Runtime">
                <Select value={field.state.value} onValueChange={field.handleChange}>
                  <SelectTrigger id="account-runtime" aria-label="Runtime">
                    <SelectValue />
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
            )}
          </form.Field>
          <form.Field name="method">
            {(field) => (
              <fieldset className="flex flex-col gap-1.5">
                <legend className="mb-1.5 text-label">Sign-in method</legend>
                <div className="grid gap-2 sm:grid-cols-2">
                  {METHODS.map((m) => (
                    <label
                      key={m.value}
                      aria-label={m.label}
                      className={cn(
                        'flex cursor-pointer gap-2 rounded-md border bg-card p-3 transition-colors',
                        field.state.value === m.value
                          ? 'border-primary ring-1 ring-primary'
                          : 'border-border hover:bg-secondary',
                      )}
                    >
                      <input
                        type="radio"
                        name="account-method"
                        value={m.value}
                        checked={field.state.value === m.value}
                        onChange={() => field.handleChange(m.value)}
                        className="mt-1 accent-primary"
                      />
                      <span className="flex flex-col gap-0.5">
                        <span className="text-control">{m.label}</span>
                        <span className="text-label font-normal text-muted-foreground">
                          {m.hint}
                        </span>
                      </span>
                    </label>
                  ))}
                </div>
              </fieldset>
            )}
          </form.Field>
          <Callout tone="info" icon={ShieldCheck} title="Credentials stay with the CLI">
            They live in the daemon's state directory under accounts/&lt;id&gt;. Amaru keeps only
            the name, runtime and method.
          </Callout>
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <form.Subscribe selector={(s) => [s.canSubmit, s.isSubmitting] as const}>
              {([canSubmit, submitting]) => (
                <Button
                  type="submit"
                  variant="primary"
                  disabled={!canSubmit || submitting || !runtimes.length}
                >
                  {submitting ? <LoaderCircle className="animate-spin" /> : null}
                  Create
                </Button>
              )}
            </form.Subscribe>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
