import { describe, expect, test } from 'bun:test'
import { call, errorMessage, resolveApiBase, resolveApiOrigin } from '../api'

describe('resolveApiOrigin', () => {
  test('NEXT_PUBLIC_API_URL set, trailing slashes stripped', () => {
    expect(resolveApiOrigin('https://x.com//', false)).toBe('https://x.com')
  })

  test('url wins over window', () => {
    expect(resolveApiOrigin('https://x.com', true)).toBe('https://x.com')
  })

  test('unset with window -> empty (same-origin)', () => {
    expect(resolveApiOrigin(undefined, true)).toBe('')
  })

  test('unset without window -> host/port or defaults', () => {
    expect(resolveApiOrigin(undefined, false, 'srv', '9000')).toBe('http://srv:9000')
    expect(resolveApiOrigin(undefined, false)).toBe('http://127.0.0.1:6765')
    expect(resolveApiOrigin(undefined, false, '', '')).toBe('http://127.0.0.1:6765')
  })

  test('composes with the /api paths the client passes', () => {
    expect(`${resolveApiOrigin(undefined, true)}/api/sources`).toBe('/api/sources')
    expect(`${resolveApiOrigin('https://x.com/', false)}/api/sources`).toBe(
      'https://x.com/api/sources'
    )
  })
})

describe('resolveApiBase', () => {
  test('NEXT_PUBLIC_API_URL set, trailing slashes stripped', () => {
    expect(resolveApiBase('https://x.com//', false)).toBe('https://x.com/api')
  })

  test('unset with window -> relative', () => {
    expect(resolveApiBase(undefined, true)).toBe('/api')
  })

  test('unset without window -> host/port', () => {
    expect(resolveApiBase(undefined, false, 'srv', '9000')).toBe('http://srv:9000/api')
  })
})

describe('errorMessage', () => {
  test('prefers the resource message, then the error field, then text', () => {
    expect(errorMessage({ status: 'error', message: 'Source not found' }, 404)).toBe(
      'Source not found'
    )
    expect(errorMessage({ error: 'Too many requests, retry after 1s' }, 429)).toBe(
      'Too many requests, retry after 1s'
    )
    expect(errorMessage('Unauthorized\n', 401)).toBe('Unauthorized')
  })

  test('falls back to the status code', () => {
    expect(errorMessage(undefined, 502)).toBe('HTTP error 502')
    expect(errorMessage({ message: '' }, 500)).toBe('HTTP error 500')
  })
})

describe('call', () => {
  const response = (status: number) => new Response(null, { status })

  test('passes data through on success', async () => {
    const result = await call(Promise.resolve({ data: { message: 'ok' }, response: response(200) }))
    expect(result).toEqual({ data: { message: 'ok' } })
  })

  test('turns HTTP errors into a message', async () => {
    const result = await call(
      Promise.resolve({ error: { message: 'Source not found' }, response: response(404) })
    )
    expect(result).toEqual({ error: 'Source not found' })
  })

  test('turns network failures into a message', async () => {
    const result = await call(Promise.reject(new TypeError('Failed to fetch')))
    expect(result).toEqual({ error: 'Failed to fetch' })
  })
})
