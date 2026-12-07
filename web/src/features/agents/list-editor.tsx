import { Plus, X } from 'lucide-react'
import { useId, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

/** Edit a list of short texts: Enter or Add appends, × removes. */
export function ListEditor({
  label,
  hint,
  items,
  onChange,
  placeholder,
}: {
  label: string
  hint?: string
  items: string[]
  onChange: (items: string[]) => void
  placeholder?: string
}) {
  const id = useId()
  const [draft, setDraft] = useState('')
  const add = () => {
    if (!draft.trim()) return
    onChange([...items, draft.trim()])
    setDraft('')
  }
  return (
    <fieldset
      className="flex min-w-0 flex-1 flex-col gap-2"
      aria-labelledby={`${id}-label`}
      aria-describedby={hint ? `${id}-hint` : undefined}
    >
      <legend className="mb-2 flex flex-col gap-0.5">
        <span id={`${id}-label`} className="text-label">
          {label}
        </span>
        {hint ? (
          <span id={`${id}-hint`} className="text-label font-normal text-muted-foreground">
            {hint}
          </span>
        ) : null}
      </legend>
      {items.map((item, i) => (
        <div key={i} className="flex gap-2">
          <Input
            value={item}
            aria-label={`${label} ${i + 1}`}
            onChange={(e) => onChange(items.map((v, j) => (j === i ? e.target.value : v)))}
          />
          <div className="flex w-20 shrink-0">
            <Button
              size="icon"
              variant="ghost"
              aria-label={`Remove ${label.toLowerCase()} ${i + 1}`}
              onClick={() => onChange(items.filter((_, j) => j !== i))}
            >
              <X />
            </Button>
          </div>
        </div>
      ))}
      <div className="flex gap-2">
        <Input
          value={draft}
          placeholder={placeholder ?? `Add to ${label.toLowerCase()}`}
          aria-label={`New ${label.toLowerCase()}`}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault()
              add()
            }
          }}
        />
        <Button variant="outline" className="w-20 shrink-0" onClick={add} disabled={!draft.trim()}>
          <Plus />
          Add
        </Button>
      </div>
    </fieldset>
  )
}
