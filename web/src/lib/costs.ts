// Pure helpers for the Costs page.

import type { Info, ProfileBreakdown } from './api/types'
import { isRepo } from './setup'

/** The Costs page's address: `?project=owner/name`, dropped when it is not a project. */
export function costsSearch(search: Record<string, unknown>): { project?: string } {
  const { project } = search
  return typeof project === 'string' && isRepo(project) ? { project: project.trim() } : {}
}

/** What a By profile row is called. */
export function profileLabel(row: Pick<ProfileBreakdown, 'profile_id' | 'name'>): string {
  if (row.name) return row.name
  if (row.profile_id) return `${row.profile_id} (deleted)`
  return 'No profile'
}

/** The projects to pick from: the configured ones, plus `current` when it is not one of them
 * (a removed project whose costs are still recorded). */
export function projectOptions(info: Pick<Info, 'projects'> | undefined, current?: string) {
  const repos = info?.projects.map((p) => p.repo) ?? []
  return current && !repos.includes(current) ? [...repos, current] : repos
}
