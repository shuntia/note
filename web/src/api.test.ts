import { afterEach, expect, test, vi } from 'vitest'
import { api, ApiError, forgetKept, staleAll } from './api'

afterEach(() => {
  vi.unstubAllGlobals()
  forgetKept()
})

const answering = (...bodies: (unknown | Error)[]) => {
  const fetch = vi.fn(async () => {
    const next = bodies.shift()
    if (next instanceof Error) throw next
    if (typeof next === 'number') return new Response('{}', { status: next })
    return new Response(JSON.stringify(next), { status: 200 })
  })
  vi.stubGlobal('fetch', fetch)
  return fetch
}

test('a surface read is served again until something changes', async () => {
  const fetch = answering({ items: [] }, { items: [{ id: 'a' }] })
  expect(await api.memoryList({})).toEqual({ items: [] })
  expect(await api.memoryList({})).toEqual({ items: [] })
  expect(fetch).toHaveBeenCalledTimes(1)
  staleAll()
  expect(await api.memoryList({})).toEqual({ items: [{ id: 'a' }] })
  expect(fetch).toHaveBeenCalledTimes(2)
})

test('a write makes every kept read stale', async () => {
  const fetch = answering([], {}, [{ id: 1 }])
  await api.tasks()
  await api.patchTask(1, { notes: 'x' })
  expect(await api.tasks()).toEqual([{ id: 1 }])
  expect(fetch).toHaveBeenCalledTimes(3)
})

test('a read that cannot reach the server serves what was kept', async () => {
  answering([{ id: 1 }], new TypeError('offline'), 502)
  await api.goals()
  staleAll()
  expect(await api.goals()).toEqual([{ id: 1 }])
  expect(await api.goals()).toEqual([{ id: 1 }])
})

test('a refusal is not papered over with what was kept', async () => {
  answering([{ id: 1 }], 404)
  await api.goals()
  staleAll()
  await expect(api.goals()).rejects.toBeInstanceOf(ApiError)
})

test('a kept read cannot be changed through what a caller was handed', async () => {
  answering([{ id: 1 }])
  const first = await api.goals()
  first.push({ id: 2 } as never)
  expect(await api.goals()).toEqual([{ id: 1 }])
})

test('a watcher asks the server past what is kept', async () => {
  const fetch = answering({ a: 1 }, { a: 2 })
  await api.settings()
  expect(await api.settings(true)).toEqual({ a: 2 })
  expect(fetch).toHaveBeenCalledTimes(2)
})

test('a memory edit patches the fact and forgetting deletes it', async () => {
  const fetch = vi.fn(async () => new Response(null, { status: 204 }))
  vi.stubGlobal('fetch', fetch)
  await api.memoryEdit('a-b', { summary: 'likes oolong', body: '' })
  await api.memoryForget('a-b')
  const calls = fetch.mock.calls as unknown as [string, RequestInit][]
  expect(calls.map(([path, init]) => [path, init.method])).toEqual([
    ['/api/memory/a-b', 'PATCH'],
    ['/api/memory/a-b', 'DELETE'],
  ])
  expect(JSON.parse(calls[0][1].body as string)).toEqual({ summary: 'likes oolong', body: '' })
})

test('the mic list is read and a client is set by its encoded name', async () => {
  const row = { client: 'web:a/b', kind: 'web', label: 'USB', gain_db: 9, auto: false }
  const fetch = vi.fn(async () => new Response(JSON.stringify({ mics: [row] }), { status: 200 }))
  vi.stubGlobal('fetch', fetch)
  expect(await api.voiceMics()).toEqual({ mics: [row] })
  await api.voiceMicSet('web:a/b', { gain_db: 9 })
  await api.voiceMicSet('element', { auto: true })
  const calls = fetch.mock.calls as unknown as [string, RequestInit | undefined][]
  expect(calls.map(([path, init]) => [path, init?.method ?? 'GET'])).toEqual([
    ['/api/voice/mics', 'GET'],
    ['/api/voice/mics/web%3Aa%2Fb', 'PUT'],
    ['/api/voice/mics/element', 'PUT'],
  ])
  expect(JSON.parse(calls[1][1]?.body as string)).toEqual({ gain_db: 9 })
  expect(JSON.parse(calls[2][1]?.body as string)).toEqual({ auto: true })
})

test('the Matrix switches travel with a settings save', async () => {
  const fetch = vi.fn(async () => new Response('{}', { status: 200 }))
  vi.stubGlobal('fetch', fetch)
  await api.saveSettings({ matrix_send: true, matrix_ping: false })
  const [, init] = fetch.mock.calls[0] as unknown as [string, RequestInit]
  expect(JSON.parse(init.body as string)).toEqual({ matrix_send: true, matrix_ping: false })
})

test('a failed turn carries its reason and, for an admin, the detail', async () => {
  const body = { error: 'AIモデルが見つかりません。', reason: 'model_unavailable', detail: 'status 404: No endpoints found' }
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(body), { status: 502 })))
  const err: unknown = await api.talk('hello').catch((e: unknown) => e)
  expect(err).toBeInstanceOf(ApiError)
  expect(err).toMatchObject({ status: 502, message: body.error, reason: 'model_unavailable', detail: body.detail })
})
