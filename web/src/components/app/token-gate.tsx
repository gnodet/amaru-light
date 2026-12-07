import { useForm } from '@tanstack/react-form'
import { useQueryClient } from '@tanstack/react-query'
import { KeyRound } from 'lucide-react'
import { useEffect, useState, type ReactNode } from 'react'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { onUnauthorized, setToken } from '@/lib/api/client'
import { useDocumentTitle } from '@/lib/use-document-title'

/** Shows the token screen, without the app shell, whenever the daemon asks for a token. */
export function TokenGate({ children }: { children: ReactNode }) {
  const [needed, setNeeded] = useState(false)
  useEffect(() => onUnauthorized(() => setNeeded(true)), [])
  if (needed) return <TokenScreen onDone={() => setNeeded(false)} />
  return children
}

function TokenScreen({ onDone }: { onDone: () => void }) {
  useDocumentTitle('Sign in')
  const client = useQueryClient()
  const form = useForm({
    defaultValues: { token: '' },
    onSubmit: async ({ value }) => {
      setToken(value.token)
      onDone()
      await client.resetQueries()
    },
  })
  return (
    <main className="flex min-h-dvh items-center justify-center bg-background p-4">
      <Card className="w-full max-w-sm p-6">
        <form
          className="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          <div className="flex flex-col items-start gap-3">
            <span className="flex size-10 items-center justify-center rounded-full bg-accent text-accent-foreground">
              <KeyRound className="size-5" aria-hidden="true" />
            </span>
            <h1 className="text-subheading">Sign in</h1>
            <p className="text-body-sm text-muted-foreground">
              This daemon requires the token from <code className="text-code">AMARU_WEB_TOKEN</code>
              . The page keeps it in this browser only.
            </p>
          </div>
          <form.Field
            name="token"
            validators={{
              onSubmit: ({ value }) => (value.trim() ? undefined : 'Enter the token.'),
            }}
          >
            {(field) => (
              <div className="flex flex-col gap-1.5">
                <Label htmlFor={field.name}>Token</Label>
                <Input
                  id={field.name}
                  type="password"
                  autoComplete="current-password"
                  value={field.state.value}
                  onChange={(e) => field.handleChange(e.target.value)}
                  onBlur={field.handleBlur}
                  aria-invalid={field.state.meta.errors.length > 0}
                  aria-describedby={`${field.name}-error`}
                />
                <p id={`${field.name}-error`} className="text-label text-destructive">
                  {field.state.meta.errors.join(' ')}
                </p>
              </div>
            )}
          </form.Field>
          <Button type="submit" variant="primary">
            Continue
          </Button>
        </form>
      </Card>
    </main>
  )
}
