import { KEYS, load, save } from '@/lib/storage'

/** An error the daemon answered with, or a failed connection (status 0). */
export class ApiError extends Error {
  readonly status: number

  constructor(status: number, message: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }

  get unauthorized(): boolean {
    return this.status === 401
  }

  get unreachable(): boolean {
    return this.status === 0
  }
}

type Listener = () => void
const authListeners = new Set<Listener>()
const connectionListeners = new Set<(up: boolean) => void>()

/** Called when the daemon asks for a token. */
export function onUnauthorized(listener: Listener): () => void {
  authListeners.add(listener)
  return () => authListeners.delete(listener)
}

/** Called after every request with whether the daemon answered. */
export function onConnection(listener: (up: boolean) => void): () => void {
  connectionListeners.add(listener)
  return () => connectionListeners.delete(listener)
}

function connected(up: boolean) {
  for (const listener of connectionListeners) listener(up)
}

export function token(): string | null {
  return load(KEYS.token)
}

export function setToken(value: string | null): void {
  save(KEYS.token, value && value.trim() ? value.trim() : null)
}

type Method = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'

async function request<T>(
  method: Method,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' }
  const saved = token()
  if (saved) headers.Authorization = `Bearer ${saved}`
  if (method !== 'GET') {
    headers['Content-Type'] = 'application/json'
    // The daemon refuses changes without it (see src/web/mod.rs).
    headers['X-Amaru-Action'] = '1'
  }
  let response: Response
  try {
    response = await fetch(
      path,
      method === 'GET'
        ? { method, headers, signal }
        : { method, headers, signal, body: JSON.stringify(body ?? {}) },
    )
  } catch (error) {
    // Cancelled by the caller: the daemon did not go away.
    if (signal?.aborted) throw error
    connected(false)
    throw new ApiError(0, 'The daemon is not reachable.')
  }
  connected(true)
  if (response.status === 401) {
    for (const listener of authListeners) listener()
    throw new ApiError(401, 'A valid token is required.')
  }
  const data: unknown = await response.json().catch(() => null)
  if (!response.ok) {
    const message =
      data && typeof data === 'object' && 'error' in data && typeof data.error === 'string'
        ? data.error
        : `HTTP ${response.status}`
    throw new ApiError(response.status, message)
  }
  return data as T
}

export const api = {
  get: <T>(path: string, signal?: AbortSignal) => request<T>('GET', path, undefined, signal),
  post: <T>(path: string, body?: unknown) => request<T>('POST', path, body),
  put: <T>(path: string, body?: unknown) => request<T>('PUT', path, body),
  patch: <T>(path: string, body?: unknown) => request<T>('PATCH', path, body),
  delete: <T>(path: string) => request<T>('DELETE', path),
}
