// The GitHub instance the daemon works with: github.com, unless the daemon
// file's `github_host` names another one.

/** The instance's web address, without a trailing slash: `https://github.com`. */
export function githubUrl(host: string | undefined): string {
  return `https://${host || 'github.com'}`
}

/** Repository and number of `owner/name#N`, or of an issue or pull request URL on `web`. */
export function parseRef(text: string, web: string): { repo: string; number: number } | null {
  const trimmed = text.trim()
  const prefix = `${web}/`
  let repo: string | undefined
  let num: string | undefined
  if (trimmed.slice(0, prefix.length).toLowerCase() === prefix.toLowerCase()) {
    const url = trimmed.slice(prefix.length).match(/^([^/]+\/[^/]+)\/(?:issues|pull)\/(\d+)/)
    if (!url) return null
    repo = url[1]
    num = url[2]
  } else {
    const idx = trimmed.indexOf('#')
    if (idx < 0) return null
    repo = trimmed.slice(0, idx)
    num = trimmed.slice(idx + 1)
  }
  if (!repo || !num) return null
  const number = Number(num)
  if (!Number.isFinite(number) || number <= 0) return null
  if (repo.split('/').length !== 2) return null
  return { repo, number }
}
