import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, useBlocker, useNavigate } from '@tanstack/react-router'
import { Copy, FileWarning, PencilLine, Rocket, Save } from 'lucide-react'
import { useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { EmptyState, ErrorState, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { useProject } from '@/features/projects/project-context'
import {
  useCreateWorkflow,
  usePublish,
  useSaveDraft,
  workflowQuery,
} from '@/lib/api/workflow-queries'
import type { Workflow, WorkflowVersion } from '@/lib/api/workflow-types'
import { Designer } from './designer'

export interface DesignerSearch {
  v?: number
  node?: string
}

/** The version the page shows: the asked one, else the draft, else the newest. */
function chosenVersion(versions: WorkflowVersion[], flow: Workflow, asked?: number) {
  const by = (v: number | null | undefined) => versions.find((x) => x.version === v)
  return by(asked) ?? by(flow.draft) ?? by(flow.published) ?? versions.at(-1)
}

function VersionSelect({
  versions,
  current,
  onChange,
}: {
  versions: WorkflowVersion[]
  current: number
  onChange: (v: number) => void
}) {
  return (
    <Select value={String(current)} onValueChange={(v) => onChange(Number(v))}>
      <SelectTrigger aria-label="Version" className="h-8 w-auto min-w-36">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {versions.toReversed().map((v) => (
          <SelectItem
            key={v.version}
            value={String(v.version)}
            description={v.published_at ? 'Published' : 'Draft'}
          >
            Version {v.version}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/** Copy a workflow that cannot change, and open the copy. */
function CopyButton({ flow }: { flow: Workflow }) {
  const { project, owner, name } = useProject()
  const navigate = useNavigate()
  const create = useCreateWorkflow()
  const copy = async () => {
    try {
      const { workflow } = await create.mutateAsync({
        name: `${flow.name} copy`,
        description: flow.description,
        repo: project.repo,
        from: flow.id,
      })
      toast.success(`Copied as ${workflow.name}`)
      void navigate({
        to: '/projects/$owner/$name/workflows/$id',
        params: { owner, name, id: workflow.id },
      })
    } catch (error) {
      toast.error('Could not copy the workflow', errorText(error))
    }
  }
  return (
    <Button size="sm" onClick={() => void copy()} disabled={create.isPending}>
      <Copy />
      Copy to edit
    </Button>
  )
}

/** One workflow's graph: drawn, edited as a draft, checked and published. */
export function DesignerPage({
  id,
  version: asked,
  node,
  onSearch,
}: {
  id: string
  version?: number
  node?: string
  onSearch: (next: DesignerSearch) => void
}) {
  const { owner, name } = useProject()
  const detail = useQuery({ ...workflowQuery(id), placeholderData: keepPreviousData })
  const save = useSaveDraft(id)
  const publish = usePublish(id)
  const [dirty, setDirty] = useState(false)
  const [editing, setEditing] = useState(false)

  useBlocker({
    shouldBlockFn: () => !window.confirm('Leave the designer? Your changes are not saved.'),
    enableBeforeUnload: () => dirty,
    disabled: !dirty,
  })

  if (detail.isError) return <ErrorState error={detail.error} retry={() => void detail.refetch()} />
  if (!detail.data) return <Skeleton className="h-[32rem]" />
  const { workflow: flow, versions } = detail.data
  const version = chosenVersion(versions, flow, asked)
  if (!version) {
    return (
      <Card>
        <EmptyState icon={FileWarning} title="This workflow has no versions" />
      </Card>
    )
  }
  const published = version.published_at !== null
  const readOnly = flow.builtin || (published && !editing)

  const saveDraft = async (graph: WorkflowVersion['graph']) => {
    try {
      const saved = await save.mutateAsync({ graph })
      setDirty(false)
      setEditing(false)
      toast.success(
        `Saved draft v${saved.version}`,
        saved.issues.length
          ? `${saved.issues.length} problems to fix before publishing.`
          : 'Ready to publish.',
      )
      if (saved.version !== version.version) onSearch({ v: saved.version })
      return saved
    } catch (error) {
      toast.error('Could not save the draft', errorText(error))
      return null
    }
  }

  const publishDraft = async (graph: WorkflowVersion['graph']) => {
    const draft = dirty ? await saveDraft(graph) : version
    if (!draft) return
    try {
      await publish.mutateAsync(draft.version)
      toast.success(`Published v${draft.version}`, 'New runs use it; running ones keep theirs.')
    } catch (error) {
      toast.error('Not published', errorText(error))
    }
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <Link
            to="/projects/$owner/$name/workflows"
            params={{ owner, name }}
            className="text-label text-muted-foreground hover:text-foreground hover:underline"
          >
            Workflows
          </Link>
          <span className="text-label text-muted-foreground">/</span>
          <h2 className="truncate text-subheading">{flow.name}</h2>
          {flow.builtin ? <Badge tone="neutral">Built-in</Badge> : null}
          {published ? (
            <Badge tone="success">Published</Badge>
          ) : (
            <Badge tone="warning">Draft</Badge>
          )}
          {dirty ? <Badge tone="muted">Unsaved changes</Badge> : null}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <VersionSelect
            versions={versions}
            current={version.version}
            onChange={(v) => {
              setEditing(false)
              onSearch({ v })
            }}
          />
          {flow.builtin ? <CopyButton flow={flow} /> : null}
          {!flow.builtin && readOnly ? (
            flow.draft && flow.draft !== version.version ? (
              <Button size="sm" onClick={() => onSearch({ v: flow.draft ?? undefined })}>
                <PencilLine />
                Open the draft
              </Button>
            ) : (
              <Button size="sm" onClick={() => setEditing(true)}>
                <PencilLine />
                Edit as a new draft
              </Button>
            )
          ) : null}
        </div>
      </div>
      <Designer
        key={`${version.workflow_id}-${version.version}`}
        version={version}
        readOnly={readOnly}
        selected={node}
        onSelect={(next) => onSearch({ v: asked, node: next })}
        onDirty={setDirty}
        renderActions={(graph, problems) =>
          readOnly ? null : (
            <>
              <Button
                size="sm"
                onClick={() => void saveDraft(graph)}
                disabled={save.isPending || (!dirty && !editing)}
              >
                <Save />
                Save draft
              </Button>
              <Confirm
                trigger={
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={problems > 0 || publish.isPending || (published && !dirty)}
                  >
                    <Rocket />
                    Publish
                  </Button>
                }
                title="Publish this version?"
                description="It freezes: new runs use it, runs already going keep the version they started with."
                confirm="Publish"
                cancel="Not yet"
                onConfirm={() => void publishDraft(graph)}
              />
            </>
          )
        }
      />
    </div>
  )
}
