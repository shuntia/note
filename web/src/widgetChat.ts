import type { NoteDesktop, WidgetChatAsk, WidgetLine } from './desktop'
import type { TalkMessage } from './types'

export const WIDGET_LINES = 30
export const WIDGET_POLL_MS = 1500
export const WIDGET_WAIT_MS = 180_000

export function widgetLines(messages: TalkMessage[]): WidgetLine[] {
  return messages
    .filter((m) => (m.role === 'user' || m.role === 'assistant') && m.content.trim())
    .slice(-WIDGET_LINES)
    .map((m) => ({ who: m.role === 'user' ? 'me' : 'note', text: m.content.trim() }))
}

const said = (messages: TalkMessage[]) => messages.filter((m) => m.role === 'user' && m.content.trim()).length

type Deps = {
  shell: Pick<NoteDesktop, 'onWidgetChat' | 'widgetThread'>
  messages(thread: number): Promise<TalkMessage[]>
  // The thread the chat opens on when nothing named one: the latest.
  latest(): Promise<number | null>
  talk(text: string, thread: number | null): Promise<{ conversation_id: number; pending?: true }>
}

// The page answers the desktop widget's chat with the thread it asks for, and writes what the user says into it.
// A reply that outlasts the request is polled for until it lands.
export function serveWidgetChat({ shell, messages, latest, talk }: Deps): { stop(): void; changed(): void } {
  let thread: number | null = null
  let lines: WidgetLine[] = []
  let pending = false
  let open = false
  let poll: ReturnType<typeof setInterval> | undefined
  let waitUntil = 0
  let mine = 0

  const send = () => shell.widgetThread?.({ thread, lines, pending })

  const settle = () => {
    pending = false
    clearInterval(poll)
    poll = undefined
  }

  const load = async () => {
    if (thread === null) return send()
    let all: TalkMessage[]
    try {
      all = await messages(thread)
    } catch {
      return
    }
    lines = widgetLines(all)
    const answered = lines.at(-1)?.who === 'note' && said(all) >= mine
    if (pending && (answered || Date.now() > waitUntil)) settle()
    send()
  }

  const ask = async (a: WidgetChatAsk) => {
    open = true
    if (a.op === 'open') {
      thread = a.thread ?? (await latest().catch(() => null))
      return load()
    }
    thread = a.thread ?? thread
    lines = [...lines, { who: 'me', text: a.text }]
    pending = true
    send()
    const before = thread === null ? [] : await messages(thread).catch(() => [])
    mine = said(before) + 1
    try {
      const reply = await talk(a.text, thread)
      thread = reply.conversation_id
      if (reply.pending) {
        waitUntil = Date.now() + WIDGET_WAIT_MS
        clearInterval(poll)
        poll = setInterval(() => void load(), WIDGET_POLL_MS)
        return
      }
      settle()
    } catch {
      settle()
    }
    await load()
  }

  const stop = shell.onWidgetChat?.((a) => void ask(a))
  return {
    stop: () => {
      stop?.()
      settle()
    },
    changed: () => {
      if (open && !pending) void load()
    },
  }
}
