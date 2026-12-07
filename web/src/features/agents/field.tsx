import type { ReactNode } from 'react'
import { Label } from '@/components/ui/label'

/** A labelled form control with its hint and error under it. */
export function Field({
  id,
  label,
  hint,
  error,
  children,
}: {
  id: string
  label: ReactNode
  hint?: ReactNode
  error?: string | null
  children: ReactNode
}) {
  return (
    <div className="flex min-w-0 flex-1 flex-col gap-1.5">
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint && !error ? (
        <p id={`${id}-hint`} className="text-label font-normal text-muted-foreground">
          {hint}
        </p>
      ) : null}
      {error ? (
        <p id={`${id}-error`} role="alert" className="text-label text-destructive">
          {error}
        </p>
      ) : null}
    </div>
  )
}

/** The first error of a react-form field once touched, else the server's. */
export function fieldError(
  meta: { isTouched: boolean; errors: unknown[] },
  server?: string | null,
): string | null {
  const own = meta.isTouched ? meta.errors.filter(Boolean).map(String) : []
  return own[0] ?? server ?? null
}
