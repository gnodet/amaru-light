import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { Eye, Library, LoaderCircle, Save, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Confirm } from '@/components/app/confirm-button'
import { EmptyState, ErrorState, PageHeader, errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input, Textarea } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { toast } from '@/components/ui/toast'
import { resourceQuery, useDeleteResource, useSaveResource, versionsQuery } from '@/lib/api/queries'
import type { Resource } from '@/lib/api/types'
import { inPrompt, kindLabel, sourceProblem } from '@/lib/agents'
import { relative } from '@/lib/format'
import { Field } from './field'

function Versions({ id, current }: { id: string; current: number }) {
  const versions = useQuery(versionsQuery(id))
  const [shown, setShown] = useState<number | null>(null)
  return (
    <Card className="flex flex-col gap-1 p-5">
      <h2 className="text-subheading">Versions</h2>
      {versions.isPending ? (
        <Skeleton className="h-24" />
      ) : !versions.data ? (
        <ErrorState error={versions.error} retry={() => void versions.refetch()} />
      ) : (
        <ul>
          {versions.data.map((v) => (
            <li key={v.version} className="border-b border-border py-2 last:border-b-0">
              <div className="flex items-center gap-3">
                <span className="flex w-10 shrink-0">
                  <Badge tone={v.version === current ? 'primary' : 'neutral'}>v{v.version}</Badge>
                </span>
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="text-body-sm break-words">{v.note || 'No note'}</span>
                  <span className="text-label font-normal text-muted-foreground">
                    {relative(v.at)}
                  </span>
                </span>
                <Button
                  size="sm"
                  variant="ghost"
                  aria-expanded={shown === v.version}
                  onClick={() => setShown((s) => (s === v.version ? null : v.version))}
                >
                  <Eye />
                  View
                </Button>
              </div>
              {shown === v.version ? (
                <pre className="mt-2 max-h-72 overflow-auto rounded-md border border-border bg-canvas p-3 text-code whitespace-pre-wrap">
                  {v.source ? `Source: ${v.source}\n\n` : ''}
                  {v.content || '(empty)'}
                </pre>
              ) : null}
            </li>
          ))}
        </ul>
      )}
    </Card>
  )
}

function ResourceEditor({ resource: r }: { resource: Resource }) {
  const navigate = useNavigate()
  const save = useSaveResource(r.id)
  const remove = useDeleteResource(r.id)
  const [name, setName] = useState(r.name)
  const [description, setDescription] = useState(r.description)
  const [content, setContent] = useState(r.content)
  const [source, setSource] = useState(r.source ?? '')
  const [note, setNote] = useState('')
  const [refused, setRefused] = useState<string | null>(null)
  const changed = content !== r.content || (source.trim() || null) !== r.source
  const dirty = changed || name !== r.name || description !== r.description
  const nameError = !name.trim() ? 'Enter a name.' : name.trim().length > 80 ? 'At most 80.' : null
  const sourceError = r.kind === 'knowledge' ? sourceProblem(source) : null

  const onSave = () =>
    save.mutate(
      {
        name: name.trim(),
        description: description.trim(),
        content,
        source: r.kind === 'knowledge' ? source.trim() || null : null,
        note: note.trim() || null,
      },
      {
        onSuccess: (saved) =>
          toast.success(
            saved.version > r.version ? `Saved as v${saved.version}` : 'Saved',
            saved.version > r.version ? 'Profiles use it from their next turn.' : undefined,
          ),
        onError: (e) => setRefused(errorText(e)),
      },
    )

  return (
    <>
      <PageHeader
        title={r.name}
        documentTitle={r.name}
        crumbs={[
          { label: 'Agents', to: '/agents' },
          { label: 'Resources', to: '/agents/resources' },
          { label: r.name },
        ]}
        description={`${kindLabel(r.kind)} · version ${r.version} · ${inPrompt(r.kind) ? 'put into the prompt' : 'written to .amaru/context/'}`}
        actions={
          <Button
            variant="primary"
            disabled={!dirty || Boolean(nameError || sourceError) || save.isPending}
            onClick={onSave}
          >
            {save.isPending ? <LoaderCircle className="animate-spin" /> : <Save />}
            {changed ? 'Save version' : 'Save'}
          </Button>
        }
      />
      <div className="flex flex-col gap-6 lg:flex-row lg:items-start">
        <Card className="flex min-w-0 flex-1 flex-col gap-4 p-5">
          <div className="flex flex-col gap-4 md:flex-row">
            <Field id="resource-name" label="Name" error={nameError}>
              <Input
                id="resource-name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                aria-invalid={Boolean(nameError)}
              />
            </Field>
            <Field id="resource-description" label="Description">
              <Input
                id="resource-description"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
              />
            </Field>
          </div>
          {r.kind === 'knowledge' ? (
            <Field
              id="resource-source"
              label="Source"
              hint="A path in the repository or an https:// address."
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
              rows={16}
              className="font-mono text-code"
              value={content}
              onChange={(e) => setContent(e.target.value)}
            />
          </Field>
          <Field
            id="resource-note"
            label="Version note"
            hint="Saved with the new version when the content or source changed."
          >
            <Input
              id="resource-note"
              value={note}
              disabled={!changed}
              onChange={(e) => setNote(e.target.value)}
            />
          </Field>
          {refused ? (
            <p role="alert" className="text-label text-destructive">
              {refused}
            </p>
          ) : null}
        </Card>
        <div className="flex flex-col gap-4 lg:w-96">
          <Versions id={r.id} current={r.version} />
          <Card className="flex flex-col gap-2 p-5">
            <h2 className="text-subheading">Used by</h2>
            <p className="text-body-sm text-muted-foreground">
              {r.used_by.length ? r.used_by.join(', ') : 'No role or profile links it.'}
            </p>
            <div>
              <Confirm
                title={`Delete ${r.name}?`}
                description="Deletes it with every version. A resource a role or profile links cannot be deleted."
                confirm="Delete"
                destructive
                onConfirm={() =>
                  remove.mutate(undefined, {
                    onSuccess: () => {
                      toast.success(`Deleted ${r.name}`)
                      void navigate({ to: '/agents/resources' })
                    },
                    onError: (e) => toast.error(`Could not delete ${r.name}`, errorText(e)),
                  })
                }
                trigger={
                  <Button variant="destructive" size="sm" disabled={remove.isPending}>
                    <Trash2 />
                    Delete
                  </Button>
                }
              />
            </div>
          </Card>
        </div>
      </div>
    </>
  )
}

export function ResourcePage({ id }: { id: string }) {
  const resource = useQuery(resourceQuery(id))
  const crumbs = [
    { label: 'Agents', to: '/agents' },
    { label: 'Resources', to: '/agents/resources' },
    { label: id },
  ]
  if (resource.isPending) {
    return (
      <>
        <PageHeader title="Resource" crumbs={crumbs} />
        <Skeleton className="h-96" />
      </>
    )
  }
  if (!resource.data) {
    const missing = resource.error && 'status' in resource.error && resource.error.status === 404
    return (
      <>
        <PageHeader title={id} crumbs={crumbs} />
        {missing ? (
          <Card>
            <EmptyState icon={Library} title={`No resource ${id}`}>
              <Link to="/agents/resources" className="text-primary hover:underline">
                See the resources
              </Link>
            </EmptyState>
          </Card>
        ) : (
          <ErrorState error={resource.error} retry={() => void resource.refetch()} />
        )}
      </>
    )
  }
  return <ResourceEditor key={`${resource.data.updated_at}`} resource={resource.data} />
}
