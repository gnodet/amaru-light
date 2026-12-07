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
import { Input } from '@/components/ui/input'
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
import { useStartRun, workflowsQuery } from '@/lib/api/workflow-queries'

/** Claim an issue and run a published workflow on it. */
export function StartRunDialog({
  onOpenChange,
  workflow: initial = '',
}: {
  onOpenChange: (open: boolean) => void
  workflow?: string
}) {
  const { project, owner, name } = useProject()
  const navigate = useNavigate()
  const flows = useQuery(workflowsQuery(project.repo))
  const start = useStartRun()
  const published = (flows.data ?? []).filter((f) => f.published && !f.archived)
  const [issue, setIssue] = useState('')
  const [workflow, setWorkflow] = useState(initial)
  const [refused, setRefused] = useState<string | null>(null)
  const chosen = workflow || published[0]?.id || ''

  const submit = async () => {
    const trimmed = issue.trim()
    const reference = /^\d+$/.test(trimmed) ? `${project.repo}#${trimmed}` : trimmed
    try {
      const run = await start.mutateAsync({ issue: reference, workflow: chosen })
      toast.success(`Started run ${run.id}`, `#${run.number} ${run.title}`)
      onOpenChange(false)
      void navigate({
        to: '/projects/$owner/$name/runs/$runId',
        params: { owner, name, runId: run.id },
      })
    } catch (error) {
      setRefused(errorText(error))
    }
  }

  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Run a workflow on an issue</DialogTitle>
          <DialogDescription>
            The daemon claims the issue and runs the workflow's published version.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-5"
          onSubmit={(e) => {
            e.preventDefault()
            void submit()
          }}
        >
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="run-issue">Issue</Label>
            <Input
              id="run-issue"
              autoComplete="off"
              spellCheck={false}
              placeholder={`42 or ${project.repo}#42`}
              className="font-mono"
              value={issue}
              onChange={(e) => {
                setRefused(null)
                setIssue(e.target.value)
              }}
              aria-invalid={refused !== null}
              aria-describedby="run-issue-error"
            />
            <p id="run-issue-error" role="alert" className="text-label text-destructive">
              {refused}
            </p>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="run-workflow">Workflow</Label>
            <Select value={chosen} onValueChange={setWorkflow} disabled={published.length === 0}>
              <SelectTrigger id="run-workflow" aria-label="Workflow">
                <SelectValue placeholder="No published workflow" />
              </SelectTrigger>
              <SelectContent>
                {published.map((f) => (
                  <SelectItem key={f.id} value={f.id} description={`v${f.published}`}>
                    {f.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <DialogFooter>
            <Button onClick={() => onOpenChange(false)}>Cancel</Button>
            <Button
              type="submit"
              variant="primary"
              disabled={!issue.trim() || !chosen || start.isPending}
            >
              {start.isPending ? <LoaderCircle className="animate-spin" /> : null}
              Start run
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
