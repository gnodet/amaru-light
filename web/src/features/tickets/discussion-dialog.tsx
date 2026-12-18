import { useForm } from '@tanstack/react-form'
import { useQuery } from '@tanstack/react-query'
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
import { infoQuery, useStartDiscussion } from '@/lib/api/queries'
import { AgentSelect } from '../agent-select'

/**
 * Start a discussion: a conversation with the agent about a project topic.
 * The daemon creates a discussion ticket and runs the first turn.
 */
export function StartDiscussionDialog({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const navigate = useNavigate()
  const { data: info } = useQuery(infoQuery)
  const start = useStartDiscussion()
  const [refused, setRefused] = useState<string | null>(null)
  const repos = info?.projects.map((p) => p.repo) ?? []
  const options = info?.agent_options ?? []

  const form = useForm({
    defaultValues: { repo: repos[0] ?? '', title: '', topic: '', agent: '' },
    onSubmit: async ({ value, formApi }) => {
      try {
        const result = await start.mutateAsync({
          repo: value.repo,
          title: value.title.trim(),
          topic: value.topic.trim(),
          agent: value.agent || undefined,
        })
        const t = result.ticket
        toast.success(`Started discussion ${t.reference} as ticket ${t.id}`)
        formApi.reset()
        onOpenChange(false)
        void navigate({ to: '/tickets/$id', params: { id: t.id } })
      } catch (error) {
        setRefused(errorText(error))
      }
    },
  })

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>New discussion</DialogTitle>
          <DialogDescription>
            Talk a topic through with the agent before it becomes an issue. No branch or pull
            request — the agent reads the code and replies in the timeline.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-5"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          {repos.length > 1 ? (
            <form.Field name="repo">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="discuss-repo">Project</Label>
                  <Select value={field.state.value} onValueChange={field.handleChange}>
                    <SelectTrigger id="discuss-repo">
                      <SelectValue placeholder="Choose a project" />
                    </SelectTrigger>
                    <SelectContent>
                      {repos.map((repo) => (
                        <SelectItem key={repo} value={repo}>
                          {repo}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
              )}
            </form.Field>
          ) : null}
          <form.Field
            name="title"
            validators={{
              onChange: ({ value }) => (value.trim() ? undefined : 'Give the discussion a title.'),
            }}
          >
            {(field) => {
              const errors = [
                ...(field.state.meta.isTouched ? field.state.meta.errors : []),
                ...(refused ? [refused] : []),
              ]
              return (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="discuss-title">Title</Label>
                  <Input
                    id="discuss-title"
                    autoComplete="off"
                    placeholder="What do you want to think through?"
                    value={field.state.value}
                    onChange={(e) => {
                      setRefused(null)
                      field.handleChange(e.target.value)
                    }}
                    onBlur={field.handleBlur}
                    aria-invalid={errors.length > 0}
                    aria-describedby="discuss-title-error"
                  />
                  <p id="discuss-title-error" role="alert" className="text-label text-destructive">
                    {errors.join(' ')}
                  </p>
                </div>
              )
            }}
          </form.Field>
          <form.Field name="topic">
            {(field) => (
              <div className="flex flex-col gap-1.5">
                <Label htmlFor="discuss-topic">Topic (optional)</Label>
                <Textarea
                  id="discuss-topic"
                  rows={4}
                  placeholder="Add any detail to get the conversation started…"
                  value={field.state.value}
                  onChange={(e) => field.handleChange(e.target.value)}
                />
              </div>
            )}
          </form.Field>
          {options.length > 0 ? (
            <form.Field name="agent">
              {(field) => (
                <div className="flex flex-col gap-1.5">
                  <Label htmlFor="discuss-agent">Agent</Label>
                  <AgentSelect
                    id="discuss-agent"
                    options={options}
                    value={field.state.value}
                    onChange={field.handleChange}
                    label="Agent for the discussion"
                    defaultLabel="Project default"
                  />
                </div>
              )}
            </form.Field>
          ) : null}
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <form.Subscribe selector={(s) => [s.canSubmit, s.isSubmitting] as const}>
              {([canSubmit, submitting]) => (
                <Button
                  type="submit"
                  variant="primary"
                  disabled={!canSubmit || submitting || !repos.length}
                >
                  {submitting ? <LoaderCircle className="animate-spin" /> : null}
                  Start discussion
                </Button>
              )}
            </form.Subscribe>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
