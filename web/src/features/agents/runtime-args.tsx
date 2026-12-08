import { Check, LoaderCircle, Lock } from 'lucide-react'
import { useId, useState } from 'react'
import { errorText } from '@/components/app/page'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Textarea } from '@/components/ui/input'
import { toast } from '@/components/ui/toast'
import { useSaveRuntime } from '@/lib/api/config-queries'
import type { Runtime } from '@/lib/api/types'
import { commandLine } from '@/lib/settings'
import { argsChanged, lines } from '@/lib/setup'

/**
 * The extra arguments a runtime's CLI gets on every turn: editable for a
 * runtime set on the web page, shown for one the daemon file defines.
 */
export function RuntimeArgs({ runtime: r }: { runtime: Runtime }) {
  const id = useId()
  const save = useSaveRuntime(r.name)
  const saved = r.config.args.join('\n')
  const [draft, setDraft] = useState<string | null>(null)
  const text = draft ?? saved
  if (r.source !== 'web') {
    return (
      <div className="flex flex-wrap items-center gap-2 text-label font-normal text-muted-foreground">
        <span>Arguments</span>
        <code className="text-code text-foreground">
          {r.config.args.length ? commandLine(r.config.args) : 'none'}
        </code>
        <Badge tone="muted" title="Defined in the daemon file; change them there.">
          <Lock aria-hidden="true" />
          daemon file
        </Badge>
      </div>
    )
  }
  const submit = () =>
    save.mutate(
      { driver: r.driver, command: r.command, args: lines(text) },
      {
        onSuccess: () => {
          toast.success(`Saved the arguments of ${r.name}`, 'The next turn uses them.')
          setDraft(null)
        },
        onError: (e) => toast.error(`Could not save ${r.name}`, errorText(e)),
      },
    )
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-control">
        Arguments
      </label>
      <Textarea
        id={id}
        rows={2}
        className="font-mono"
        value={text}
        placeholder="--model-flag value"
        aria-describedby={`${id}-hint`}
        onChange={(e) => setDraft(e.target.value)}
      />
      <div className="flex flex-wrap items-center gap-2">
        <p id={`${id}-hint`} className="flex-1 text-label font-normal text-muted-foreground">
          One per line, added to every run of <code className="text-code">{r.command}</code>.
          Environment variables and setup steps stay as they are.
        </p>
        {draft !== null ? (
          <Button size="sm" variant="ghost" onClick={() => setDraft(null)}>
            Discard
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="primary"
          disabled={!argsChanged(saved, text) || save.isPending}
          onClick={submit}
        >
          {save.isPending ? <LoaderCircle className="animate-spin" /> : <Check />}
          Save arguments
        </Button>
      </div>
    </div>
  )
}
