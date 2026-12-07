import type { LucideIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'

/**
 * A drawer over the canvas, from the right. It is not modal: the canvas
 * stays usable, and choosing another node swaps what the drawer shows.
 */
export function Drawer({
  open,
  onClose,
  icon: Icon,
  title,
  description,
  footer,
  children,
}: {
  open: boolean
  onClose: () => void
  icon: LucideIcon
  title: ReactNode
  description: ReactNode
  footer?: ReactNode
  children: ReactNode
}) {
  return (
    <Sheet open={open} onOpenChange={(next) => (next ? null : onClose())} modal={false}>
      <SheetContent
        side="right"
        overlay={false}
        closeLabel="Close the drawer"
        className="top-0 w-full sm:w-[28rem]"
        onInteractOutside={(e) => e.preventDefault()}
        onOpenAutoFocus={(e) => {
          // Focus the drawer, not its first field: typing must not replace a name.
          e.preventDefault()
          ;(e.currentTarget as HTMLElement | null)?.focus()
        }}
      >
        <div className="flex items-start gap-3 border-b border-border px-5 py-4 pr-12">
          <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-secondary text-secondary-foreground">
            <Icon className="size-4" aria-hidden="true" />
          </span>
          <div className="flex min-w-0 flex-col gap-0.5">
            <SheetTitle className="truncate text-subheading">{title}</SheetTitle>
            <SheetDescription className="text-label text-muted-foreground">
              {description}
            </SheetDescription>
          </div>
        </div>
        <div className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto px-5 py-4">
          {children}
        </div>
        {footer ? (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border px-5 py-3">
            {footer}
          </div>
        ) : null}
      </SheetContent>
    </Sheet>
  )
}

/** The problems the checks found on a node or edge. */
export function Problems({ issues }: { issues: string[] }) {
  if (issues.length === 0) return null
  return (
    <ul
      className="flex flex-col gap-1 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-body-sm text-destructive"
      aria-label="Problems"
    >
      {issues.map((m) => (
        <li key={m}>{m}</li>
      ))}
    </ul>
  )
}
