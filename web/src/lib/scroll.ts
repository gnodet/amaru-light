// Arithmetic for horizontal scrollers such as the tab list, kept free of the
// DOM so that it can be tested.

/** A horizontal scroller's position: `scrollLeft`, `scrollWidth`, `clientWidth`. */
export type ScrollBox = { left: number; width: number; visible: number }

/**
 * Which ends of a scroller hide content. Browsers report fractional
 * positions on zoomed or high-density screens, so a pixel of slack is not
 * counted as hidden content.
 */
export function hiddenEnds({ left, width, visible }: ScrollBox): { start: boolean; end: boolean } {
  return { start: left > 1, end: left + visible < width - 1 }
}

/**
 * The `scrollLeft` that brings an item fully into view, `margin` pixels away
 * from the edges so that it is not left under an edge fade. `start` and
 * `end` are the item's edges in the scroller's content, from its left. An
 * item already in view keeps the current position.
 */
export function revealLeft(
  { left, width, visible }: ScrollBox,
  start: number,
  end: number,
  margin = 0,
): number {
  const max = Math.max(0, width - visible)
  const clamp = (n: number) => Math.min(max, Math.max(0, n))
  if (start - margin < left) return clamp(start - margin)
  if (end + margin > left + visible) return clamp(end + margin - visible)
  return left
}

/** How far one press of an edge button scrolls: most of a view, keeping some context. */
export function pageStep(visible: number): number {
  return Math.max(1, Math.round(visible * 0.8))
}
