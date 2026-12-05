import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { launcherShell } from './desktop'
import { t } from './i18n'
import { Jot } from './jot'
import { connectEvents } from './ws'
import './styles/launcher.css'

// The desktop app's launcher window: one jot, floating over everything, whose window follows its height.
// Every opening starts a blank jot with no thread behind it.
export function Launcher({ glass }: { glass: boolean }) {
  const shell = launcherShell()
  const root = useRef<HTMLDivElement>(null)
  const [opening, setOpening] = useState(0)

  useEffect(() => {
    const fresh = () => setOpening((n) => n + 1)
    return shell?.onHidden ? shell.onHidden(fresh) : shell?.onShown(fresh)
  }, [shell])

  useEffect(() => connectEvents(() => {}, () => {}, () => false), [])

  useLayoutEffect(() => {
    document.documentElement.classList.add('launcher-page')
    document.documentElement.dataset.glass = String(glass)
    const el = root.current
    if (!el || !shell) return
    const fit = () => shell.resize(el.getBoundingClientRect().height)
    const watch = new ResizeObserver(fit)
    watch.observe(el)
    fit()
    return () => watch.disconnect()
  }, [shell, glass])

  useEffect(() => {
    const focus = () => root.current?.querySelector('input')?.focus()
    focus()
    const stop = shell?.onShown(focus)
    const escape = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault()
      e.stopPropagation()
      shell?.hide()
    }
    window.addEventListener('keydown', escape, true)
    return () => {
      stop?.()
      window.removeEventListener('keydown', escape, true)
    }
  }, [shell])

  return (
    <div className="launcher" ref={root}>
      <Jot
        key={opening}
        flow
        keepDraft={false}
        placeholder={t('jot.tellNote')}
        openTalk={() => shell?.open(null)}
        openConversation={(id) => shell?.open(id)}
      />
    </div>
  )
}
