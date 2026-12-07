import { useId, type ReactNode } from 'react'
import { Input, Textarea } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'

/** A labelled control with an optional hint under it. */
export function Row({
  label,
  hint,
  children,
  id,
}: {
  label: string
  hint?: ReactNode
  children: ReactNode
  id: string
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint ? <p className="text-label text-muted-foreground">{hint}</p> : null}
    </div>
  )
}

export function TextField({
  label,
  value,
  onChange,
  hint,
  multiline,
  disabled,
  placeholder,
  mono,
}: {
  label: string
  value: string
  onChange: (value: string) => void
  hint?: ReactNode
  multiline?: boolean
  disabled?: boolean
  placeholder?: string
  mono?: boolean
}) {
  const id = useId()
  const props = {
    id,
    value,
    disabled,
    placeholder,
    className: mono ? 'font-mono' : undefined,
  }
  return (
    <Row label={label} hint={hint} id={id}>
      {multiline ? (
        <Textarea {...props} rows={3} onChange={(e) => onChange(e.target.value)} />
      ) : (
        <Input {...props} autoComplete="off" onChange={(e) => onChange(e.target.value)} />
      )}
    </Row>
  )
}

/** A list of short texts, one per line. */
export function LinesField({
  label,
  value,
  onChange,
  hint,
  disabled,
}: {
  label: string
  value: string[] | undefined
  onChange: (value: string[]) => void
  hint?: ReactNode
  disabled?: boolean
}) {
  const id = useId()
  return (
    <Row label={label} hint={hint ?? 'One per line.'} id={id}>
      <Textarea
        id={id}
        rows={3}
        disabled={disabled}
        value={(value ?? []).join('\n')}
        onChange={(e) => onChange(e.target.value.split('\n'))}
        onBlur={(e) =>
          onChange(
            e.target.value
              .split('\n')
              .map((l) => l.trim())
              .filter(Boolean),
          )
        }
      />
    </Row>
  )
}

/** A whole number; empty is `null` when `optional`. */
export function NumberField({
  label,
  value,
  onChange,
  hint,
  disabled,
  min = 0,
  max,
  optional,
}: {
  label: string
  value: number | null | undefined
  onChange: (value: number | null) => void
  hint?: ReactNode
  disabled?: boolean
  min?: number
  max?: number
  optional?: boolean
}) {
  const id = useId()
  return (
    <Row label={label} hint={hint} id={id}>
      <Input
        id={id}
        type="number"
        inputMode="numeric"
        min={min}
        max={max}
        disabled={disabled}
        placeholder={optional ? 'No limit' : undefined}
        value={value ?? ''}
        onChange={(e) => {
          const raw = e.target.value
          if (raw === '') onChange(optional ? null : min)
          else onChange(Math.trunc(Number(raw)))
        }}
      />
    </Row>
  )
}

export function ChoiceField<T extends string>({
  label,
  value,
  onChange,
  options,
  hint,
  disabled,
}: {
  label: string
  value: T
  onChange: (value: T) => void
  options: readonly { value: T; label: string; description?: string }[]
  hint?: ReactNode
  disabled?: boolean
}) {
  const id = useId()
  return (
    <Row label={label} hint={hint} id={id}>
      <Select value={value} onValueChange={(v) => onChange(v as T)} disabled={disabled}>
        <SelectTrigger id={id} aria-label={label}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map((o) => (
            <SelectItem key={o.value} value={o.value} description={o.description}>
              {o.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Row>
  )
}
