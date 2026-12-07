import { Check, LoaderCircle, RotateCcw, X } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input, Textarea } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { toast } from '@/components/ui/toast'
import { useAnswer, useRetryStep } from '@/lib/api/workflow-queries'
import type { Field, Intervention } from '@/lib/api/workflow-types'

export const ASKS: Record<Intervention['kind'], string> = {
  approval: 'Approval',
  input: 'Input',
  question: 'Questions',
  unblock: 'Stopped',
}

const text = (v: unknown) => (typeof v === 'string' ? v : '')
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : [])

/** Form values as the API wants them: numbers and booleans typed. */
function typed(fields: Field[], values: Record<string, string | boolean>) {
  const out: Record<string, unknown> = {}
  for (const f of fields) {
    const v = values[f.name]
    if (v === undefined || v === '') continue
    out[f.name] = f.type === 'number' ? Number(v) : v
  }
  return out
}

function FieldInput({
  field,
  value,
  onChange,
}: {
  field: Field
  value: string | boolean | undefined
  onChange: (value: string | boolean) => void
}) {
  const id = `answer-${field.name}`
  if (field.type === 'boolean') {
    return (
      <label className="flex items-center justify-between gap-3 text-body-sm">
        <span>
          {field.name}
          {field.description ? (
            <span className="block text-label text-muted-foreground">{field.description}</span>
          ) : null}
        </span>
        <Switch checked={value === true} onCheckedChange={onChange} />
      </label>
    )
  }
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>
        {field.name}
        {field.required ? <span className="text-destructive"> *</span> : null}
      </Label>
      {field.type === 'choice' ? (
        <Select value={typeof value === 'string' ? value : ''} onValueChange={onChange}>
          <SelectTrigger id={id} aria-label={field.name}>
            <SelectValue placeholder="Choose" />
          </SelectTrigger>
          <SelectContent>
            {field.options.map((o) => (
              <SelectItem key={o} value={o}>
                {o}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      ) : (
        <Input
          id={id}
          type={field.type === 'number' ? 'number' : 'text'}
          value={typeof value === 'string' ? value : ''}
          onChange={(e) => onChange(e.target.value)}
        />
      )}
      {field.description ? (
        <p className="text-label text-muted-foreground">{field.description}</p>
      ) : null}
    </div>
  )
}

/** What a person is asked, and the form to answer it. */
export function InterventionForm({ request: i }: { request: Intervention }) {
  const answer = useAnswer()
  const retry = useRetryStep(i.run_id)
  const [comment, setComment] = useState('')
  const [values, setValues] = useState<Record<string, string | boolean>>({})
  const [refused, setRefused] = useState<string | null>(null)
  const fields = list(i.request.fields) as Field[]
  const busy = answer.isPending || retry.isPending

  const send = async (response: Record<string, unknown>) => {
    setRefused(null)
    try {
      await answer.mutateAsync({ id: i.id, response })
      toast.success('Answered', 'The run goes on.')
    } catch (error) {
      setRefused(errorText(error))
    }
  }
  const again = async () => {
    setRefused(null)
    try {
      await retry.mutateAsync(i.step_id)
      toast.success('Running the step again')
    } catch (error) {
      setRefused(errorText(error))
    }
  }

  const missing = fields.some(
    (f) => f.required && f.type !== 'boolean' && !text(values[f.name]).trim(),
  )

  return (
    <section
      aria-label="Waiting for you"
      className="flex flex-col gap-3 rounded-lg border border-warning/40 bg-warning/10 p-4"
    >
      <div className="flex items-center gap-2">
        <Badge tone="warning">{ASKS[i.kind]}</Badge>
        <span className="text-label text-muted-foreground">waiting for you</span>
      </div>
      {text(i.request.prompt) ? <p className="text-body-sm">{text(i.request.prompt)}</p> : null}
      {text(i.request.summary) ? (
        <p className="text-body-sm text-muted-foreground">{text(i.request.summary)}</p>
      ) : null}
      {i.kind === 'unblock' && text(i.request.reason) ? (
        <p className="text-body-sm text-destructive">{text(i.request.reason)}</p>
      ) : null}
      {i.kind === 'question' ? (
        <ol className="flex list-decimal flex-col gap-1 pl-5 text-body-sm">
          {list(i.request.questions).map((q, n) => (
            <li key={n}>{text(q)}</li>
          ))}
        </ol>
      ) : null}
      {i.kind === 'input'
        ? fields.map((f) => (
            <FieldInput
              key={f.name}
              field={f}
              value={values[f.name]}
              onChange={(v) => setValues((all) => ({ ...all, [f.name]: v }))}
            />
          ))
        : null}
      {i.kind === 'approval' || i.kind === 'question' ? (
        <div className="flex flex-col gap-1.5">
          <Label htmlFor={`answer-${i.id}`}>
            {i.kind === 'question' ? 'Your answer' : 'Comment'}
          </Label>
          <Textarea
            id={`answer-${i.id}`}
            rows={3}
            value={comment}
            onChange={(e) => setComment(e.target.value)}
          />
        </div>
      ) : null}
      {refused ? (
        <p role="alert" className="text-label text-destructive">
          {refused}
        </p>
      ) : null}
      <div className="flex flex-wrap justify-end gap-2">
        {busy ? (
          <LoaderCircle className="size-4 animate-spin self-center" aria-hidden="true" />
        ) : null}
        {i.kind === 'approval' ? (
          <>
            <Button
              size="sm"
              variant="destructive"
              disabled={busy}
              onClick={() => void send({ approved: false, comment })}
            >
              <X />
              Reject
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={busy}
              onClick={() => void send({ approved: true, comment })}
            >
              <Check />
              Approve
            </Button>
          </>
        ) : null}
        {i.kind === 'input' ? (
          <Button
            size="sm"
            variant="primary"
            disabled={busy || missing}
            onClick={() => void send({ values: typed(fields, values) })}
          >
            <Check />
            Submit
          </Button>
        ) : null}
        {i.kind === 'question' ? (
          <Button
            size="sm"
            variant="primary"
            disabled={busy || !comment.trim()}
            onClick={() => void send({ answer: comment.trim() })}
          >
            <Check />
            Send answer
          </Button>
        ) : null}
        {i.kind === 'unblock' ? (
          <Button size="sm" variant="primary" disabled={busy} onClick={() => void again()}>
            <RotateCcw />
            Run the step again
          </Button>
        ) : null}
      </div>
    </section>
  )
}
