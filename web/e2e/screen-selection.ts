/**
 * Which screens `SCREENS=a,b` keeps, or every one when it is unset or
 * empty — an empty environment variable must not mean "none".
 */
export function selectScreens<T extends { name: string }>(
  screens: T[],
  screensEnv: string | undefined,
): T[] {
  const named = screensEnv?.split(',').filter(Boolean)
  const only = named?.length ? named : undefined
  const unknown = only?.filter((name) => !screens.some((s) => s.name === name)) ?? []
  if (unknown.length) {
    throw new Error(`Unknown screens: ${unknown.join(', ')}; the screens are in SCREENS.`)
  }
  return screens.filter((s) => !only || only.includes(s.name))
}
