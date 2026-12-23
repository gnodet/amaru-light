import { X } from 'lucide-react'
import { Dialog as SheetPrimitive } from 'radix-ui'
import type { ComponentProps } from 'react'
import { cn } from '@/lib/utils'
import { overlayClass } from './dialog'

export const Sheet = SheetPrimitive.Root
export const SheetTrigger = SheetPrimitive.Trigger
export const SheetClose = SheetPrimitive.Close
export const SheetTitle = SheetPrimitive.Title
export const SheetDescription = SheetPrimitive.Description

const SIDES = {
  left: 'inset-y-0 left-0 w-72 border-r border-sidebar-border bg-sidebar text-sidebar-foreground data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left',
  right:
    'inset-y-0 right-0 w-[28rem] border-l border-border bg-popover text-popover-foreground [--tabs-edge:var(--color-popover)] data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right',
} as const

/**
 * A panel that slides in: from the left for navigation on small screens,
 * from the right as a drawer over a page. Without `overlay` the page
 * behind it stays usable.
 */
export function SheetContent({
  className,
  children,
  side = 'left',
  overlay = true,
  closeLabel = 'Close navigation',
  ...props
}: ComponentProps<typeof SheetPrimitive.Content> & {
  side?: keyof typeof SIDES
  overlay?: boolean
  closeLabel?: string
}) {
  return (
    <SheetPrimitive.Portal>
      {overlay ? <SheetPrimitive.Overlay className={overlayClass} /> : null}
      <SheetPrimitive.Content
        className={cn(
          'fixed z-50 flex h-full max-w-[85vw] flex-col shadow-lg duration-(--duration-slow) ease-standard data-[state=closed]:animate-out data-[state=open]:animate-in',
          SIDES[side],
          className,
        )}
        {...props}
      >
        {children}
        <SheetPrimitive.Close
          className="absolute top-4 right-4 rounded-sm p-1 text-muted-foreground hover:bg-secondary hover:text-foreground"
          aria-label={closeLabel}
        >
          <X className="size-4" />
        </SheetPrimitive.Close>
      </SheetPrimitive.Content>
    </SheetPrimitive.Portal>
  )
}
