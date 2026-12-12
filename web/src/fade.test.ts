import { expect, test } from 'vitest'
import { makeFade } from './fade'

function fakeClock() {
  let now = 0
  let next = 1
  const timers = new Map<number, { at: number; fn: () => void }>()
  return {
    clock: {
      now: () => now,
      set: (fn: () => void, ms: number) => {
        timers.set(next, { at: now + ms, fn })
        return next++
      },
      clear: (id: number) => void timers.delete(id),
    },
    advance(ms: number) {
      now += ms
      for (const [id, t] of [...timers]) {
        if (t.at <= now) {
          timers.delete(id)
          t.fn()
        }
      }
    },
  }
}

test('an unattended notice goes once its time in view has run out', () => {
  const c = fakeClock()
  let gone = 0
  makeFade(30_000, () => gone++, c.clock)
  c.advance(29_999)
  expect(gone).toBe(0)
  c.advance(1)
  expect(gone).toBe(1)
})

test('hovering, or the page out of view, holds the countdown where it stands', () => {
  const c = fakeClock()
  let gone = 0
  const fade = makeFade(30_000, () => gone++, c.clock)
  c.advance(10_000)
  fade.hold(true)
  c.advance(60_000)
  fade.hold(false)
  fade.view(false)
  c.advance(60_000)
  fade.view(true)
  c.advance(19_999)
  expect(gone).toBe(0)
  c.advance(1)
  expect(gone).toBe(1)
})

test('a stopped fade never fires', () => {
  const c = fakeClock()
  let gone = 0
  makeFade(1000, () => gone++, c.clock).stop()
  c.advance(5000)
  expect(gone).toBe(0)
})
