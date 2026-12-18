import {
  Check,
  LoaderCircle,
  MessageCircleQuestionMark,
  OctagonAlert,
  RotateCcw,
  TextCursorInput,
  UserCheck,
  X,
  type LucideIcon,
} from 'lucide-react'
import { useState } from 'react'
import { Markdown } from '@/components/app/markdown'
import { errorText } from '@/components/app/page'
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
import { relative, stamp } from '@/lib/format'
import { useTimeZone } from '@/lib/time-zone'
import { shownItems } from '@/lib/workflows'
import { cn } from '@/lib/utils'

const KIND: Record<Intervention['kind'], { icon: LucideIcon; label: string; tone: string }> = {
  approval: { icon: UserCheck, label: 'Approval', tone: 'text-primary' },
  input: { icon: TextCursorInput, label: 'Input', tone: 'text-info' },
  question: { icon: MessageCircleQuestionMark, label: 'Question', tone: 'text-warning' },
  unblock: { icon: OctagonAlert, label: 'Blocked', tone: 'text-destructive' },
}

/** The card's title: the step's name, and what it does. */
function titleOf(kind: Intervention['kind'], name: string): string {
  if (kind === 'question') return `${name} asks`
  if (kind === 'unblock') return `${name} stopped`
  return name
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

/** Earlier outputs the request shows, such as the upstream drafts of a promotion: read-only. */
function Shown({ request }: { request: Intervention['request'] }) {
  const items = shownItems(request)
  if (items.length === 0) return null
  return (
    <div className="flex flex-col gap-3">
      {items.map((item) => (
        <section
          key={item.path}
          aria-label={item.label}
          className="flex flex-col gap-1.5 rounded-sm border border-border bg-muted p-3"
        >
          <h4
            className="text-caption font-semibold tracking-wide text-muted-foreground uppercase"
            title={item.path}
          >
            {item.label}
          </h4>
          <Markdown className="text-body-sm">{item.text}</Markdown>
        </section>
      ))}
    </div>
  )
}

/** What a person is asked, and the form to answer it. `name` is the step's name. */
export function InterventionForm({ request: i, name }: { request: Intervention; name?: string }) {
  const zone = useTimeZone()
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

  const kind = KIND[i.kind]
  const Icon = kind.icon
  const missing = fields.some(
    (f) => f.required && f.type !== 'boolean' && !text(values[f.name]).trim(),
  )

  return (
    <section
      aria-label={`Waiting for you: ${titleOf(i.kind, name ?? i.node)}`}
      className="flex flex-col gap-3 rounded-md border border-border bg-card p-4"
    >
      <div className="flex items-center gap-2">
        <Icon className={cn('size-4', kind.tone)} aria-hidden="true" />
        <span className={cn('text-caption font-semibold tracking-wide uppercase', kind.tone)}>
          {kind.label}
        </span>
        <span
          className="ml-auto text-label text-muted-foreground"
          title={stamp(i.created_at, zone)}
        >
          {relative(i.created_at)}
        </span>
      </div>
      <h3 className="text-control font-semibold">{titleOf(i.kind, name ?? i.node)}</h3>
      {text(i.request.prompt) ? (
        <Markdown className="text-body-sm text-muted-foreground">{text(i.request.prompt)}</Markdown>
      ) : null}
      {text(i.request.summary) ? (
        <Markdown className="text-body-sm text-muted-foreground">
          {text(i.request.summary)}
        </Markdown>
      ) : null}
      <Shown request={i.request} />
      {i.kind === 'unblock' && text(i.request.reason) ? (
        <Markdown className="text-body-sm text-muted-foreground">{text(i.request.reason)}</Markdown>
      ) : null}
      {i.kind === 'question' ? (
        <ol className="flex list-decimal flex-col gap-1 pl-5 text-body-sm text-muted-foreground">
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
            {i.kind === 'question' ? 'Answer' : 'Comment (optional)'}
          </Label>
          <Textarea
            id={`answer-${i.id}`}
            rows={3}
            placeholder="Tell the agent what to do next…"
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
            Answer
          </Button>
        ) : null}
        {i.kind === 'unblock' ? (
          <Button size="sm" variant="primary" disabled={busy} onClick={() => void again()}>
            <RotateCcw />
            Run again
          </Button>
        ) : null}
      </div>
    </section>
  )
}
