import { describe, expect, it } from 'vitest'
import { selectScreens } from './screen-selection'

const SCREENS = [{ name: 'a' }, { name: 'b' }]

describe('selectScreens', () => {
  it('keeps every screen when SCREENS is unset', () => {
    expect(selectScreens(SCREENS, undefined)).toEqual(SCREENS)
  })

  it('keeps every screen when SCREENS is empty', () => {
    expect(selectScreens(SCREENS, '')).toEqual(SCREENS)
  })

  it('limits the run to the named screens', () => {
    expect(selectScreens(SCREENS, 'b')).toEqual([{ name: 'b' }])
  })

  it('rejects a name that is not a screen', () => {
    expect(() => selectScreens(SCREENS, 'a,c')).toThrow(
      'Unknown screens: c; the screens are in SCREENS.',
    )
  })
})
