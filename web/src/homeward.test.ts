import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { watchIdle } from './homeward'

beforeEach(() => vi.useFakeTimers())
afterEach(() => vi.useRealTimers())

test('idle fires once the wait passes untouched, and input restarts it', () => {
  const target = new EventTarget()
  const idle = vi.fn()
  const stop = watchIdle(target, 1000, idle)
  vi.advanceTimersByTime(900)
  target.dispatchEvent(new Event('pointerdown'))
  vi.advanceTimersByTime(900)
  expect(idle).not.toHaveBeenCalled()
  vi.advanceTimersByTime(100)
  expect(idle).toHaveBeenCalledTimes(1)
  stop()
  vi.advanceTimersByTime(5000)
  expect(idle).toHaveBeenCalledTimes(1)
})

