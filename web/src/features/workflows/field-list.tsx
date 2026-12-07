import { Plus, Trash2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import type { Field, FieldType } from '@/lib/api/workflow-types'
import { ChoiceField } from './form-bits'

const TYPES: { value: FieldType; label: string }[] = [
  { value: 'text', label: 'Text' },
  { value: 'number', label: 'Number' },
  { value: 'boolean', label: 'Yes or no' },
  { value: 'choice', label: 'Choice' },
]

const blank = (n: number): Field => ({
  name: `field_${n}`,
  type: 'text',
  description: '',
  required: true,
  options: [],
})

/** Outputs an agent must report, or the fields of a person's form. */
export function FieldList({
  fields,
  onChange,
  what,
  disabled,
}: {
  fields: Field[]
  onChange: (fields: Field[]) => void
  what: 'output' | 'field'
  disabled?: boolean
}) {
  const set = (i: number, next: Partial<Field>) =>
    onChange(fields.map((f, j) => (j === i ? { ...f, ...next } : f)))
  return (
    <div className="flex flex-col gap-3">
      {fields.length === 0 ? (
        <p className="text-body-sm text-muted-foreground">
          {what === 'output'
            ? 'No outputs: conditions can only read this step’s outcome.'
            : 'No fields yet.'}
        </p>
      ) : null}
      {fields.map((f, i) => (
        <div key={i} className="flex flex-col gap-3 rounded-md border border-border p-3">
          <div className="flex items-center gap-2">
            <Input
              aria-label={`Name of ${what} ${i + 1}`}
              className="font-mono"
              value={f.name}
              disabled={disabled}
              onChange={(e) => set(i, { name: e.target.value })}
            />
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={`Remove ${f.name}`}
              disabled={disabled}
              onClick={() => onChange(fields.filter((_, j) => j !== i))}
            >
              <Trash2 />
            </Button>
          </div>
          <Input
            aria-label={`What ${f.name} holds`}
            placeholder="What it holds"
            value={f.description}
            disabled={disabled}
            onChange={(e) => set(i, { description: e.target.value })}
          />
          <div className="grid grid-cols-2 items-end gap-3">
            <ChoiceField
              label="Type"
              value={f.type}
              options={TYPES}
              disabled={disabled}
              onChange={(type) => set(i, { type })}
            />
            <div className="flex h-9 items-center gap-2 text-body-sm">
              <Switch
                id={`required-${what}-${i}`}
                checked={f.required}
                disabled={disabled}
                onCheckedChange={(required) => set(i, { required })}
              />
              <Label htmlFor={`required-${what}-${i}`}>Required</Label>
            </div>
          </div>
          {f.type === 'choice' ? (
            <Input
              aria-label={`Choices of ${f.name}`}
              placeholder="Choices, comma separated"
              defaultValue={f.options.join(', ')}
              disabled={disabled}
              onBlur={(e) =>
                set(i, {
                  options: e.target.value
                    .split(',')
                    .map((o) => o.trim())
                    .filter(Boolean),
                })
              }
            />
          ) : null}
        </div>
      ))}
      <Button
        size="sm"
        variant="ghost"
        className="self-start"
        disabled={disabled}
        onClick={() => onChange([...fields, blank(fields.length + 1)])}
      >
        <Plus />
        Add {what === 'output' ? 'an output' : 'a field'}
      </Button>
    </div>
  )
}
