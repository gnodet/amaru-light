import { useForm } from '@tanstack/react-form'
import { useQueryClient } from '@tanstack/react-query'
import { KeyRound, LogOut } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { PageHeader } from '@/components/app/page'
import { THEMES } from '@/components/app/theme-toggle'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Kbd } from '@/components/ui/kbd'
import { Label } from '@/components/ui/label'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { toast } from '@/components/ui/toast'
import { setToken, token } from '@/lib/api/client'
import { useTheme } from '@/lib/theme'
import { PolicyCard, SecretsCard, SourcesCard } from './config-cards'
import { DaemonSettingsCard } from './daemon-settings'

function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="grid gap-1 py-2.5 sm:grid-cols-[12rem_1fr] sm:gap-3">
      <dt className="text-label text-muted-foreground">{name}</dt>
      <dd className="text-body-sm">{children}</dd>
    </div>
  )
}

function Appearance() {
  const { choice, setChoice } = useTheme()
  return (
    <Card>
      <CardHeader>
        <CardTitle>Appearance</CardTitle>
        <CardDescription>Kept in this browser.</CardDescription>
      </CardHeader>
      <CardContent>
        <ToggleGroup
          type="single"
          aria-label="Theme"
          value={choice}
          onValueChange={(value) => {
            const theme = THEMES.find((t) => t.value === value)
            if (theme) setChoice(theme.value)
          }}
          className="grid grid-cols-3 gap-3"
        >
          {THEMES.map(({ value, label, icon: Icon }) => (
            <ToggleGroupItem
              key={value}
              value={value}
              variant="outline"
              size="tile"
              className="flex-col gap-2"
            >
              <Icon className="size-5" aria-hidden="true" />
              {label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </CardContent>
    </Card>
  )
}

function Access() {
  const client = useQueryClient()
  const [saved, setSaved] = useState(Boolean(token()))
  const form = useForm({
    defaultValues: { token: '' },
    onSubmit: async ({ value, formApi }) => {
      setToken(value.token)
      setSaved(Boolean(token()))
      formApi.reset()
      toast.success('Token saved')
      await client.resetQueries()
    },
  })
  return (
    <Card>
      <CardHeader>
        <CardTitle>Access</CardTitle>
        <CardDescription>
          When the daemon runs with <code className="text-code">AMARU_WEB_TOKEN</code>, the page
          sends this token. It stays in this browser.
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        <div className="flex items-center gap-2 text-body-sm">
          <KeyRound className="size-4 text-muted-foreground" aria-hidden="true" />
          {saved ? 'A token is saved.' : 'No token is saved.'}
          {saved ? (
            <Button
              size="sm"
              variant="ghost"
              className="ml-auto"
              onClick={() => {
                setToken(null)
                setSaved(false)
                toast.info('Token removed')
                void client.resetQueries()
              }}
            >
              <LogOut />
              Forget it
            </Button>
          ) : null}
        </div>
        <form
          className="flex flex-col gap-2 sm:flex-row sm:items-end"
          onSubmit={(e) => {
            e.preventDefault()
            void form.handleSubmit()
          }}
        >
          <form.Field
            name="token"
            validators={{
              onSubmit: ({ value }) => (value.trim() ? undefined : 'Enter the token.'),
            }}
          >
            {(field) => (
              <div className="flex flex-1 flex-col gap-1.5">
                <Label htmlFor="settings-token">{saved ? 'Replace the token' : 'Token'}</Label>
                <Input
                  id="settings-token"
                  type="password"
                  autoComplete="off"
                  value={field.state.value}
                  onChange={(e) => field.handleChange(e.target.value)}
                  aria-invalid={field.state.meta.errors.length > 0}
                />
                {field.state.meta.errors.length ? (
                  <p role="alert" className="text-label text-destructive">
                    {field.state.meta.errors.join(' ')}
                  </p>
                ) : null}
              </div>
            )}
          </form.Field>
          <Button type="submit">Save</Button>
        </form>
      </CardContent>
    </Card>
  )
}

function Shortcuts() {
  return (
    <Card>
      <CardHeader>
        <CardTitle>Keyboard</CardTitle>
      </CardHeader>
      <CardContent>
        <dl className="divide-y divide-border">
          <Row name="Search and go anywhere">
            <Kbd>Ctrl</Kbd> <Kbd>K</Kbd>
          </Row>
          <Row name="Send guidance">
            <Kbd>Ctrl</Kbd> <Kbd>Enter</Kbd>
          </Row>
          <Row name="Close a dialog">
            <Kbd>Esc</Kbd>
          </Row>
        </dl>
      </CardContent>
    </Card>
  )
}

export function SettingsPage() {
  return (
    <>
      <PageHeader
        title="Settings"
        description="How this page looks and reaches the daemon, and the daemon's own settings."
      />
      <div className="grid items-start gap-4 xl:grid-cols-2">
        <div className="flex flex-col gap-4">
          <Appearance />
          <Access />
          <Shortcuts />
        </div>
        <div className="flex flex-col gap-4">
          <SourcesCard />
          <PolicyCard />
          <SecretsCard />
          <DaemonSettingsCard />
        </div>
      </div>
    </>
  )
}
