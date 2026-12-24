import {
  Component,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from 'react'
import { flushSync } from 'react-dom'
import { api, ApiError, forgetKept, setOnUnauthorized, staleAll } from './api'
import type { CallOpen } from './call/CallView'
import { primeAudio } from './call/prime'
import { chunk, whenIdle } from './chunk'
import { trailing } from './coalesce'
import { notice } from './call/tones'
import { desktop, noticesOn, ringable, systemNotice } from './desktop'
import { serveWidgetChat } from './widgetChat'
import { takeMe } from './early'
import { Jot } from './jot'
import { useMedia } from './hooks'
import { drafting, watchIdle } from './homeward'
import { scrollToY } from './homeMotion'
import { glide, lift, viewIn, viewOut } from './motion-gsap'
import { reducedMotion } from './motion'
import { NavIcon } from './navicon'
import { OutageBanner } from './outages'
import { prefsFrom, readPrefs, writePrefs } from './prefs'
import { startPresence } from './presence'
import { readSession, stillEnding, widgetClock, writeSession, type FocusSession } from './session'
import { notify, Toaster, type ToastAction } from './toast'
import type { NowNoticeItem } from './nownotice'
import type { Me, SessionStart } from './types'
import { finishTask, Home, stopSession } from './views/Home'
import { connectEvents, onCallFrame } from './ws'
import { deviceZone, zoneChange } from './zone'
import './styles/shell.css'
import { adoptLanguage, t, type Key } from './i18n'

export type { ToastAction }

const Admin = chunk(() => import('./views/Admin').then((m) => m.Admin))
const Memory = chunk(() => import('./views/Memory').then((m) => m.Memory))
const Onboarding = chunk(() => import('./views/Onboarding').then((m) => m.Onboarding))
const Settings = chunk(() => import('./views/Settings').then((m) => m.Settings))
const Talk = chunk(() => import('./views/Talk').then((m) => m.Talk))
const Tasks = chunk(() => import('./views/Tasks').then((m) => m.Tasks))
const HOMEWARD_MS = 2 * 60_000

const CallView = chunk(() => import('./call/CallView').then((m) => m.CallView))

// `admin` is reached from Settings only, so it never joins NAV.
type Tab = 'today' | 'tasks' | 'chat' | 'memory' | 'settings' | 'admin'

const CHUNKS: Partial<Record<Tab, { preload: () => Promise<unknown>; ready: () => boolean }>> = {
  tasks: Tasks,
  chat: Talk,
  memory: Memory,
  settings: Settings,
  admin: Admin,
}

// The deep link a push notification carries; the id of the thread it names.
function conversationOf(url: string): number | null {
  const hash = url.startsWith('#') ? url : new URL(url, location.href).hash
  const match = /^#\/chat\/(\d+)$/.exec(hash)
  return match ? Number(match[1]) : null
}

// `refresh` is a counter views key on or depend on to refetch; `onChanged` bumps it.
export type ViewProps = {
  notify: (msg: string, action?: ToastAction) => void
  refresh: number
  onChanged: () => void
  // Switches to Talk on a new conversation with this text waiting in the composer.
  openTalk: (draft: string) => void
  // Switches to Talk landing on a thread that already exists.
  openConversation: (id: number) => void
  // Opens a focus session on the server and lands on Home, which paints it.
  openNow: (fields: SessionStart) => void
}

type NavTab = Exclude<Tab, 'admin'>

// On a phone Today sits in the middle of the bar, under the thumb.
const PHONE_ORDER: NavTab[] = ['tasks', 'chat', 'today', 'memory', 'settings']

const NAV: { id: NavTab; label: Key }[] = [
  { id: 'today', label: 'nav.today' },
  { id: 'tasks', label: 'nav.tasks' },
  { id: 'chat', label: 'nav.chat' },
  { id: 'memory', label: 'nav.memory' },
  { id: 'settings', label: 'nav.settings' },
]

// A view on screen. A turn keeps the one being replaced alive under its own id until
// it has faded, so nothing in it is torn down mid-transition.
type Layer = { id: number; tab: Tab }

let noticeSeq = 0

export function App() {
  // undefined = session check in flight; null = signed out
  const [me, setMe] = useState<Me | null | undefined>(undefined)
  // What one account read is never served to the next.
  useEffect(() => {
    if (me === null) forgetKept()
  }, [me])
  const [layer, setLayer] = useState<Layer>({ id: 0, tab: 'today' })
  const [leaving, setLeaving] = useState<Layer | null>(null)
  // true from the moment a turn starts until the arriving layer has settled
  const [turning, setTurning] = useState(false)
  const [refresh, setRefresh] = useState(0)
  const [talkPrefill, setTalkPrefill] = useState<string | null>(null)
  // A thread to land on, with a nonce so the same thread can be asked for twice.
  const [talkOpen, setTalkOpen] = useState<{ id: number; at: number } | null>(null)
  const [nowNotice, setNowNotice] = useState<NowNoticeItem | null>(null)
  // The cache is what the first paint draws; the server answers a moment later.
  const [session, setSession] = useState<FocusSession | null>(readSession)
  const mobile = useMedia('(max-width: 767.98px)')

  const tab = layer.tab
  const tabNow = useRef(tab)
  tabNow.current = tab
  const here = useRef(layer)
  here.current = layer
  const layerEls = useRef(new Map<number, HTMLElement>())
  const turn = useRef(0)
  const asked = useRef(0)

  // The outgoing view is held where it is while the arriving one takes the layout,
  // and the page starts at the top again.
  const turnTo = useCallback((next: Tab) => {
    const from = here.current
    if (next === from.tab) return
    const id = turn.current + 1
    turn.current = id
    const el = layerEls.current.get(from.id)
    if (!el || reducedMotion()) {
      setLeaving(null)
      setTurning(false)
      setLayer({ id, tab: next })
      window.scrollTo(0, 0)
      return
    }
    // Home pins the page as it scrolls, and lets go before its layer is lifted. The
    // spacer that pin held leaves the page with it, so the scroll follows it down and
    // what is on screen stays where it was; the reset is then the arriving view's.
    const tall = document.documentElement.scrollHeight
    const y = window.scrollY
    flushSync(() => setTurning(true))
    const shed = tall - document.documentElement.scrollHeight
    if (shed > 0) window.scrollTo(0, Math.max(0, y - shed))
    lift(el)
    window.scrollTo(0, 0)
    setLeaving(from)
    setLayer({ id, tab: next })
  }, [])

  // Every way into a view goes through here. A view whose code has not arrived yet
  // is waited for, so no turn shows an empty layer; only the latest ask turns.
  const go = useCallback((next: Tab) => {
    const ask = ++asked.current
    const code = CHUNKS[next]
    if (!code || code.ready()) return turnTo(next)
    code.preload().then(
      () => ask === asked.current && turnTo(next),
      () => navigator.onLine && location.reload(),
    )
  }, [turnTo])
  const [settingsFold, setSettingsFold] = useState<string | null>(null)
  const openKey = useCallback(() => {
    setSettingsFold('key')
    go('settings')
  }, [go])

  useLayoutEffect(() => {
    if (!leaving) return
    const id = turn.current
    const mine = () => turn.current === id
    viewOut(layerEls.current.get(leaving.id), () => mine() && setLeaving(null))
    viewIn(layerEls.current.get(layer.id), () => mine() && setTurning(false))
  }, [leaving, layer])

  const onChanged = useMemo(() => {
    const bump = trailing(() => setRefresh((n) => n + 1), 80)
    return () => {
      staleAll()
      bump()
    }
  }, [])

  const openTalk = useCallback(
    (draft: string) => {
      setTalkPrefill(draft)
      go('chat')
    },
    [go],
  )

  const openConversation = useCallback(
    (id: number) => {
      setTalkOpen({ id, at: Date.now() })
      go('chat')
    },
    [go],
  )

  const [call, setCall] = useState<CallOpen | null>(null)
  const [micBlocked, setMicBlocked] = useState(false)
  const startCall = useCallback((conversationId: number | null) => {
    primeAudio()
    setCall({ conversationId, ring: null, at: Date.now() })
  }, [])
  // The thread the call talked in opens with its transcript.
  const endCall = useCallback(
    (conversationId: number | null) => {
      setCall(null)
      if (conversationId !== null) openConversation(conversationId)
      else onChanged()
    },
    [openConversation, onChanged],
  )
  const blockMic = useCallback(() => setMicBlocked(true), [])

  useEffect(() => {
    if (!me?.voice) return
    CallView.preload().catch(() => {})
    return onCallFrame((f) => {
      if (f.type !== 'incoming' || !ringable()) return
      setCall((c) => c ?? { conversationId: f.conversation_id, ring: f.ring, at: Date.now() })
    })
  }, [me])

  // The desktop app's menu asks for a view or a thread by path, `settings` or `chat/<id>`.
  useEffect(() => {
    if (!me) return
    return desktop()?.onOpen?.((path) => {
      const id = conversationOf(`#/${path}`)
      if (id !== null) openConversation(id)
      else if (NAV.some((n) => n.id === path)) go(path as NavTab)
    })
  }, [me, go, openConversation])

  // `#/chat/<id>` in the address bar, at load or from a notification, and the
  // same route handed over by the service worker when a tab is already open.
  useEffect(() => {
    if (!me) return
    const fromHash = () => {
      const id = conversationOf(location.hash)
      if (id === null) return
      history.replaceState(null, '', location.pathname + location.search)
      openConversation(id)
    }
    const fromWorker = (e: MessageEvent) => {
      const data: unknown = e.data
      if (typeof data !== 'object' || data === null) return
      const { type, url } = data as { type?: unknown; url?: unknown }
      if (type !== 'open' || typeof url !== 'string') return
      const id = conversationOf(url)
      if (id !== null) openConversation(id)
    }
    fromHash()
    window.addEventListener('hashchange', fromHash)
    navigator.serviceWorker?.addEventListener('message', fromWorker)
    return () => {
      window.removeEventListener('hashchange', fromHash)
      navigator.serviceWorker?.removeEventListener('message', fromWorker)
    }
  }, [me, openConversation])

  const putSession = useCallback((s: FocusSession | null) => {
    setSession(s)
    writeSession(s)
  }, [])

  // `/api/sessions/open` is the truth: on load, on everything the server says it
  // decided, and whenever the tab is looked at again.
  const syncSession = useCallback(() => {
    api
      .openWorkSession()
      .then((open) => {
        if (open && stillEnding(open.id)) return
        putSession(open)
      })
      .catch(() => {})
  }, [putSession])

  useEffect(() => {
    if (!me) return
    syncSession()
  }, [me, refresh, syncSession])

  useEffect(() => {
    if (!me) return
    window.addEventListener('focus', syncSession)
    return () => window.removeEventListener('focus', syncSession)
  }, [me, syncSession])

  const sessionNow = useRef(session)
  sessionNow.current = session

  // A session takes the screen from wherever it was started, so Today comes with it.
  // One already running keeps its clock and rests its pointer on the new task.
  const startSession = useCallback(
    async (fields: SessionStart) => {
      go('today')
      const open = sessionNow.current
      try {
        putSession(await (open ? api.pointWorkSession(open.id, fields) : api.startWorkSession(fields)))
      } catch {
        notify(t('session.startFailed'))
      }
    },
    [go, putSession],
  )
  const openNow = useCallback((fields: SessionStart) => void startSession(fields), [startSession])

  useEffect(() => {
    desktop()?.widgetClock?.(session ? widgetClock(session, readPrefs().counter) : null)
  }, [session])

  const widgetChat = useRef<{ changed(): void } | null>(null)
  useEffect(() => {
    const shell = desktop()
    if (!me || !shell?.onWidgetChat) return
    const served = serveWidgetChat({
      shell,
      messages: api.conversationMessages,
      latest: async () => {
        const all = await api.conversations()
        return all.reduce<(typeof all)[number] | null>((a, c) => (!a || c.updated_at > a.updated_at ? c : a), null)?.id ?? null
      },
      talk: async (text, thread) => {
        const reply = await api.talk(text, thread ?? undefined)
        onChanged()
        return reply
      },
    })
    widgetChat.current = served
    return () => {
      widgetChat.current = null
      served.stop()
    }
  }, [me, onChanged])

  useEffect(
    () =>
      desktop()?.onWidgetAction?.((action) => {
        const s = sessionNow.current
        if (!s) return
        if (action === 'stop') return stopSession(s, putSession, onChanged, notify)
        if (action === 'done') return void finishTask(s, putSession, onChanged, notify)
        const call =
          action === 'pause' ? api.pauseWorkSession : action === 'resume' ? api.resumeWorkSession : api.skipBreak
        call(s.id)
          .then(putSession)
          .catch(() => notify(t('common.unreachable')))
      }),
    [putSession, onChanged],
  )

  // Desktop rests the top bar and its jot for as long as a session runs.
  useEffect(() => {
    document.documentElement.classList.toggle('in-session', session !== null)
  }, [session])

  useEffect(() => {
    setOnUnauthorized(() => setMe(null))
  }, [])

  useEffect(() => {
    takeMe()
      .then(setMe)
      .catch(() => setMe(null))
  }, [])

  useEffect(() => {
    if (!me) return
    return whenIdle(() => {
      for (const code of [Tasks, Talk, Memory, Settings, Admin]) code.preload().catch(() => {})
    })
  }, [me])

  useEffect(() => {
    if (!me) return
    api.settings()
      .then((s) => {
        writePrefs(prefsFrom(s))
        if (adoptLanguage(s.language)) location.reload()
      })
      .catch(() => {})
  }, [me])

  useEffect(() => {
    if (!me || me.onboarding) return
    let busy = false
    const check = async () => {
      if (busy) return
      busy = true
      try {
        const change = zoneChange(await api.settings(), deviceZone())
        if (!change) return
        await api.saveSettings({ timezone: change.to })
        onChanged()
        notify(t('zone.follows', { zone: change.to.replace(/_/g, ' ') }), {
          label: t('toast.undo'),
          windowMs: 8000,
          run: () =>
            void api
              .saveSettings({ timezone: change.from, timezone_auto: false })
              .then(onChanged, () => notify(t('toast.undoFailed'))),
        })
      } catch {
        // The next focus tries again.
      } finally {
        busy = false
      }
    }
    void check()
    window.addEventListener('focus', check)
    return () => window.removeEventListener('focus', check)
  }, [me, onChanged])

  // Left alone, the app goes back to Now.
  useEffect(() => {
    if (!me || call) return
    return watchIdle(document, HOMEWARD_MS, () => {
      if (drafting(document.activeElement)) return
      if (tabNow.current !== 'today') go('today')
      else if (window.scrollY > 0) scrollToY(0)
    })
  }, [me, call, go])

  useEffect(() => {
    if (!me) return
    return startPresence({
      ping: () => void api.presence().catch(() => {}),
      target: window,
      visible: () => !document.hidden,
      now: Date.now,
    })
  }, [me])

  useEffect(() => {
    if (!me) return
    return connectEvents((ev) => {
      const shell = desktop()
      if (shell && noticesOn()) {
        notice()
        const thread = ev.conversation_id
        const fallback = () => systemNotice(ev.title, ev.body, thread === null ? undefined : () => openConversation(thread))
        if (shell.widgetNotice) void shell.widgetNotice({ title: ev.title, body: ev.body, thread }).then((shown) => shown || fallback(), fallback)
        else fallback()
      }
      widgetChat.current?.changed()
      // A check-in (it carries its event) or an urgent ask has its question waiting in
      // the thread: it sits under the Now arc, with a toast to reach it from
      // anywhere else; a session's notices are toasts over whatever is open.
      const text = ev.body ? `${ev.title} — ${ev.body}` : ev.title
      const thread = ev.conversation_id
      if (thread !== null && (ev.event_id !== null || ev.urgency === 'high')) {
        const item = { id: ++noticeSeq, title: ev.title, body: ev.body, conversationId: thread }
        setNowNotice(item)
        desktop()?.attention?.()
        if (tabNow.current !== 'today') {
          notify(text, {
            label: t('nowNotice.open'),
            run: () => {
              setNowNotice((n) => (n === item ? null : n))
              openConversation(thread)
            },
          })
        }
      } else if (!ev.shown_in_app) notify(text)
      onChanged()
    }, () => {
      onChanged()
      widgetChat.current?.changed()
    })
  }, [me, onChanged, openConversation])

  if (me === undefined) return null
  if (me === null) return <Login onSignedIn={setMe} />
  if (me.onboarding)
    return (
      <>
        <Suspense fallback={null}>
          <Onboarding.View me={me} notify={notify} onDone={() => setMe({ ...me, onboarding: false })} />
        </Suspense>
        <Toaster actions={false} />
      </>
    )

  const views: ViewProps = {
    notify,
    refresh,
    onChanged,
    openTalk,
    openConversation,
    openNow,
  }

  const current: NavTab = tab === 'admin' ? 'settings' : tab

  const viewOf = (of: Tab): ReactNode => {
    if (of === 'today')
      return (
        <Home
          session={session}
          setSession={putSession}
          notify={notify}
          onChanged={onChanged}
          refresh={refresh}
          openNow={openNow}
          openTalk={openTalk}
          openConversation={openConversation}
          mobile={mobile}
          armed={!turning}
          notice={nowNotice}
          onNoticeOpen={(n) => {
            setNowNotice(null)
            openConversation(n.conversationId)
          }}
          onNoticeDismiss={() => setNowNotice(null)}
        />
      )
    if (of === 'tasks')
      return (
        <Tasks.View
          {...views}
          session={session}
          finishNow={() => {
            const s = sessionNow.current
            if (s) void finishTask(s, putSession, onChanged, notify)
          }}
        />
      )
    if (of === 'chat')
      return (
        <Talk.View
          {...views}
          prefill={talkPrefill}
          onPrefilled={() => setTalkPrefill(null)}
          open={talkOpen}
          onOpened={() => setTalkOpen(null)}
          session={session}
          goHome={() => go('today')}
          onCall={me.voice ? startCall : undefined}
          micBlocked={micBlocked}
        />
      )
    if (of === 'memory') return <Memory.View {...views} />
    if (of === 'settings')
      return (
        <Settings.View
          me={me}
          {...views}
          onSignedOut={() => setMe(null)}
          openAdmin={() => go('admin')}
          opening={settingsFold}
          onOpened={() => setSettingsFold(null)}
        />
      )
    return <Admin.View me={me} notify={notify} onBack={() => go('settings')} />
  }

  const layers = leaving ? [leaving, layer] : [layer]

  return (
    <div className="shell">
      {!mobile && (
        <header className="topbar">
          <span className="brand">{t('app.name')}</span>
          <Rail kind="topnav" current={current} go={go} />
          <Jot openTalk={openTalk} openConversation={openConversation} tab={tab} />
        </header>
      )}
      <OutageBanner refresh={refresh} openKey={openKey} />
      {layers.map((l) => (
        <main
          key={l.id}
          ref={(el) => {
            if (el) layerEls.current.set(l.id, el)
            else layerEls.current.delete(l.id)
          }}
          className={[
            'view',
            l.tab === 'chat' ? 'view-talk' : '',
            l.tab === 'today' ? 'view-home' : '',
            l === leaving ? 'leaving' : '',
          ]
            .filter(Boolean)
            .join(' ')}
          aria-hidden={l === leaving || undefined}
        >
          <ViewGuard>
            <Suspense fallback={null}>{viewOf(l.tab)}</Suspense>
          </ViewGuard>
        </main>
      ))}
      {mobile && <PhoneBar current={current} go={go} tab={tab} inSession={session !== null} />}
      <Toaster aboveTabs={mobile} />
      {call && (
        <Suspense fallback={null}>
          <CallView.View key={call.at} call={call} onClose={endCall} onMicBlocked={blockMic} />
        </Suspense>
      )}
    </div>
  )
}

// A view that throws while rendering takes down only itself, not the shell around it.
class ViewGuard extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  render() {
    if (!this.state.failed) return this.props.children
    return (
      <p className="view-failed" role="alert">
        {t('common.failed')}{' '}
        <button type="button" onClick={() => this.setState({ failed: false })}>
          {t('common.retry')}
        </button>
      </p>
    )
  }
}

function PhoneBar({
  current,
  go,
  tab,
  inSession,
}: {
  current: NavTab
  go: (t: NavTab) => void
  tab: Tab
  inSession: boolean
}) {
  // The phone's bar rests on Today once the hand has been still a while; any touch
  // anywhere brings it back. In a session Today's own idle takes the bar away instead.
  const [rested, setRested] = useState(false)
  useEffect(() => {
    setRested(false)
    if (tab !== 'today' || inSession) return
    let timer = 0
    const wake = () => {
      setRested(false)
      window.clearTimeout(timer)
      timer = window.setTimeout(() => setRested(true), 4000)
    }
    wake()
    document.addEventListener('pointerdown', wake)
    return () => {
      window.clearTimeout(timer)
      document.removeEventListener('pointerdown', wake)
    }
  }, [tab, inSession])

  // While the phone's keyboard is up for the chat composer, the bar steps aside.
  const [typing, setTyping] = useState(false)
  useEffect(() => {
    const composing = (el: EventTarget | null) => el instanceof HTMLTextAreaElement && el.closest('.chat-compose') !== null
    const onIn = (e: FocusEvent) => setTyping(composing(e.target))
    const onOut = (e: FocusEvent) => setTyping(composing(e.relatedTarget))
    setTyping(composing(document.activeElement))
    document.addEventListener('focusin', onIn)
    document.addEventListener('focusout', onOut)
    return () => {
      document.removeEventListener('focusin', onIn)
      document.removeEventListener('focusout', onOut)
    }
  }, [])

  return (
    <>
      <Rail kind="tabs" current={current} go={go} away={rested || typing} />
      <div className={`handle${rested ? ' on' : ''}`} aria-hidden="true" />
    </>
  )
}

// The bar of views, with the mark behind the current one travelling to whichever is
// chosen next; `tabs` carries icons and sits at the foot of a phone.
function Rail({
  kind,
  current,
  go,
  away = false,
}: {
  kind: 'topnav' | 'tabs'
  current: NavTab
  go: (t: NavTab) => void
  away?: boolean
}) {
  const nav = useRef<HTMLElement>(null)
  const mark = useRef<HTMLSpanElement>(null)
  const placed = useRef(false)

  useLayoutEffect(() => {
    const root = nav.current
    if (!root) return
    const inset = kind === 'tabs' ? 10 : 0
    const put = (animate: boolean) => {
      const on = root.querySelector<HTMLElement>('button[aria-current="true"]')
      if (!on) return
      glide(mark.current, { x: on.offsetLeft + inset, width: on.offsetWidth - inset * 2 }, animate)
    }
    put(placed.current)
    placed.current = true
    const ro = new ResizeObserver(() => put(false))
    ro.observe(root)
    return () => ro.disconnect()
  }, [kind, current])

  return (
    <nav ref={nav} className={`${kind}${away ? ' away' : ''}`} aria-label={t('nav.views')}>
      <span className="nav-glide" aria-hidden="true" ref={mark} />
      {kind === 'tabs'
        ? PHONE_ORDER.map((id) => NAV.find((item) => item.id === id)!).map((item) => (
            <button key={item.id} aria-current={current === item.id} aria-label={t(item.label)} onClick={() => go(item.id)}>
              <NavIcon id={item.id} />
            </button>
          ))
        : NAV.map((item) => (
            <button key={item.id} aria-current={current === item.id} onClick={() => go(item.id)}>
              {t(item.label)}
            </button>
          ))}
    </nav>
  )
}

function Login({ onSignedIn }: { onSignedIn: (me: Me) => void }) {
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const submit = async (e: FormEvent) => {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      await api.login(username, password)
      onSignedIn(await api.me())
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setError(t('login.wrong'))
      } else if (err instanceof ApiError && err.status === 429) {
        setError(t('login.throttled'))
      } else {
        setError(t('login.failed'))
      }
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="login">
      <h1>{t('app.name')}</h1>
      <form onSubmit={submit}>
        <div className="field">
          <input
            placeholder={t('login.username')}
            autoComplete="username"
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </div>
        <div className="field">
          <input
            type="password"
            placeholder={t('login.password')}
            autoComplete="current-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </div>
        {error && <p role="alert">{error}</p>}
        <button className="primary" disabled={busy || !username || !password}>
          {t('login.signIn')}
        </button>
      </form>
    </div>
  )
}
