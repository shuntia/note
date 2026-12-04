import { useEffect, useState } from 'react'
import { desktop, type ShellSettings } from '../../desktop'
import { t, type Key } from '../../i18n'
import {
  bindLabel,
  comboOf,
  DESKTOP_DEFAULTS,
  globalOk,
  setWebBind,
  WEB_DEFAULTS,
  webBinds,
  type DesktopAction,
  type WebAction,
} from '../../keys'

type Action = { scope: 'web'; id: WebAction } | { scope: 'desktop'; id: DesktopAction }

const WEB_ROWS: { id: WebAction; key: Key }[] = [{ id: 'jot', key: 'settings.keys.jot' }]

const DESKTOP_ROWS: { id: DesktopAction; key: Key }[] = [
  { id: 'launcher', key: 'settings.computer.launcher' },
  { id: 'settings', key: 'settings.keys.settings' },
  { id: 'zoomIn', key: 'settings.keys.zoomIn' },
  { id: 'zoomOut', key: 'settings.keys.zoomOut' },
  { id: 'resetZoom', key: 'settings.keys.resetZoom' },
  { id: 'quit', key: 'settings.keys.quit' },
]

const same = (a: Action, b: Action) => a.scope === b.scope && a.id === b.id

export function KeysSection() {
  const shell = desktop()
  const [web, setWeb] = useState(webBinds)
  const [shellState, setShellState] = useState<ShellSettings | null>(null)
  const [recording, setRecording] = useState<Action | null>(null)
  const [note, setNote] = useState<{ action: Action; key: Key } | null>(null)

  useEffect(() => {
    if (!shell?.bind) return
    shell.settings?.().then(setShellState).catch(() => {})
  }, [shell])

  const shellBinds = shell?.bind ? shellState?.binds : undefined

  const current = (a: Action): string | null =>
    a.scope === 'web' ? web[a.id] : (shellBinds?.[a.id] ?? null)

  const all = (): Action[] => [
    ...WEB_ROWS.map((r) => ({ scope: 'web' as const, id: r.id })),
    ...(shellBinds ? DESKTOP_ROWS.map((r) => ({ scope: 'desktop' as const, id: r.id })) : []),
  ]

  const write = async (a: Action, bind: string | null): Promise<boolean> => {
    if (a.scope === 'web') {
      setWebBind(a.id, bind)
      setWeb(webBinds())
      return true
    }
    const res = await shell?.bind?.(a.id, bind).catch(() => null)
    if (!res) return false
    setShellState(res.settings)
    return res.ok
  }

  const assign = async (a: Action, bind: string | null) => {
    setNote(null)
    if (bind && a.scope === 'desktop' && !globalOk(bind)) {
      setNote({ action: a, key: 'settings.keys.needsChord' })
      return
    }
    if (!(await write(a, bind))) {
      setNote({ action: a, key: 'settings.keys.taken' })
      return
    }
    if (!bind) return
    for (const other of all()) if (!same(other, a) && current(other) === bind) await write(other, null)
  }

  useEffect(() => {
    if (!recording) return
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault()
      e.stopPropagation()
      const plain = !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey
      if (plain && e.key === 'Escape') return setRecording(null)
      if (plain && (e.key === 'Backspace' || e.key === 'Delete')) {
        setRecording(null)
        void assign(recording, null)
        return
      }
      const combo = comboOf(e)
      if (!combo) return
      setRecording(null)
      void assign(recording, combo)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  })

  const row = (a: Action, label: string, fallback: string | null) => {
    const bind = current(a)
    const live = recording !== null && same(recording, a)
    const taken = a.scope === 'desktop' && a.id === 'launcher' && shellState?.launcherTaken
    const sub = note && same(note.action, a) ? t(note.key) : taken ? t('settings.keys.taken') : undefined
    return (
      <div className="set-row" key={`${a.scope}.${a.id}`}>
        <span className="set-row-body">
          <span className="set-label">{label}</span>
          {sub && <span className="set-sub">{sub}</span>}
        </span>
        {bind !== fallback && !live && (
          <button
            type="button"
            className="keys-reset"
            aria-label={t('settings.keys.reset')}
            title={fallback ? bindLabel(fallback) : undefined}
            onClick={() => void assign(a, fallback)}
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M4 12a8 8 0 1 0 2.3-5.6M4 4v4h4" />
            </svg>
          </button>
        )}
        <button
          type="button"
          className="keys-bind"
          aria-pressed={live}
          aria-label={`${label}: ${live ? t('settings.keys.press') : bind ? bindLabel(bind) : t('settings.keys.none')}`}
          onClick={() => {
            setNote(null)
            setRecording(live ? null : a)
          }}
          onBlur={() => live && setRecording(null)}
        >
          {live ? t('settings.keys.press') : bind ? <kbd>{bindLabel(bind)}</kbd> : '—'}
        </button>
      </div>
    )
  }

  return (
    <div className="set-fold-body keys">
      {WEB_ROWS.map((r) => row({ scope: 'web', id: r.id }, t(r.key), WEB_DEFAULTS[r.id]))}
      {shellBinds && DESKTOP_ROWS.map((r) => row({ scope: 'desktop', id: r.id }, t(r.key), DESKTOP_DEFAULTS[r.id]))}
      <span className="set-sub keys-hint">{t('settings.keys.hint')}</span>
    </div>
  )
}

