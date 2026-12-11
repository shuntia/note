import { expect, test } from 'vitest'
import { doneCount, quickStop, sessionKey, timeByTask, widgetClock, type FocusSession } from './session'

const started = (iso: string, o: Partial<FocusSession> = {}): FocusSession =>
  ({ id: 1, title: 'Read', started_at: iso, paused_at: null, paused_ms: 0, ...o }) as unknown as FocusSession
const at = (iso: string) => Date.parse(iso)

test('a stop inside the first minute discards the session', () => {
  expect(quickStop(started('2026-09-30T12:00:00Z'), at('2026-09-30T12:00:59Z'))).toBe(true)
  expect(quickStop(started('2026-09-30T12:00:00Z'), at('2026-09-30T12:01:00Z'))).toBe(false)
})

test('the minute runs on the wall clock, paused or not', () => {
  const s = started('2026-09-30T12:00:00Z', { paused_at: '2026-09-30T12:00:20Z' })
  expect(quickStop(s, at('2026-09-30T12:03:00Z'))).toBe(false)
})

test('an unreadable start never discards', () => {
  expect(quickStop(started('not a time'), at('2026-09-30T12:00:10Z'))).toBe(false)
})

test('the widget clock times a pomodoro by its phase and a plain session by its plan', () => {
  const pomodoro = started('2026-09-30T12:00:00Z', {
    mode: 'pomodoro', phase: 'break', work_min: 25, break_min: 5,
    phase_started_at: '2026-09-30T12:25:00Z', phase_paused_ms: 1000, planned_min: null, round: 2,
    leaf_title: 'Chapter 3',
  })
  expect(widgetClock(pomodoro, 'elapsed')).toEqual({
    start: at('2026-09-30T12:25:01Z'), total: 300, pomodoro: true, onBreak: true, prefer: 'elapsed', pausedAt: null, workSec: 1500, breakSec: 300,
    title: 'Chapter 3', round: 2, sessionStart: at('2026-09-30T12:00:00Z'),
  })
  const plain = started('2026-09-30T12:00:00Z', { mode: 'single', planned_min: 30, paused_ms: 2000, paused_at: '2026-09-30T12:10:00Z' })
  expect(widgetClock(plain, 'remaining')).toEqual({
    start: at('2026-09-30T12:00:02Z'), total: 1800, pomodoro: false, onBreak: false, prefer: 'remaining', pausedAt: at('2026-09-30T12:10:00Z'), workSec: null, breakSec: null,
    title: 'Read', round: null, sessionStart: at('2026-09-30T12:00:02Z'),
  })
})

const seg = (o: Record<string, unknown>) => ({ id: 1, task_id: null, leaf_id: null, title: 'x', planned_min: null, from_ms: 0, to_ms: null, outcome: null, ...o })

test('the widget times the current task from its segment and the session from its start', () => {
  const s = started('2026-09-30T12:00:00Z', { mode: 'single', planned_min: 15, paused_ms: 5000, task_from_ms: 1_800_000, leaf_id: 7 })
  const c = widgetClock(s, 'elapsed')
  expect(c.start).toBe(at('2026-09-30T12:30:05Z'))
  expect(c.total).toBe(900)
  expect(c.sessionStart).toBe(at('2026-09-30T12:00:05Z'))
})

test('time per task is the sum of its segments, the open one running to now', () => {
  const s = started('2026-09-30T12:00:00Z', {
    paused_at: '2026-09-30T12:40:00Z',
    segments: [
      seg({ id: 1, task_id: 3, leaf_id: 4, from_ms: 0, to_ms: 600_000, outcome: 'done' }),
      seg({ id: 2, task_id: 9, leaf_id: 9, from_ms: 600_000, to_ms: 900_000, outcome: 'moved' }),
      seg({ id: 3, task_id: 3, leaf_id: 4, from_ms: 900_000 }),
    ],
  })
  expect(timeByTask(s)).toEqual(new Map([[4, 600_000 + 1_500_000], [9, 300_000]]))
  expect(doneCount(s)).toBe(1)
  expect(sessionKey(s)).toBe('1@2026-09-30T12:00:00Z#3')
})
