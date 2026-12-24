'use strict'

const TITLE_MAX = 80

/** A ring's details from the page; null for a page that predates the popup and expects the window shown. */
function ringInfo(raw) {
  if (!raw || typeof raw !== 'object') return null
  const title = typeof raw.title === 'string' ? [...raw.title.trim()].slice(0, TITLE_MAX).join('') : ''
  return { title: title || null }
}

const clip = (raw, max) => (typeof raw === 'string' ? [...raw.trim()].slice(0, max).join('') : '')

const NOTICE_TEXT_MAX = 240
const LINE_MAX = 4000
const LINES_MAX = 30

/** A notice the page hands the widget; null when it has nothing to show. */
function widgetNotice(raw) {
  if (!raw || typeof raw !== 'object') return null
  const title = clip(raw.title, TITLE_MAX)
  const body = clip(raw.body, NOTICE_TEXT_MAX)
  if (!title && !body) return null
  return { title, body, thread: Number.isSafeInteger(raw.thread) ? raw.thread : null }
}

/** The thread the widget's chat shows: the latest lines, each Note's or the user's. */
function widgetThread(raw) {
  if (!raw || typeof raw !== 'object' || !Array.isArray(raw.lines)) return null
  const lines = raw.lines
    .filter((l) => l && (l.who === 'me' || l.who === 'note') && typeof l.text === 'string')
    .slice(-LINES_MAX)
    .map((l) => ({ who: l.who, text: clip(l.text, LINE_MAX) }))
    .filter((l) => l.text)
  return { thread: Number.isSafeInteger(raw.thread) ? raw.thread : null, lines, pending: raw.pending === true }
}

function cornerBounds(area, size, margin) {
  return {
    x: Math.round(area.x + area.width - size.width - margin),
    y: Math.round(area.y + margin),
    ...size,
  }
}

const MIC_SETTINGS = {
  darwin: 'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone',
  win32: 'ms-settings:privacy-microphone',
}

const micSettingsUrl = (platform) => MIC_SETTINGS[platform] ?? null

function centered(area, size) {
  return {
    x: Math.round(area.x + (area.width - size.width) / 2),
    y: Math.round(area.y + (area.height - size.height) / 2),
    ...size,
  }
}

const LAUNCHER_HEIGHT = { min: 40, max: 560 }

const launcherHeight = (asked) =>
  Number.isFinite(asked) ? Math.min(LAUNCHER_HEIGHT.max, Math.max(LAUNCHER_HEIGHT.min, Math.ceil(asked))) : LAUNCHER_HEIGHT.min

const ZOOM_MIN = -3
const ZOOM_MAX = 5

const clampZoom = (level) => (Number.isFinite(level) ? Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, level)) : 0)

/** The wanted spellcheck languages the platform has, matched by base language (`ja` takes `ja-JP`). */
function spellLanguages(available, wanted) {
  const picked = []
  for (const want of wanted) {
    const hit = available.find((a) => a === want) ?? available.find((a) => a.split('-')[0] === want.split('-')[0])
    if (hit && !picked.includes(hit)) picked.push(hit)
  }
  return picked
}

// Binds are accelerators in one canonical modifier order, matching what the page records.
const MODIFIERS = ['CommandOrControl', 'Ctrl', 'Super', 'Alt', 'Shift']
const NAMED_KEYS = new Set([
  'Space', 'Tab', 'Enter', 'Backspace', 'Delete', 'Insert', 'Home', 'End', 'PageUp', 'PageDown',
  'Up', 'Down', 'Left', 'Right', 'Plus', ',', '-', '=', '.', '/', ';', "'", '[', ']', '\\', '`',
])

const BIND_DEFAULTS = {
  launcher: 'CommandOrControl+Shift+Space',
  settings: 'CommandOrControl+,',
  zoomIn: 'CommandOrControl+Plus',
  zoomOut: 'CommandOrControl+-',
  resetZoom: 'CommandOrControl+0',
  quit: 'CommandOrControl+Q',
}

/** `raw` as a canonical accelerator a shell bind may take (a chord, or an F key), else null. */
function accelerator(raw) {
  if (typeof raw !== 'string' || !raw) return null
  const parts = raw.split('+')
  const key = parts.pop()
  const fKey = /^F([1-9]|1[0-9]|2[0-4])$/.test(key)
  if (!(/^[A-Z0-9]$/.test(key) || fKey || NAMED_KEYS.has(key))) return null
  if (parts.some((p) => !MODIFIERS.includes(p)) || new Set(parts).size !== parts.length) return null
  if (!fKey && !parts.some((p) => p !== 'Shift')) return null
  return [...MODIFIERS.filter((m) => parts.includes(m)), key].join('+')
}

/** The saved binds over the defaults; null keeps an action unbound. */
function shellBinds(saved) {
  const out = { ...BIND_DEFAULTS }
  if (!saved || typeof saved !== 'object') return out
  for (const action of Object.keys(BIND_DEFAULTS)) {
    if (!(action in saved)) continue
    out[action] = saved[action] === null ? null : accelerator(saved[action]) ?? BIND_DEFAULTS[action]
  }
  return out
}

const SHOWN = { CommandOrControl: ['Ctrl', '⌘'], Ctrl: ['Ctrl', '⌃'], Super: ['Super', '⌘'], Alt: ['Alt', '⌥'], Shift: ['Shift', '⇧'], Plus: ['+', '+'] }

function acceleratorLabel(accel, platform) {
  const mac = platform === 'darwin'
  return accel
    .split('+')
    .map((p) => SHOWN[p]?.[mac ? 1 : 0] ?? p)
    .join(mac ? '' : '+')
}

module.exports = {
  widgetNotice,
  widgetThread,
  BIND_DEFAULTS,
  LAUNCHER_HEIGHT,
  accelerator,
  acceleratorLabel,
  shellBinds,
  centered,
  clampZoom,
  cornerBounds,
  launcherHeight,
  micSettingsUrl,
  ringInfo,
  spellLanguages,
}
