import { ChevronLeft, ChevronRight } from 'lucide-react'
import { Tabs as TabsPrimitive } from 'radix-ui'
import { useLayoutEffect, useRef, useState, type ComponentProps } from 'react'
import { hiddenEnds, pageStep, revealLeft } from '@/lib/scroll'
import { cn } from '@/lib/utils'

export function Tabs({ className, ...props }: ComponentProps<typeof TabsPrimitive.Root>) {
  return (
    <TabsPrimitive.Root
      data-slot="tabs"
      className={cn('flex flex-col gap-5', className)}
      {...props}
    />
  )
}

export function TabsList({ className, ref, ...props }: ComponentProps<typeof TabsPrimitive.List>) {
  const list = useRef<HTMLDivElement | null>(null)
  // The router restores the scroll position of every element that scrolled,
  // by its place in the page, onto whatever element holds that place after a
  // navigation: another page's tab list, after its own reveal. An id of its
  // own for each list, never used again, keeps every list out of that
  // restoration, so that the reveal below decides where a list starts.
  const [restorationId] = useState(() => `tabs-${++lists}`)
  const [hidden, setHidden] = useState({ start: false, end: false })

  useLayoutEffect(() => {
    const el = list.current
    if (!el) return
    const box = () => ({ left: el.scrollLeft, width: el.scrollWidth, visible: el.clientWidth })
    const measure = () => {
      const next = hiddenEnds(box())
      setHidden((prev) => (prev.start === next.start && prev.end === next.end ? prev : next))
    }
    // Bring the selected tab into view, at mount (a tab chosen by the
    // address) and whenever the selection changes, so that it is never
    // selected off-screen.
    const reveal = () => {
      const tab = el.querySelector<HTMLElement>('[role="tab"][data-state="active"]')
      if (!tab) return
      const offset = el.getBoundingClientRect().left - el.scrollLeft
      const rect = tab.getBoundingClientRect()
      el.scrollLeft = revealLeft(box(), rect.left - offset, rect.right - offset, EDGE)
      measure()
    }
    reveal()
    measure()
    el.addEventListener('scroll', measure, { passive: true })
    // Reveal again when the list narrows or the selected tab grows (its
    // count badge arriving with the data), not when another tab changes,
    // which would undo a scroll by hand. A tab already in view keeps the
    // position the user scrolled to.
    const resized = new ResizeObserver((entries) => {
      const active = el.querySelector('[role="tab"][data-state="active"]')
      if (entries.some((e) => e.target === el || e.target === active)) reveal()
    })
    const watch = () => {
      resized.disconnect()
      resized.observe(el)
      for (const tab of el.querySelectorAll('[role="tab"]')) resized.observe(tab)
    }
    watch()
    // Reveal when the selection moves, and watch the tabs that come and go.
    const changed = new MutationObserver((records) => {
      if (records.some((r) => r.type === 'childList' && r.target === el)) watch()
      if (records.some((r) => r.type === 'attributes' && isTab(r.target))) reveal()
    })
    changed.observe(el, { subtree: true, childList: true, attributeFilter: ['data-state'] })
    return () => {
      el.removeEventListener('scroll', measure)
      resized.disconnect()
      changed.disconnect()
    }
  }, [])

  const setRef = (el: HTMLDivElement | null) => {
    list.current = el
    if (typeof ref === 'function') ref(el)
    else if (ref) ref.current = el
  }
  const scroll = (direction: 1 | -1) => {
    const el = list.current
    if (!el) return
    const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    el.scrollBy({ left: direction * pageStep(el.clientWidth), behavior: still ? 'auto' : 'smooth' })
  }

  return (
    <div
      data-slot="tabs-list-frame"
      className={cn('relative flex min-w-0 border-b border-border', className)}
    >
      <TabsPrimitive.List
        ref={setRef}
        data-scroll-restoration-id={restorationId}
        data-slot="tabs-list"
        className="flex w-full min-w-0 [scrollbar-width:none] items-center gap-1 overflow-x-auto [&::-webkit-scrollbar]:hidden"
        {...props}
      />
      {hidden.start ? <EdgeButton side="start" onClick={() => scroll(-1)} /> : null}
      {hidden.end ? <EdgeButton side="end" onClick={() => scroll(1)} /> : null}
    </div>
  )
}

const isTab = (node: Node) => node instanceof Element && node.getAttribute('role') === 'tab'

/** How many tab lists have mounted: the source of their restoration ids. */
let lists = 0

/** Room an edge button covers, kept clear when a tab is brought into view. */
const EDGE = 40

/**
 * Shows that the tab list goes on past an edge, and scrolls it there. Mouse
 * only: keyboard users move between tabs with the arrow keys, and the
 * browser scrolls the focused tab into view.
 */
function EdgeButton({ side, onClick }: { side: 'start' | 'end'; onClick: () => void }) {
  const Icon = side === 'start' ? ChevronLeft : ChevronRight
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-hidden="true"
      data-slot="tabs-list-edge"
      onClick={onClick}
      className={cn(
        'absolute inset-y-0 flex w-10 items-center text-muted-foreground transition-colors duration-(--duration-fast) ease-standard hover:text-foreground [&_svg]:size-4',
        side === 'start'
          ? 'left-0 justify-start bg-linear-to-r from-[var(--tabs-edge,var(--color-background))] from-50% to-transparent pl-1'
          : 'right-0 justify-end bg-linear-to-l from-[var(--tabs-edge,var(--color-background))] from-50% to-transparent pr-1',
      )}
    >
      <Icon />
    </button>
  )
}

export function TabsTrigger({ className, ...props }: ComponentProps<typeof TabsPrimitive.Trigger>) {
  return (
    <TabsPrimitive.Trigger
      data-slot="tabs-trigger"
      className={cn(
        '-mb-px inline-flex h-10 shrink-0 items-center gap-2 border-b-2 border-transparent px-3 text-control whitespace-nowrap text-muted-foreground transition-colors duration-(--duration-fast) ease-standard hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 data-[state=active]:border-primary data-[state=active]:text-foreground [&_svg]:size-4 [&_svg]:shrink-0',
        className,
      )}
      {...props}
    />
  )
}

export function TabsContent({ className, ...props }: ComponentProps<typeof TabsPrimitive.Content>) {
  return (
    <TabsPrimitive.Content
      data-slot="tabs-content"
      className={cn('flex flex-col gap-4 outline-none', className)}
      {...props}
    />
  )
}
