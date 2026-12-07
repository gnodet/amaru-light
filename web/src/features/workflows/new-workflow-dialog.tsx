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
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { toast } from '@/components/ui/toast'
import { useProject } from '@/features/projects/project-context'
import { useCreateWorkflow } from '@/lib/api/workflow-queries'
import type { Workflow } from '@/lib/api/workflow-types'

/** Create a workflow for the project, as a copy of another's newest version. */
export function NewWorkflowDialog({
  open,
  onOpenChange,
  workflows,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  workflows: Workflow[]
}) {
  const { project, owner, name } = useProject()
  const navigate = useNavigate()
  const create = useCreateWorkflow()
  const [refused, setRefused] = useState<string | null>(null)
  const form = useForm({
    defaultValues: { name: '', description: '', from: 'default' },
    onSubmit: async ({ value, formApi }) => {
      try {
        const { workflow } = await create.mutateAsync({
          name: value.name.trim(),
          description: value.description.trim(),
          repo: project.repo,
          from: value.from,
        })
        toast.success(`Created ${workflow.name}`, 'Its first draft is ready to edit.')
        formApi.reset()
        onOpenChange(false)
        void navigate({
          to: '/projects/$owner/$name/workflows/$id',
          params: { owner, name, id: workflow.id },
        })
      } catch (error) {
        setRefused(errorText(error))
      }
    },
  })

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>New workflow</DialogTitle>
          <DialogDescription>
            It starts as a draft copy of another workflow. Publish it before tickets use it.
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
            name="name"
            validators={{ onChange: ({ value }) => (value.trim() ? undefined : 'Name it.') }}
          >
            {(field) => {
              const errors = [
                ...(field.state.meta.isTouched ? field.state.meta.errors : []),
                ...(refused ? [refused] : []),
              ]
              return (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="wf-name">Name</Label>
                  <Input
                    id="wf-name"
                    autoComplete="off"
                    placeholder="Review flow"
                    value={field.state.value}
                    onChange={(e) => {
                      setRefused(null)
                      field.handleChange(e.target.value)
                    }}
                    onBlur={field.handleBlur}
                    aria-invalid={errors.length > 0}
                    aria-describedby="wf-name-error"
                  />
                  <p id="wf-name-error" role="alert" className="text-label text-destructive">
                    {errors.join(' ')}
                  </p>
                </div>
              )
            }}
          </form.Field>
          <form.Field name="description">
            {(field) => (
              <div className="flex flex-col gap-1.5">
                <Label htmlFor="wf-description">Description</Label>
                <Textarea
                  id="wf-description"
                  rows={2}
                  value={field.state.value}
                  onChange={(e) => field.handleChange(e.target.value)}
                />
              </div>
            )}
          </form.Field>
          <form.Field name="from">
            {(field) => (
              <div className="flex flex-col gap-1.5">
                <Label htmlFor="wf-from">Start from</Label>
                <Select value={field.state.value} onValueChange={field.handleChange}>
                  <SelectTrigger id="wf-from" aria-label="Start from">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {workflows.map((w) => (
                      <SelectItem key={w.id} value={w.id}>
                        {w.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            )}
          </form.Field>
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <form.Subscribe selector={(s) => [s.canSubmit, s.isSubmitting] as const}>
              {([canSubmit, submitting]) => (
                <Button type="submit" variant="primary" disabled={!canSubmit || submitting}>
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
