import { useForm } from '@tanstack/react-form'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { LoaderCircle } from 'lucide-react'
import { useState } from 'react'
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
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import { errorText } from '@/components/app/page'
import { infoQuery, useClaim } from '@/lib/api/queries'
import { stateLabel } from '@/lib/tickets'
import { AgentSelect } from '../agent-select'

/** Claim an issue: the daemon queues a ticket for it, as `amaru claim` does. */
export function ClaimDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const navigate = useNavigate()
  const { data: info } = useQuery(infoQuery)
  const claim = useClaim()
  const [refused, setRefused] = useState<string | null>(null)
  const form = useForm({
    defaultValues: { issue: '', agent: '', analyze: false },
    onSubmit: async ({ value, formApi }) => {
      try {
        const result = await claim.mutateAsync({
          issue: value.issue.trim(),
          agent: value.agent,
          analyze: value.analyze,
        })
        const t = result.ticket
        if (result.outcome === 'queued') {
          toast.success(`Queued ${t.reference} as ticket ${t.id}`)
        } else {
          toast.info(`${t.reference} already has ticket ${t.id}`, `It is ${stateLabel(t.state)}.`)
        }
        formApi.reset()
        onOpenChange(false)
        void navigate({ to: '/tickets/$id', params: { id: t.id } })
      } catch (error) {
        setRefused(errorText(error))
      }
    },
  })
  const options = info?.agent_options ?? []

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Claim an issue</DialogTitle>
          <DialogDescription>
            The daemon queues a ticket for it and starts when a worker slot is free.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-5"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          <form.Field
            name="issue"
            validators={{
              onChange: ({ value }) =>
                value.trim() ? undefined : 'Enter an issue: owner/name#42, a URL or a Jira key.',
            }}
          >
            {(field) => {
              const errors = [
                ...(field.state.meta.isTouched ? field.state.meta.errors : []),
                ...(refused ? [refused] : []),
              ]
              return (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-issue">Issue</Label>
                  <Input
                    id="claim-issue"
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="owner/name#42, issue URL or Jira key"
                    className="font-mono"
                    value={field.state.value}
                    onChange={(e) => {
                      setRefused(null)
                      field.handleChange(e.target.value)
                    }}
                    onBlur={field.handleBlur}
                    aria-invalid={errors.length > 0}
                    aria-describedby="claim-issue-error"
                  />
                  <p id="claim-issue-error" role="alert" className="text-label text-destructive">
                    {errors.join(' ')}
                  </p>
                </div>
              )
            }}
          </form.Field>
          {options.length > 0 ? (
            <form.Field name="agent">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="claim-agent">Agent</Label>
                  <AgentSelect
                    id="claim-agent"
                    options={options}
                    value={field.state.value}
                    onChange={field.handleChange}
                    label="Agent for the claimed issue"
                    defaultLabel="Project default"
                  />
                </div>
              )}
            </form.Field>
          ) : null}
          <form.Field name="analyze">
            {(field) => (
              <div className="flex items-start justify-between gap-4 rounded-md border border-border p-3">
                <div className="flex flex-col gap-0.5">
                  <Label htmlFor="claim-analyze">Analyze only</Label>
                  <p className="text-label font-normal text-muted-foreground">
                    The agent studies the issue and posts its analysis as a comment, without
                    changing code.
                  </p>
                </div>
                <Switch
                  id="claim-analyze"
                  checked={field.state.value}
                  onCheckedChange={field.handleChange}
                />
              </div>
            )}
          </form.Field>
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <form.Subscribe selector={(s) => [s.canSubmit, s.isSubmitting] as const}>
              {([canSubmit, submitting]) => (
                <Button type="submit" variant="primary" disabled={!canSubmit || submitting}>
                  {submitting ? <LoaderCircle className="animate-spin" /> : null}
                  Claim
                </Button>
              )}
            </form.Subscribe>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
