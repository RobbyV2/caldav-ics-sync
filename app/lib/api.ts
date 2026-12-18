import createClient from 'openapi-fetch'
import type { components, paths } from './api.gen'

export type { components, operations, paths } from './api.gen'
export type Schemas = components['schemas']
export type Source = Schemas['Source']
export type Destination = Schemas['Destination']
export type OverlapEntry = Schemas['OverlapEntry']
export type DetailedHealthResponse = Schemas['DetailedHealthResponse']
export type ErrorResponse = Schemas['ErrorResponse']

/**
 * Resolves the origin used by `openapi-fetch` (whose paths already include `/api/...`).
 *
 * - `NEXT_PUBLIC_API_URL` set: use it verbatim (trailing slashes stripped), which lets the UI
 *   be pointed at a backend on another origin (allow it there with `CORS_ORIGINS`).
 * - In the browser: empty, so requests stay relative and same-origin.
 * - Otherwise (server-side): the local Rust server.
 */
export function resolveApiOrigin(
  url: string | undefined,
  hasWindow: boolean,
  host?: string,
  port?: string
): string {
  if (url) return url.replace(/\/+$/, '')
  if (hasWindow) return ''
  return `http://${host || '127.0.0.1'}:${port || '6765'}`
}

/**
 * Full `/api` base URL helper (useful for manual fetch calls).
 */
export function resolveApiBase(
  url: string | undefined,
  hasWindow: boolean,
  host?: string,
  port?: string
): string {
  const origin = resolveApiOrigin(url, hasWindow, host, port)
  return `${origin}/api`
}

/**
 * Type-safe client generated from the OpenAPI contract (`crates/api/openapi.json`):
 * paths, path/query parameters, request bodies and responses are all checked at compile time.
 */
export const api = createClient<paths>({
  baseUrl: resolveApiOrigin(
    process.env.NEXT_PUBLIC_API_URL,
    typeof window !== 'undefined',
    process.env.SERVER_HOST,
    process.env.SERVER_PORT
  ),
})

/** Outcome of an API call: `data` on success, otherwise a message fit to show the user. */
export type ApiResult<T> = { data?: T; error?: string }

/** Picks a message out of an error body: `{ message }` (resources), `{ error }` (rate limit), or text. */
export function errorMessage(body: unknown, status: number): string {
  if (typeof body === 'object' && body !== null) {
    for (const key of ['message', 'error'] as const) {
      const value = (body as Record<string, unknown>)[key]
      if (typeof value === 'string' && value) return value
    }
  }
  if (typeof body === 'string' && body.trim()) return body.trim()
  return `HTTP error ${status}`
}

/**
 * Awaits an `openapi-fetch` call and flattens it into an {@link ApiResult}, turning HTTP errors
 * and network failures alike into a message instead of throwing.
 */
export async function call<T>(
  request: Promise<{ data?: T; error?: unknown; response: Response }>
): Promise<ApiResult<T>> {
  try {
    const { data, error, response } = await request
    if (!response.ok || error !== undefined) {
      return { error: errorMessage(error, response.status) }
    }
    return { data }
  } catch (err) {
    return { error: err instanceof Error ? err.message : 'Network error' }
  }
}
