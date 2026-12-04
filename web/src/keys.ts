import { useEffect, useState } from 'react'

// Binds are Electron accelerators in one canonical order, so the desktop shell takes them as they are and
// a stored bind compares to a pressed one as a string.
export type WebAction = 'jot'
export type DesktopAction = 'launcher' | 'settings' | 'zoomIn' | 'zoomOut' | 'resetZoom' | 'quit'
export type Binds<A extends string> = Record<A, string | null>

export const WEB_DEFAULTS = { jot: 'N' } as Binds<WebAction>

const cmd = (rest: string) => `CommandOrControl+${rest}`

export const DESKTOP_DEFAULTS: Record<DesktopAction, string> = {
  launcher: cmd('Shift+Space'),
  settings: cmd(','),
  zoomIn: cmd('Plus'),
  zoomOut: cmd('-'),
  resetZoom: cmd('0'),
  quit: cmd('Q'),
}

const STORE_KEY = 'note.keys'
export const KEYS_CHANGED = 'note:keys'

export const isMac = (): boolean => /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent)

const MODIFIERS = ['CommandOrControl', 'Ctrl', 'Super', 'Alt', 'Shift'] as const
type Modifier = (typeof MODIFIERS)[number]

const SAME_KEYS = ['Space', 'Tab', 'Enter', 'Backspace', 'Delete', 'Insert', 'Home', 'End', 'PageUp', 'PageDown']

const CODE_KEYS: Record<string, string> = Object.fromEntries([
  ...SAME_KEYS.map((k) => [k, k]),
  ['NumpadEnter', 'Enter'],
  ['ArrowUp', 'Up'],
  ['ArrowDown', 'Down'],
  ['ArrowLeft', 'Left'],
  ['ArrowRight', 'Right'],
  ['NumpadAdd', 'Plus'],
  ['NumpadSubtract', '-'],
  ['Comma', ','],
  ['Minus', '-'],
  ['Equal', '='],
  ['Period', '.'],
  ['Slash', '/'],
  ['Semicolon', ';'],
  ['Quote', "'"],
  ['BracketLeft', '['],
  ['BracketRight', ']'],
  ['Backslash', '\\'],
  ['Backquote', '`'],
])

const NAMED = new Set(Object.values(CODE_KEYS))

const validKey = (k: string) => /^[A-Z0-9]$/.test(k) || /^F([1-9]|1[0-9]|2[0-4])$/.test(k) || NAMED.has(k)

function keyOf(e: KeyboardEvent): string | null {
  if (/^[a-z]$/i.test(e.key)) return e.key.toUpperCase()
  const c = e.code
  if (/^Key[A-Z]$/.test(c)) return c.slice(3)
  if (/^Digit[0-9]$/.test(c)) return c.slice(5)
  if (/^Numpad[0-9]$/.test(c)) return c.slice(6)
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(c)) return c
  return CODE_KEYS[c] ?? null
}

/** The bind a key press spells, or null while only modifiers are down. */
export function comboOf(e: KeyboardEvent, mac = isMac()): string | null {
  const key = keyOf(e)
  if (!key) return null
  const held: Record<Modifier, boolean> = {
    CommandOrControl: mac ? e.metaKey : e.ctrlKey,
    Ctrl: mac && e.ctrlKey,
    Super: !mac && e.metaKey,
    Alt: e.altKey,
    Shift: e.shiftKey,
  }
  return [...MODIFIERS.filter((m) => held[m]), key].join('+')
}

/** `raw` in canonical order, or null when it is not a bind. */
export function canonical(raw: unknown): string | null {
  if (typeof raw !== 'string' || !raw) return null
  const parts = raw.split('+')
  const key = parts.pop()!
  if (!validKey(key) || parts.some((p) => !(MODIFIERS as readonly string[]).includes(p))) return null
  if (new Set(parts).size !== parts.length) return null
  return [...MODIFIERS.filter((m) => parts.includes(m)), key].join('+')
}

// A bind that holds a command modifier works inside a text field; a bare one would eat typing.
export const chorded = (bind: string): boolean => /(^|\+)(CommandOrControl|Ctrl|Super|Alt)\+/.test(bind)

// Global and menu binds need a chord, or an F key alone.
export const globalOk = (bind: string): boolean => chorded(bind) || /(^|\+)F\d+$/.test(bind)

const SHOWN: Record<string, [string, string]> = {
  CommandOrControl: ['Ctrl', '⌘'],
  Ctrl: ['Ctrl', '⌃'],
  Super: ['Super', '⌘'],
  Alt: ['Alt', '⌥'],
  Shift: ['Shift', '⇧'],
  Up: ['↑', '↑'],
  Down: ['↓', '↓'],
  Left: ['←', '←'],
  Right: ['→', '→'],
  Plus: ['+', '+'],
  Enter: ['Enter', '↩'],
  Backspace: ['Backspace', '⌫'],
}

export function bindLabel(bind: string, mac = isMac()): string {
  const shown = bind.split('+').map((p) => SHOWN[p]?.[mac ? 1 : 0] ?? p)
  return shown.join(mac ? '' : '+')
}

export function typing(el: EventTarget | null): boolean {
  const node = el as HTMLElement | null
  const tag = node?.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || Boolean(node?.isContentEditable)
}

export function webBinds(): Binds<WebAction> {
  let saved: Record<string, unknown> = {}
  try {
    saved = JSON.parse(localStorage.getItem(STORE_KEY) ?? '{}') ?? {}
  } catch {}
  const out = { ...WEB_DEFAULTS }
  for (const action of Object.keys(WEB_DEFAULTS) as WebAction[]) {
    if (!(action in saved)) continue
    out[action] = saved[action] === null ? null : (canonical(saved[action]) ?? WEB_DEFAULTS[action])
  }
  return out
}

export function setWebBind(action: WebAction, bind: string | null): void {
  const next = { ...webBinds(), [action]: bind }
  try {
    localStorage.setItem(STORE_KEY, JSON.stringify(next))
  } catch {}
  window.dispatchEvent(new Event(KEYS_CHANGED))
}

export function useWebBind(action: WebAction): string | null {
  const [bind, setBind] = useState(() => webBinds()[action])
  useEffect(() => {
    const read = () => setBind(webBinds()[action])
    window.addEventListener(KEYS_CHANGED, read)
    window.addEventListener('storage', read)
    return () => {
      window.removeEventListener(KEYS_CHANGED, read)
      window.removeEventListener('storage', read)
    }
  }, [action])
  return bind
}
