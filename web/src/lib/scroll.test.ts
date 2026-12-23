import { describe, expect, it } from 'vitest'
import { hiddenEnds, pageStep, revealLeft } from './scroll'

describe('hiddenEnds', () => {
  it('sees nothing hidden when the content fits', () => {
    expect(hiddenEnds({ left: 0, width: 800, visible: 800 })).toEqual({ start: false, end: false })
  })

  it('sees the end hidden at the start of an overflowing list', () => {
    // The role page's nine tabs at a 1280px window, as the issue measured them.
    expect(hiddenEnds({ left: 0, width: 1061, visible: 945 })).toEqual({ start: false, end: true })
  })

  it('sees both ends hidden in the middle, and only the start at the end', () => {
    expect(hiddenEnds({ left: 50, width: 1061, visible: 945 })).toEqual({ start: true, end: true })
    expect(hiddenEnds({ left: 116, width: 1061, visible: 945 })).toEqual({
      start: true,
      end: false,
    })
  })

  it('ignores the fraction of a pixel zoomed screens report', () => {
    expect(hiddenEnds({ left: 115.6, width: 1061, visible: 945 })).toEqual({
      start: true,
      end: false,
    })
    expect(hiddenEnds({ left: 0.5, width: 1061, visible: 945 }).start).toBe(false)
  })
})

describe('revealLeft', () => {
  const box = { left: 0, width: 1061, visible: 945 }

  it('scrolls a tab past the right edge into view, clear of the fade', () => {
    // The Profiles tab, the last one, ends at the content's end.
    expect(revealLeft(box, 960, 1061, 40)).toBe(116)
    expect(revealLeft(box, 900, 1000, 40)).toBe(95)
  })

  it('scrolls a tab before the left edge into view', () => {
    expect(revealLeft({ ...box, left: 116 }, 0, 100, 40)).toBe(0)
    expect(revealLeft({ ...box, left: 116 }, 120, 200, 40)).toBe(80)
  })

  it('keeps the position when the tab is in view', () => {
    expect(revealLeft({ ...box, left: 50 }, 300, 400, 40)).toBe(50)
  })

  it('never scrolls outside the content', () => {
    expect(revealLeft({ left: 0, width: 500, visible: 500 }, 450, 500, 40)).toBe(0)
  })
})

describe('pageStep', () => {
  it('scrolls most of a view, at least a pixel', () => {
    expect(pageStep(945)).toBe(756)
    expect(pageStep(0)).toBe(1)
  })
})
