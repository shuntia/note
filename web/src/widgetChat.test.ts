import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { WidgetChatAsk, WidgetThread } from './desktop'
import type { TalkMessage } from './types'
import { serveWidgetChat, WIDGET_POLL_MS, widgetLines } from './widgetChat'

const msg = (id: number, role: TalkMessage['role'], content: string): TalkMessage => ({
  id,
  role,
  content,
  tool_name: null,
  tool_args: null,
  is_error: false,
  created_at: '2026-12-24T00:00:00Z',
  reasoning: null,
  thought_ms: null,
})

let asks: (a: WidgetChatAsk) => void
let sent: WidgetThread[]
let stored: TalkMessage[]
const shell = {
  onWidgetChat: (fn: (a: WidgetChatAsk) => void) => {
    asks = fn
    return () => {}
  },
  widgetThread: (t: WidgetThread) => void sent.push(t),
}

beforeEach(() => {
  vi.useFakeTimers()
  sent = []
  stored = [msg(1, 'assistant', 'Start the essay?'), msg(2, 'tool', '{}'), msg(3, 'user', ' yes '), msg(4, 'assistant', '')]
})

afterEach(() => vi.useRealTimers())

test("the widget sees only Note's and the user's words", () => {
  expect(widgetLines(stored)).toEqual([
    { who: 'note', text: 'Start the essay?' },
    { who: 'me', text: 'yes' },
  ])
})

test('opening with no thread named shows the latest', async () => {
  serveWidgetChat({ shell, messages: async () => stored, latest: async () => 9, talk: vi.fn() })
  asks({ op: 'open', thread: null })
  await vi.runAllTimersAsync()
  expect(sent.at(-1)).toMatchObject({ thread: 9, pending: false, lines: [{ who: 'note' }, { who: 'me' }] })
})

test('a line shows at once and waits until a reply that outlasted the request lands', async () => {
  const talk = vi.fn(async () => ({ conversation_id: 5, pending: true as const }))
  serveWidgetChat({ shell, messages: async () => stored, latest: async () => 5, talk })
  asks({ op: 'send', thread: 5, text: 'on it' })
  expect(sent[0]).toMatchObject({ pending: true, lines: [{ who: 'me', text: 'on it' }] })
  await vi.advanceTimersByTimeAsync(0)
  expect(talk).toHaveBeenCalledWith('on it', 5)

  stored = [...stored, msg(5, 'assistant', 'an older word')]
  await vi.advanceTimersByTimeAsync(WIDGET_POLL_MS)
  expect(sent.at(-1)?.pending, "Note's last word before the line is no reply").toBe(true)

  stored = [...stored, msg(6, 'user', 'on it')]
  await vi.advanceTimersByTimeAsync(WIDGET_POLL_MS)
  expect(sent.at(-1)?.pending).toBe(true)

  stored = [...stored, msg(7, 'assistant', 'Good. Ten minutes.')]
  await vi.advanceTimersByTimeAsync(WIDGET_POLL_MS)
  expect(sent.at(-1)).toMatchObject({ pending: false })
  expect(sent.at(-1)?.lines.at(-1)).toEqual({ who: 'note', text: 'Good. Ten minutes.' })
})

test('changes reach an open chat and nothing before it opens', async () => {
  const served = serveWidgetChat({ shell, messages: async () => stored, latest: async () => 2, talk: vi.fn() })
  served.changed()
  await vi.runAllTimersAsync()
  expect(sent).toEqual([])
  asks({ op: 'open', thread: 2 })
  await vi.runAllTimersAsync()
  served.changed()
  await vi.runAllTimersAsync()
  expect(sent).toHaveLength(2)
})
