import { gsap } from 'gsap'
import { ScrollTrigger } from 'gsap/ScrollTrigger'
import {
  Fragment,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as KeyEvent,
  type PointerEvent as PointEvent,
  type WheelEvent as WheelEv,
} from 'react'
import { api, ApiError } from '../api'
import { hintShown, hintUsed, railX, sessionFor, slotAfter, withoutCategory, workTime } from '../circle'
import { briefSeen, markBriefSeen } from '../brief'
import { BriefSheet } from '../briefSheet'
import { latest, quiet } from '../coalesce'
import type { ToastAction } from '../app'
import { DayLine as DayLineView, minutesOf } from '../dayline'
import { eventFacts, nextUp } from '../events'
import * as fx from '../fx'
import { arcPath, Circle, Gauge, STROKE, VB, type ArcLine } from '../gauge'
import { makeHold } from '../held'
import { Jot } from '../jot'
import { clampStops, clearTimeline, scrollReveal, scrollToY, scrub, travel, type Timeline, type Trigger } from '../homeMotion'
import { reducedMotion, useReducedMotion } from '../motion'
import { rise } from '../motion-gsap'
import { NowCounter } from '../nowcounter'
import { NowNotice, type NowNoticeItem } from '../nownotice'
import { Overflow, type OverflowItem } from '../overflow'
import { readPrefs } from '../prefs'
import { dayLineEnd, workDate, workMinutes } from '../workday'
import { eventLabel } from '../receipts'
import {
  effectiveStart,
  isPaused,
  markEnding,
  pausedAt,
  phaseStart,
  plannedSec,
  quickStop,
  sessionKey as keyOf,
  doneCount,
  openSegment,
  taskElapsedSec,
  taskStart,
  type FocusSession,
} from '../session'
import { reuse, useSameArray, useStableCallback } from '../stable'
import { Tick } from '../tick'
import { findNode } from '../tree'
import type { DayView, PlanEvent, QueueEntry, QueueReason, SessionPhase, SessionStart, TaskNode, TaskNotify } from '../types'
import { Urgent } from '../urgent'
import { capped } from '../wave'
import { CalendarSection as CalendarView } from './Calendar'
import '../styles/home-motion.css'
import { t, type Key } from '../i18n'

// Home redraws every second for its clock; these redraw only when what they show changes.
const DayLine = memo(DayLineView)
const CalendarSection = memo(CalendarView)

const LATER_MINUTES = [5, 10, 15, 30, 60]
const laterLabel = (m: number) => (m < 60 ? t('time.minutes', { n: m }) : t('time.hours', { n: m / 60 }))
const ROUTINE_MIN = 15
const PIN_MOBILE = 520
const PIN_DESKTOP = 600
const IDLE_MS = 2000
const WAKE_MS = 200
const WAKE_EVENTS = ['mousemove', 'wheel', 'keydown', 'touchstart', 'pointerdown', 'scroll', 'focusin'] as const

// Drop has no server-side reversal, so the request waits out the undo window.
const dropHold = makeHold<number>()
const stopHold = makeHold<FocusSession>()

// Stopping takes finishing's path: the face clears at once and the end waits out the undo window.
export function stopSession(
  s: FocusSession,
  put: (s: FocusSession | null) => void,
  changed: () => void,
  say: (text: string, action?: ToastAction) => void,
) {
  const discard = quickStop(s, Date.now())
  markEnding(s.id)
  stopHold.start(s, () => {
    const settled = () => {
      markEnding(null)
      changed()
    }
    api.endWorkSession(s.id, 'stopped', discard).then(settled, settled)
  })
  put(null)
  changed()
  say(t('session.stopped'), {
    label: t('toast.undo'),
    run: () => {
      if (!stopHold.cancel(s)) return
      markEnding(null)
      put(s)
    },
  })
}

// Done is the server's: the task is finished and the pointer moves on to the
// next on the same clock; Undo asks the server to take that back.
export function finishTask(
  s: FocusSession,
  put: (s: FocusSession | null) => void,
  changed: () => void,
  say: (text: string, action?: ToastAction) => void,
): Promise<void> {
  return api.doneWorkSession(s.id).then(
    (next) => {
      put(next)
      changed()
      say(t('toast.done'), {
        label: t('toast.undo'),
        run: () => {
          api.undoWorkSession(next.id).then(
            (back) => {
              put(back)
              changed()
            },
            () => say(t('toast.undoFailed')),
          )
        },
      })
    },
    () => say(t('session.saveFailed')),
  )
}

const clamp = (v: number) => Math.min(1, Math.max(0, v))

// A size in pixels at 1440x900, read through the viewport's own scale.
const u = (px: number) => `calc(${px} * var(--u))`

// "Leave them" is the user's answer for the rest of that day, and only on this device.
const LEFT_KEY = 'note.close-day-left'
const TICK_SETTLE_MS = 800

function leftToday(): boolean {
  try {
    return localStorage.getItem(LEFT_KEY) === todayIso()
  } catch {
    return false
  }
}

// A leaf below the session's task, named with the node it hangs from; null when
// the task is its own leaf. A session kept from an older build may lack the path.
function leafOf(s: FocusSession): { name: string; of: string } | null {
  const path = s.leaf_path ?? []
  return path.length > 1 ? { name: s.leaf_title ?? path[path.length - 1], of: path[path.length - 2] } : null
}

// The same for a queue entry: its leaf, under the node the leaf hangs from.
function entryLeaf(e: QueueEntry): { name: string; of: string } | null {
  return e.leaf && e.path.length > 1 ? { name: e.leaf.title, of: e.path[e.path.length - 2] } : null
}

// A discarded session's id can be handed out again, so its start tells the two apart.

const HINTED_KEY = 'note.hints.session.last'

function lastHinted(): string | null {
  try {
    return localStorage.getItem(HINTED_KEY)
  } catch {
    return null
  }
}

function markHinted(key: string): void {
  try {
    localStorage.setItem(HINTED_KEY, key)
  } catch {
    // storage blocked; the hint may count this session again after a reload
  }
}

const firstLine = (text: string) => text.split('\n').map((l) => l.trim()).find(Boolean) ?? ''

const hairline = (reason?: QueueReason) =>
  reason === 'overdue' ? 'rose' : reason === 'urgent' || reason === 'due_soon' ? 'sun' : null

// What a block laid for the task does when it starts.
const ANNOUNCE: { id: TaskNotify; label: Key }[] = [
  { id: 'none', label: 'announce.none' },
  { id: 'chat', label: 'announce.chat' },
  { id: 'notify', label: 'announce.notify' },
]

function nowMinutes(): number {
  return Math.floor(workMinutes(new Date(), readPrefs().dayEnd))
}

function todayIso(): string {
  return workDate(new Date(), readPrefs().dayEnd)
}

// What the row is called: a block laid for a task carries the task's own name, and
// a block laid for one of its steps is named after the step, the task behind it.

function rowParts(ev: PlanEvent): { name: string; of: string | null } {
  if (!ev.task) return { name: eventLabel(ev.kind), of: null }
  const title = withoutCategory(ev.task.title, ev.task.category)
  if (ev.task.step) return { name: ev.task.step, of: title }
  return { name: title, of: null }
}

function minutesOfDayNow(): number {
  return workMinutes(new Date(), readPrefs().dayEnd)
}

function actionMessage(err: unknown): string {
  if (err instanceof ApiError) {
    if (err.status === 409) return t('block.settled')
    if (err.status === 404) return t('block.gone')
  }
  return t('common.failed')
}

// Where the wait started: the end of the last settled routine before now, else 06:00.
function waitStart(events: PlanEvent[], now: number): number {
  const ended = events
    .filter((ev) => ev.status === 'done' || ev.status === 'dropped')
    .map((ev) => minutesOf(ev.end_wall_time ?? ev.wall_time))
    .filter((m) => m <= now)
  return ended.length ? Math.max(...ended) : 6 * 60
}

// Text the morph can carry word by word.
function Atoms({ text }: { text: string }) {
  return (
    <span className="atoms">
      {text
        .split(/\s+/)
        .filter(Boolean)
        .map((w, i) => (
          <Fragment key={i}>
            {i > 0 && ' '}
            <span className="atom">{w}</span>
          </Fragment>
        ))}
    </span>
  )
}

// After two idle seconds the desktop dims its top bar and a session keeps only its
// timer and its words (the CSS reads `html.idle`); any sign of a hand brings
// everything back, over WAKE_MS while `html.waking` is set.
function useIdle(on: boolean) {
  useEffect(() => {
    if (!on) return
    const root = document.documentElement
    let timer = 0
    let fade = 0
    const wake = () => {
      if (root.classList.contains('idle')) {
        root.classList.add('waking')
        window.clearTimeout(fade)
        fade = window.setTimeout(() => root.classList.remove('waking'), WAKE_MS)
      }
      root.classList.remove('idle')
      window.clearTimeout(timer)
      timer = window.setTimeout(() => root.classList.add('idle'), IDLE_MS)
    }
    for (const ev of WAKE_EVENTS) addEventListener(ev, wake, { passive: true })
    wake()
    return () => {
      window.clearTimeout(timer)
      window.clearTimeout(fade)
      root.classList.remove('idle', 'waking')
      for (const ev of WAKE_EVENTS) removeEventListener(ev, wake)
    }
  }, [on])
}

// React's handlers run before the window's wake listener, so this still reads the
// state the gesture began in.
const asleep = () => document.documentElement.classList.contains('idle')

const isTyping = (target: EventTarget | null) => {
  const el = target as HTMLElement | null
  const tag = el?.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || !!el?.isContentEditable
}

export function Home({
  session,
  setSession,
  notify,
  onChanged,
  refresh,
  openNow,
  openTalk,
  openConversation,
  mobile,
  armed,
  notice,
  onNoticeOpen,
  onNoticeDismiss,
}: {
  session: FocusSession | null
  setSession: (s: FocusSession | null) => void
  notify: (msg: string, action?: ToastAction) => void
  onChanged: () => void
  refresh: number
  openNow: (fields: SessionStart) => void
  openTalk: (draft: string) => void
  openConversation: (id: number) => void
  mobile: boolean
  // The shell holds the pin off while a view transition is under way: the layer is
  // transformed then, which no fixed position inside it would survive.
  armed: boolean
  notice: NowNoticeItem | null
  onNoticeOpen: (n: NowNoticeItem) => void
  onNoticeDismiss: () => void
}) {
  const [day, setDay] = useState<DayView | null>(null)
  // the queue's first task, for when the plan has nothing left; undefined until read
  const [upNext, setUpNext] = useState<QueueEntry | null | undefined>(undefined)
  const [beat, tick] = useState(0)
  const [pending, setPending] = useState(false)
  const [left, setLeft] = useState(leftToday)
  // From leaving one session for a slot of the strip until the next arrives, the
  // face holds on to the one left behind and shows only slots.
  const [landing, setLanding] = useState<FocusSession | null>(null)
  const shown = session ?? landing
  const inSession = shown !== null
  const prefs = readPrefs()
  const motion = !useReducedMotion()
  useIdle(!mobile || inSession)

  const newest = useState(() => latest<DayView>())[0]
  const writes = useRef(0)
  const load = useCallback(() => {
    const date = todayIso()
    newest(api.day(date))
      .then((d) => d && writes.current === 0 && setDay((was) => reuse(was, d)))
      .catch(() =>
        setDay({ date, items: [], events: [], calendar: [], free: [], quiet_now: null, history: [] }),
      )
    api.candidates(1).then(
      (items) => setUpNext(items[0] ?? null),
      () => setUpNext(null),
    )
  }, [newest])
  useEffect(load, [load, refresh])
  // Blocks ticked done here read done at once, and every tick lands, until the reload after the ticking pauses.
  const [ticked, setTicked] = useState<ReadonlySet<number>>(() => new Set())
  const served = day?.events ?? null
  const events = useMemo(
    () =>
      served && ticked.size > 0
        ? served.map((ev) => (ticked.has(ev.id) && ev.status !== 'done' ? { ...ev, status: 'done' as const } : ev))
        : served,
    [served, ticked],
  )
  useEffect(() => {
    if (writes.current > 0 || !served) return
    setTicked((was) => {
      const still = [...was].filter((id) => served.some((ev) => ev.id === id && ev.status !== 'done'))
      return still.length === was.size ? was : new Set(still)
    })
  }, [served])

  useEffect(() => {
    const id = setInterval(() => tick((n) => n + 1), 1000)
    return () => clearInterval(id)
  }, [])

  const act = async (fn: () => Promise<unknown>) => {
    if (pending) return
    setPending(true)
    try {
      await fn()
      load()
      onChanged()
    } catch (err) {
      notify(actionMessage(err))
      if (err instanceof ApiError && err.status === 409) load()
    } finally {
      setPending(false)
    }
  }

  const drop = (ev: PlanEvent) => {
    // The hold outlives this component, so the commit also pokes the app-level
    // refresh that a remounted view is listening to.
    const settled = () => {
      load()
      onChanged()
    }
    dropHold.start(ev.id, () => {
      api.eventAction(ev.id, 'drop').then(settled, settled)
    })
    tick((n) => n + 1)
    notify(t('block.dropped', { name: eventLabel(ev.kind) }), {
      label: t('toast.undo'),
      run: () => {
        if (dropHold.cancel(ev.id)) tick((n) => n + 1)
      },
    })
  }

  const settled = useStableCallback(() => {
    load()
    onChanged()
  })
  const settle = useState(() => quiet(() => settled(), TICK_SETTLE_MS, TICK_SETTLE_MS))[0]
  useEffect(() => () => settle.cancel(), [settle])

  // A block laid for a task is finished on both counts at once: the plan settles,
  // and so does the task it holds.
  const finishBlock = async (ev: PlanEvent) => {
    if (ev.status === 'done') return
    setTicked((was) => new Set(was).add(ev.id))
    writes.current++
    settle.poke()
    try {
      await api.eventAction(ev.id, 'done')
      if (ev.task) await api.patchTask(ev.task.id, { state: 'done' })
    } catch (err) {
      notify(actionMessage(err))
      setTicked((was) => {
        const next = new Set(was)
        next.delete(ev.id)
        return next
      })
    } finally {
      writes.current--
      settle.poke()
    }
  }

  // A trigger is Note's own moment to look again, never the user's, so it stays off
  // the day entirely. The beat is a dependency because the holds live outside React state.
  const visible = useSameArray(
    useMemo(
      () =>
        (events ?? []).filter(
          (ev) => ev.kind !== 'trigger' && ev.id !== dropHold.held(),
        ),
      [events, beat],
    ),
  )
  const now = nowMinutes()
  const next = nextUp(visible, now)
  const [hoverId, setHoverId] = useState<number | null>(null)

  const brief = day?.brief && day.date === todayIso() ? day.brief : null
  const [briefOpen, setBriefOpen] = useState(false)
  useEffect(() => {
    if (brief && !inSession && !briefSeen(brief)) setBriefOpen(true)
  }, [brief, inSession])
  const openBrief = useCallback(() => setBriefOpen(true), [])
  const closeBrief = useCallback(() => {
    if (brief) markBriefSeen(brief)
    setBriefOpen(false)
  }, [brief])
  const facts = next ? eventFacts(next, now) : null
  const face = next ? rowParts(next) : null
  const label = face?.name ?? ''
  // What the resting face names: the plan's next block, else the queue's first task.
  const rest = next && facts
    ? { name: label, of: face?.of ?? null }
    : upNext
      ? { name: entryLeaf(upNext)?.name ?? upNext.task.title, of: entryLeaf(upNext)?.of ?? null }
      : null

  // A routine is timed to its span; without an end the routine default stands in.
  // A block laid for a task runs as that task, so finishing it settles both.
  const start = (ev: PlanEvent) => {
    const span = ev.end_wall_time
      ? Math.max(1, minutesOf(ev.end_wall_time) - minutesOf(ev.wall_time))
      : ROUTINE_MIN
    openNow({
      title: rowParts(ev).name,
      ...(ev.task && { task_id: ev.task.id }),
      event_id: ev.id,
      planned_min: span,
    })
  }

  // ── session ──────────────────────────────────────────────────
  // Every session route answers with the session itself; the reply is the face.
  const route = async (fn: () => Promise<FocusSession>) => {
    if (pending) return
    setPending(true)
    try {
      setSession(await fn())
    } catch {
      notify(t('common.unreachable'))
    } finally {
      setPending(false)
    }
  }

  const pause = () => session && void route(() => api.pauseWorkSession(session.id))
  const resume = () => session && void route(() => api.resumeWorkSession(session.id))
  const backToIt = () => session && void route(() => api.skipBreak(session.id))

  // The task the session runs, as the task list has it.
  const [own, setOwn] = useState<{ key: string; node: TaskNode } | null>(null)
  const ownNow = useRef(own)
  ownNow.current = own
  useEffect(() => {
    if (!session || session.task_id === null) return
    const key = keyOf(session)
    const id = session.task_id
    let live = true
    api
      .tasks()
      .then((nodes) => {
        const node = findNode(nodes, id)
        if (live && node) setOwn({ key, node })
      })
      .catch(() => {})
    return () => {
      live = false
    }
  }, [session ? keyOf(session) : null])

  // A title the server holds may still carry its category; only a known category is cut.
  const categoryOf = (s: FocusSession) =>
    own?.key === keyOf(s)
      ? own.node.category
      : (strip?.items.find((e) => e.task.id === s.task_id)?.task.category ?? '')

  // A phase the client clock has reached before the server's sweep has flipped it.
  const [ahead, setAhead] = useState<{ key: string; phase: SessionPhase; round: number; at: number } | null>(null)
  const lead = session && ahead?.key === keyOf(session) ? ahead : null
  const pomodoro = session?.mode === 'pomodoro'
  const shownPhase = lead?.phase ?? session?.phase ?? 'work'
  const shownRound = lead?.round ?? session?.round ?? 1
  const onBreak = pomodoro && shownPhase === 'break'
  const phaseMin = session && pomodoro ? (onBreak ? session.break_min : session.work_min) : null
  const phaseSec = phaseMin === null ? null : phaseMin * 60
  const phaseFrom = (s: FocusSession) => lead?.at ?? phaseStart(s)
  const planned = session ? plannedSec(session) : null
  // Past the planned end the counter leaves the preference behind and counts the
  // overrun up; a pomodoro round is the server's to end, so it never runs over.
  const over = session !== null && !pomodoro && planned !== null && taskElapsedSec(session) > planned

  const counter = (s: FocusSession) => {
    const total = pomodoro ? phaseSec : planned
    return (
      <NowCounter
        startedAt={pomodoro ? phaseFrom(s) : taskStart(s) + (over ? (total ?? 0) * 1000 : 0)}
        durationSec={total ?? 0}
        mode={pomodoro ? 'remaining' : over || total === null ? 'elapsed' : prefs.counter}
        pausedAt={pausedAt(s)}
      />
    )
  }

  const sessionFracAt = (s: FocusSession) => () => {
    const total = pomodoro ? phaseSec : planned
    if (!total) return 0
    const from = pomodoro ? phaseFrom(s) : taskStart(s)
    return ((pausedAt(s) ?? Date.now()) - from) / (total * 1000)
  }

  const sessionNum = (s: FocusSession, size: number) => (
    <div className={`gauge-num${over ? ' over' : ''}`} style={{ fontSize: u(size) }}>
      {over ? '+' : ''}
      {counter(s)}
    </div>
  )

  // A leaf reads as a task of its own, with the node it hangs from under it; any other
  // session keeps the first line of its notes there.
  const titleOf = (s: FocusSession) => withoutCategory(leafOf(s)?.name ?? s.title, categoryOf(s))
  const subOf = (s: FocusSession) => withoutCategory(leafOf(s)?.of ?? firstLine(s.notes), categoryOf(s))
  const subClass = (s: FocusSession) => (leafOf(s) ? 'gauge-sub parent' : 'gauge-sub')

  const pauseButton = (s: FocusSession) => (
    <button
      className="btn-round"
      aria-label={onBreak || isPaused(s) ? t('session.backToIt') : t('session.break')}
      onClick={onBreak ? backToIt : isPaused(s) ? resume : pause}
    >
      {onBreak || isPaused(s) ? (
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M8 5.5v13l10-6.5z" /></svg>
      ) : (
        <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="6" y="5" width="4" height="14" rx="1.2" /><rect x="14" y="5" width="4" height="14" rx="1.2" /></svg>
      )}
    </button>
  )

  const doneButton = (
    <button className={`btn-fill${mobile ? ' wide' : ''}`} disabled={pending} onClick={() => void finishSession()}>{t('session.stepDone')}</button>
  )

  // The break asks for a word about the round, in the session's own thread.
  const breakSheet = session && onBreak && (
    <div className="break-sheet">
      <Jot
        flow
        conversationId={session.conversation_id}
        placeholder={t('session.roundNote')}
        openTalk={openTalk}
        openConversation={openConversation}
      />
    </div>
  )

  // ── the circle ───────────────────────────────────────────────
  // One surface: a tap starts work or pauses it, sideways moves along the queue,
  // down finishes. The fx helpers own the arc while `hold` is set.
  const faceBox = useRef<HTMLDivElement>(null)
  const fillEl = useRef<SVGCircleElement>(null)
  const trackEl = useRef<SVGCircleElement>(null)
  const railEl = useRef<HTMLDivElement>(null)
  const dotsEl = useRef<HTMLDivElement>(null)
  const hold = useRef(false)
  const drawNext = useRef(false)
  const switching = useRef(false)
  const stripEl = useRef<HTMLDivElement>(null)
  const drag = useRef<{ x: number; y: number; t: number; dx: number; dy: number; axis: 'x' | 'y' | null; asleep: boolean } | null>(null)
  const wheel = useRef({ dx: 0, timer: 0 })
  const dotsTimer = useRef(0)
  const timers = useRef<number[]>([])
  const closing = useRef(false)
  const arrived = useRef(false)
  const seen = useRef<{ session: string; phase: string } | null>(null)
  const asked = useRef('')
  const [rounds, setRounds] = useState(0)
  const [settling, setSettling] = useState(false)
  const [strip, setStrip] = useState<{ items: QueueEntry[]; index: number } | null>(null)
  // The queue laid out before a start, so a swipe picks what the tap will start.
  const [pick, setPick] = useState<{ items: QueueEntry[]; index: number } | null>(null)
  const picking = useRef(false)
  const [sessionHint, setSessionHint] = useState(false)
  const phase: 'idle' | 'settling' | 'working' | 'paused' | 'break' = settling
    ? 'settling'
    : !shown
      ? 'idle'
      : isPaused(shown)
        ? 'paused'
        : onBreak
          ? 'break'
          : 'working'
  const sessionKey = session ? keyOf(session) : null
  const sessionKeyNow = useRef(sessionKey)
  sessionKeyNow.current = sessionKey
  const phaseKey = session ? `${sessionKey}:${shownPhase}:${shownRound}` : null
  // Rounds and sessions finished today are beads; the running round is the next one,
  // and a break stands on the round it follows, which is already lit.
  const ring = rounds + (pomodoro ? shownRound - 1 : session ? doneCount(session) : 0)
  const done = ring + (onBreak ? 1 : 0)
  const total = Math.max(4, done + 1)
  const marks = useRef({ ring, done, total })
  marks.current = { ring, done, total }
  const lane = strip ?? (shown ? null : pick)
  const slotCount = lane ? lane.items.length + 1 : 1
  const slotIndex = lane?.index ?? 0
  const faceSize = mobile ? 320 : 440
  const boxWidth = () => faceBox.current?.offsetWidth ?? faceSize

  const snapTo = (i: number) => {
    const rail = railEl.current
    if (rail) gsap.to(rail, { x: -i * boxWidth(), duration: reducedMotion() ? 0 : 0.38, ease: 'power3.out', overwrite: true })
  }

  const showDots = (held = false) => {
    const dots = dotsEl.current
    if (!dots) return
    dots.classList.add('on')
    window.clearTimeout(dotsTimer.current)
    if (!held) dotsTimer.current = window.setTimeout(() => dots.classList.remove('on'), 1400)
  }

  const loadPick = async () => {
    if (pick || picking.current || session || settling) return
    picking.current = true
    try {
      const items = await api.candidates(5)
      if (sessionKeyNow.current) return
      if (items.length) setPick({ items, index: 1 })
      else notify(t('session.nothingOpen'))
    } catch {
      notify(t('common.unreachable'))
    } finally {
      picking.current = false
    }
  }

  const pickAt = (slot: number) => {
    if (!pick) return
    const index = Math.min(pick.items.length, Math.max(0, slot))
    snapTo(index)
    showDots()
    if (index !== pick.index) setPick({ ...pick, index })
  }

  const begin = async () => {
    if (settling || pending) return
    setSettling(true)
    let items: QueueEntry[]
    let index = 1
    if (pick) ({ items, index } = pick)
    else {
      try {
        items = await api.candidates(5)
      } catch {
        setSettling(false)
        notify(t('common.unreachable'))
        return
      }
    }
    if (!items.length) {
      setSettling(false)
      notify(t('session.nothingOpen'))
      return
    }
    hintUsed('start')
    setStrip({ items, index })
    drawNext.current = true
    openNow(index === 0 ? workTime() : sessionFor(items[index - 1]))
    // A start the server refused leaves no session to draw.
    window.setTimeout(() => {
      if (!drawNext.current) return
      drawNext.current = false
      setSettling(false)
    }, 10_000)
  }

  // A session started anywhere else is one slot until it is swiped; the candidates are
  // laid around it then, with the session itself in the slot after Work time when they
  // do not hold it.
  const stripFor = useRef('')
  const loadStrip = async () => {
    const s = session
    if (!s || strip || settling || stripFor.current === keyOf(s)) return
    const key = keyOf(s)
    stripFor.current = key
    let items: QueueEntry[]
    try {
      items = await api.candidates(5)
    } catch {
      stripFor.current = ''
      return
    }
    if (sessionKeyNow.current !== key) return
    let index: number
    if (s.task_id === null) {
      if (s.title !== workTime().title) return
      index = 0
    } else {
      const found = items.findIndex((e) => e.task.id === s.task_id)
      const node = ownNow.current?.key === key ? ownNow.current.node : null
      if (found !== -1) index = found + 1
      else if (node) {
        const leaf = s.leaf_id !== null && s.leaf_id !== node.id ? findNode([node], s.leaf_id) : null
        const path = [node.title, ...(leafOf(s) ? (s.leaf_path ?? []).slice(1) : [])]
        items = [{ task: node, leaf, path, planned_min: s.planned_min, reason: 'oldest' }, ...items]
        index = 1
      } else {
        stripFor.current = ''
        return
      }
    }
    setStrip({ items, index })
  }

  // A swipe rests the session's pointer on another slot; the clock runs on.
  const switchTo = async (slot: number) => {
    const s = session
    const target = Math.min(slotCount - 1, Math.max(0, slot))
    if (!s || !strip || switching.current || hold.current || target === strip.index) {
      snapTo(strip?.index ?? 0)
      return
    }
    snapTo(target)
    showDots()
    switching.current = true
    setLanding(s)
    setStrip({ ...strip, index: target })
    try {
      setSession(await api.pointWorkSession(s.id, target === 0 ? workTime() : sessionFor(strip.items[target - 1])))
      onChanged()
    } catch {
      setStrip(strip)
      snapTo(strip.index)
      notify(t('common.unreachable'))
    } finally {
      switching.current = false
      setLanding(null)
    }
  }

  const later = (fn: () => void, ms: number) => {
    timers.current.push(window.setTimeout(fn, ms))
  }
  const layBeads = () => {
    const face = faceBox.current
    if (!face) return
    face.querySelectorAll('.bead').forEach((b) => b.remove())
    fx.beadsAtRest(face, marks.current.done, marks.current.total)
  }

  // The round's end: the ring closes on a new bead, a wave leaves it, and the arc
  // turns to the break. `then` runs as the break takes over.
  const playRoundDone = (then?: () => void) => {
    const face = faceBox.current
    const fill = fillEl.current
    if (!face || !fill) return then?.()
    hold.current = true
    navigator.vibrate?.([30, 40, 30])
    fx.closeRing(face, fill, marks.current.ring, marks.current.total)
    later(() => home.current && fx.wave(face, home.current), 420)
    later(() => {
      fx.toBreak(face, fill, true)
      hold.current = false
      then?.()
    }, 1300)
  }

  // The break's end: the ground brightens and the round opens the way a session does.
  const playBreakDone = () => {
    const face = faceBox.current
    const fill = fillEl.current
    const track = trackEl.current
    if (!face || !fill || !track) return
    hold.current = true
    fx.toWork(face, fill, track)
    later(() => fx.open(face, fill, track, () => (hold.current = false)), 500)
  }

  // Done is dispatched; the face answers when the state comes back with the
  // pointer moved (see `playTaskDone`), whoever sent it.
  const finishSession = async () => {
    if (!session || settling || pending || hold.current) return
    setPending(true)
    try {
      await finishTask(session, setSession, onChanged, notify)
    } finally {
      setPending(false)
    }
  }

  // A task finished: the ring closes on its bead, a wave leaves it, and the arc
  // draws again for the task the pointer moved to.
  const playTaskDone = () => {
    const face = faceBox.current
    const fill = fillEl.current
    const track = trackEl.current
    if (!face || !fill || !track || hold.current) return
    hold.current = true
    closing.current = true
    navigator.vibrate?.([30, 40, 30])
    fx.closeRing(face, fill, Math.max(0, marks.current.ring - 1), marks.current.total)
    const still = reducedMotion()
    if (!still) later(() => home.current && fx.wave(face, home.current), 420)
    later(() => {
      closing.current = false
      layBeads()
      fx.open(face, fill, track, () => (hold.current = false))
    }, still ? 200 : 1300)
  }

  const tap = () => {
    if (settling || pending || hold.current || switching.current) return
    if (!session) void begin()
    else if (onBreak) backToIt()
    else if (isPaused(session)) resume()
    else pause()
  }

  const stop = () => {
    if (!session || pending || hold.current) return
    stopSession(session, setSession, onChanged, notify)
  }

  const stopButton = (s: FocusSession) =>
    isPaused(s) && (
      <button className="btn-round face-stop" aria-label={t('session.stop')} disabled={pending} onClick={stop}>
        <svg viewBox="0 0 24 24" aria-hidden="true"><rect x="6.5" y="6.5" width="11" height="11" rx="1.8" /></svg>
      </button>
    )

  // A vertical drag carries the face's words with it; past PULL, down finishes and up stops.
  const PULL = 70
  const pullTo = (dy: number) => {
    const face = faceBox.current
    const el = stripEl.current
    if (!face || !el) return
    const far = Math.abs(dy)
    const armed = far >= PULL
    if (armed && face.dataset.armed !== 'true') navigator.vibrate?.(12)
    gsap.killTweensOf(el)
    gsap.set(el, { y: Math.sign(dy) * (armed ? PULL + (far - PULL) * 0.25 : far) * 0.75 })
    face.dataset.pull = dy > 0 ? 'done' : 'stop'
    face.dataset.armed = String(armed)
    face.style.setProperty('--pull', String(Math.min(1, far / PULL)))
  }
  const letGo = () => {
    const face = faceBox.current
    if (face) {
      delete face.dataset.pull
      delete face.dataset.armed
      face.style.removeProperty('--pull')
    }
    const el = stripEl.current
    if (el) gsap.to(el, { y: 0, duration: reducedMotion() ? 0 : 0.35, ease: 'power3.out', overwrite: true })
  }

  // Sideways moves along the queue: the running session's, or before a start the one to pick from.
  const laneReady = () => {
    if (session) {
      if (!strip) void loadStrip()
      return !!strip
    }
    if (!pick) void loadPick()
    return !!pick
  }
  const moveTo = (slot: number) => (session ? void switchTo(slot) : pickAt(slot))

  const surface = {
    tabIndex: 0,
    role: 'button',
    'aria-label': !session ? t('session.start') : onBreak || isPaused(session) ? t('session.backToIt') : t('session.break'),
    onPointerDown: (e: PointEvent<HTMLDivElement>) => {
      if (e.button !== 0) return
      drag.current = { x: e.clientX, y: e.clientY, t: Date.now(), dx: 0, dy: 0, axis: null, asleep: !!session && asleep() }
      e.currentTarget.setPointerCapture(e.pointerId)
    },
    onPointerMove: (e: PointEvent<HTMLDivElement>) => {
      const d = drag.current
      if (!d || d.asleep) return
      d.dx = e.clientX - d.x
      d.dy = e.clientY - d.y
      if (!d.axis) {
        if (Math.max(Math.abs(d.dx), Math.abs(d.dy)) < 8) return
        d.axis = Math.abs(d.dx) > Math.abs(d.dy) ? 'x' : 'y'
      }
      if (d.axis === 'y') {
        if (session && !settling && !hold.current && !switching.current) pullTo(d.dy)
        return
      }
      const rail = railEl.current
      if (settling || !laneReady() || !rail) return
      showDots(true)
      gsap.killTweensOf(rail)
      gsap.set(rail, { x: railX(slotIndex, d.dx, slotCount, boxWidth()) })
    },
    onPointerUp: () => {
      const d = drag.current
      drag.current = null
      if (!d || d.asleep) return
      if (!d.axis) return tap()
      if (d.axis === 'y') {
        const pulled = faceBox.current?.dataset.pull !== undefined
        letGo()
        if (!pulled) return
        if (d.dy >= PULL) void finishSession()
        else if (d.dy <= -PULL) stop()
        return
      }
      if (settling || !lane) return
      showDots()
      moveTo(slotAfter(slotIndex, d.dx, Date.now() - d.t < 300, slotCount))
    },
    onPointerCancel: () => {
      drag.current = null
      letGo()
      snapTo(slotIndex)
    },
    onKeyDown: (e: KeyEvent<HTMLDivElement>) => {
      if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        if (settling || !laneReady()) return
        e.preventDefault()
        moveTo(slotIndex + (e.key === 'ArrowRight' ? 1 : -1))
      } else if (e.key === 'Escape') {
        if (!session) return
        e.preventDefault()
        tap()
      } else if (e.key === 'Enter' || (e.key === ' ' && !session)) {
        e.preventDefault()
        if (session) void finishSession()
        else tap()
      }
    },
    // A horizontal wheel is a drag with no finger: it gathers until it would snap.
    onWheel: (e: WheelEv<HTMLDivElement>) => {
      const rail = railEl.current
      if (settling || (session && asleep()) || Math.abs(e.deltaX) <= Math.abs(e.deltaY)) return
      if (!laneReady() || !rail) return
      const w = wheel.current
      w.dx -= e.deltaX
      window.clearTimeout(w.timer)
      showDots(true)
      if (Math.abs(w.dx) >= 60) {
        const target = slotIndex + (w.dx < 0 ? 1 : -1)
        w.dx = 0
        moveTo(target)
        showDots()
        return
      }
      gsap.killTweensOf(rail)
      gsap.set(rail, { x: railX(slotIndex, w.dx, slotCount, boxWidth()) })
      w.timer = window.setTimeout(() => {
        w.dx = 0
        snapTo(slotIndex)
        showDots()
      }, 250)
    },
  }

  // The session the tap asked for has arrived: the arc draws and unwinds over it.
  useLayoutEffect(() => {
    if (!session || !drawNext.current) return
    drawNext.current = false
    const face = faceBox.current
    const fill = fillEl.current
    const track = trackEl.current
    if (!face || !fill || !track) {
      setSettling(false)
      return
    }
    hold.current = true
    arrived.current = true
    fx.open(face, fill, track, () => {
      hold.current = false
      setSettling(false)
    })
  }, [sessionKey])

  useEffect(
    () => () => {
      timers.current.forEach(window.clearTimeout)
    },
    [],
  )

  // Every session counts toward the hint once, however it was started.
  useEffect(() => {
    if (!sessionKey) return
    setSessionHint(hintShown('session'))
    if (lastHinted() === sessionKey) return
    hintUsed('session')
    markHinted(sessionKey)
  }, [sessionKey])

  useEffect(() => {
    if (!sessionKey) return
    api
      .rounds()
      .then((r) => setRounds(r.rounds))
      .catch(() => {})
  }, [sessionKey, refresh])

  // The pointer moved on past a segment that closed as done, here or on another
  // client: the face plays the finish. Undo moves it back, which plays nothing.
  const lastSegment = useRef<{ session: number; segment: number } | null>(null)
  useLayoutEffect(() => {
    const seg = session ? openSegment(session) : null
    const prev = lastSegment.current
    lastSegment.current = session && seg ? { session: session.id, segment: seg.id } : null
    if (!session || !seg || !prev || prev.session !== session.id || seg.id <= prev.segment) return
    if (session.segments.find((g) => g.id === prev.segment)?.outcome === 'done') playTaskDone()
  }, [sessionKey])

  useLayoutEffect(() => {
    const face = faceBox.current
    if (!face || !shown || closing.current) return
    face.querySelectorAll('.bead').forEach((b) => b.remove())
    if (settling) return
    layBeads()
    if (arrived.current && !reducedMotion()) gsap.from(face.querySelectorAll('.bead'), { opacity: 0, duration: 0.5, stagger: 0.05 })
    arrived.current = false
  }, [sessionKey, !!shown, done, total, settling])

  // The server's sweep has caught up with the phase on screen, or moved past it.
  useEffect(() => {
    setAhead(null)
  }, [sessionKey, session?.phase, session?.round])

  // A phase change plays once, whichever clock saw it first; a session seen for the
  // first time takes its phase as it stands.
  useLayoutEffect(() => {
    const prev = seen.current
    if (!session || !sessionKey || !phaseKey) {
      seen.current = null
      if (!landing) home.current?.querySelector('.veil')?.remove()
      return
    }
    if (prev?.phase === phaseKey) return
    seen.current = { session: sessionKey, phase: phaseKey }
    const face = faceBox.current
    const fill = fillEl.current
    if (!face || !fill) return
    if (prev?.session !== sessionKey) {
      if (onBreak) fx.toBreak(face, fill, true)
      else {
        fill.style.stroke = ''
        home.current?.querySelector('.veil')?.remove()
      }
      return
    }
    if (onBreak) playRoundDone()
    else playBreakDone()
  }, [phaseKey])

  // The client's own clock turns the phase at 00:00, so the face never waits for the
  // sweep; a phase long past is left to the server.
  const clock = useRef<{ key: string; phase: SessionPhase; round: number; end: number; paused: boolean } | null>(null)
  clock.current =
    session && pomodoro && phaseSec !== null
      ? { key: keyOf(session), phase: shownPhase, round: shownRound, end: phaseFrom(session) + phaseSec * 1000, paused: isPaused(session) }
      : null
  useEffect(() => {
    if (!pomodoro) return
    const id = window.setInterval(() => {
      const c = clock.current
      const now = Date.now()
      if (!c || c.paused || hold.current || now < c.end || now - c.end > 5000) return
      if (seen.current?.session !== c.key) return
      const next = c.phase === 'work' ? { phase: 'break' as const, round: c.round } : { phase: 'work' as const, round: c.round + 1 }
      const nextKey = `${c.key}:${next.phase}:${next.round}`
      if (asked.current === nextKey) return
      asked.current = nextKey
      const lead = { key: c.key, ...next, at: c.end }
      if (next.phase === 'break') {
        seen.current = { session: c.key, phase: nextKey }
        playRoundDone(() => setAhead(lead))
      } else setAhead(lead)
    }, 250)
    return () => window.clearInterval(id)
  }, [pomodoro])

  useEffect(() => {
    if (landing) {
      if (!sessionKey || sessionKey === keyOf(landing)) return
      switching.current = false
      setLanding(null)
      return
    }
    if (!session && !settling) setStrip(null)
  }, [sessionKey, settling, landing])

  useEffect(() => {
    if (sessionKey) setPick(null)
  }, [sessionKey])

  useEffect(() => setPick(null), [refresh])

  useLayoutEffect(() => {
    const rail = railEl.current
    if (!rail) return
    const place = () => {
      if (!gsap.isTweening(rail)) gsap.set(rail, { x: -slotIndex * boxWidth() })
    }
    place()
    addEventListener('resize', place)
    return () => removeEventListener('resize', place)
  }, [slotIndex, !!lane, sessionKey])

  // ── the wait ─────────────────────────────────────────────────
  const from = waitStart(visible, now)
  const waitFracAt = (ev: PlanEvent) => () => {
    if (eventFacts(ev, now).minutes === null) return 1
    const to = minutesOf(ev.wall_time)
    return to <= from ? 1 : clamp((minutesOfDayNow() - from) / (to - from))
  }

  // What a block offers wherever it appears: the face, a list row, the calendar grid
  // and the line all hand out this one list.
  const laterItems = (ev: PlanEvent): OverflowItem[] =>
    LATER_MINUTES.map((m) => ({
      label: laterLabel(m),
      run: () => act(() => api.snooze(ev.id, m)),
      disabled: pending,
    }))

  const blockMenuItems = (ev: PlanEvent): OverflowItem[] => {
    if (ev.status === 'done' || ev.status === 'dropped') {
      return [{ label: ev.status === 'done' ? t('block.alreadyDone') : t('block.alreadyDropped'), disabled: true }]
    }
    const tomorrow: OverflowItem = {
      label: t('block.tomorrow'),
      run: () => act(() => api.moveTomorrow(ev.id)),
      disabled: pending,
    }
    const dropToday: OverflowItem = {
      label: t('block.dropToday'),
      kind: 'danger',
      run: () => drop(ev),
      disabled: pending,
    }
    const task = ev.task
    if (task) {
      return [
        { label: t('block.start'), run: () => start(ev), disabled: pending },
        { label: t('block.done'), run: () => finishBlock(ev), disabled: pending },
        tomorrow,
        dropToday,
        {
          label: t('block.announce'),
          children: ANNOUNCE.map((choice) => ({
            label: t(choice.label),
            run: () => act(() => api.patchTask(task.id, { notify: choice.id })),
            disabled: pending,
            checked: task.notify === undefined ? undefined : task.notify === choice.id,
          })),
        },
      ]
    }
    return [
      { label: t('block.start'), run: () => start(ev), disabled: pending },
      { label: t('block.later'), children: laterItems(ev) },
      {
        label: t('block.pingMe'),
        run: () => act(() => api.setEventAlert(ev.id, !ev.alert)),
        disabled: pending,
        checked: ev.alert,
      },
      tomorrow,
      dropToday,
    ]
  }

  // Takes a new identity only when what the menus offer changes, so the calendar
  // redraws then and not on the clock.
  const latestBlockItems = useStableCallback(blockMenuItems)
  const blockItems = useCallback((ev: PlanEvent) => latestBlockItems(ev), [latestBlockItems, pending])

  // ── the two faces ────────────────────────────────────────────
  const startHint = !settling && hintShown('start')

  // Slot 0 is Work time, then the queue; the one landed on is the session itself.
  // The session's whole clock, once it has run over more than one task.
  const totalLine = (s: FocusSession) => {
    if ((s.segments?.length ?? 0) < 2) return null
    const [before, after] = t('session.inAll', { t: '\u0000' }).split('\u0000')
    return (
      <div className="gauge-sub total">
        {before}
        <NowCounter startedAt={effectiveStart(s)} durationSec={0} mode="elapsed" pausedAt={pausedAt(s)} />
        {after}
      </div>
    )
  }

  const slot = (s: FocusSession, i: number) => {
    const entry = strip && i > 0 ? strip.items[i - 1] : null
    const mark = hairline(entry?.reason)
    if (!strip || (i === strip.index && !landing)) {
      const sub = subOf(s)
      return (
        <div key={i} className="slot now">
          {mark && <i className={`mark ${mark}`} />}
          {sessionNum(s, mobile ? 64 : 76)}
          <div className="gauge-name" style={{ fontSize: u(mobile ? 20 : 22) }}><Atoms text={titleOf(s)} /></div>
          {sub && <div className={subClass(s)}><Atoms text={sub} /></div>}
          {totalLine(s)}
        </div>
      )
    }
    return queueSlot(entry, i, i === strip.index)
  }

  const queueSlot = (entry: QueueEntry | null, i: number, now: boolean) => {
    const mark = hairline(entry?.reason)
    const category = entry?.task.category ?? ''
    const leaf = entry && entryLeaf(entry)
    const name = entry ? withoutCategory(leaf?.name ?? entry.task.title, category) : workTime().title
    const sub = entry ? withoutCategory(leaf?.of ?? firstLine(entry.task.notes), category) : ''
    return (
      <div key={i} className={`slot${now ? ' now' : ''}`} aria-hidden="true">
        {mark && <i className={`mark ${mark}`} />}
        <div className="slot-gap" style={{ height: u(mobile ? 64 : 76) }} />
        <div className="slot-name" style={{ fontSize: u(mobile ? 20 : 22) }}>{name}</div>
        {sub && <div className={leaf ? 'slot-sub parent' : 'slot-sub'}>{sub}</div>}
      </div>
    )
  }

  // The arc stops about three quarters down its square box, so the message tucks up into the open bottom.
  const noticeEl = notice && (
    <div className="now-notice-slot" style={{ marginTop: u(-faceSize * 0.2) }}>
      <NowNotice key={notice.id} notice={notice} onOpen={() => onNoticeOpen(notice)} onDismiss={onNoticeDismiss} />
    </div>
  )

  const bigFace = shown ? (
    <div className="home-face">
      <div ref={faceBox} className={`circle-face${onBreak ? ' resting' : ''}`} style={{ width: u(faceSize), height: u(faceSize) }} {...surface}>
        <Circle
          size={faceSize}
          fracAt={landing ? undefined : sessionFracAt(shown)}
          drain={onBreak}
          breathe
          paused={isPaused(shown)}
          hold={hold}
          fill={fillEl}
          track={trackEl}
        >
          <div ref={stripEl} className="strip">
            <div ref={railEl} className="rail">
              {Array.from({ length: slotCount }, (_, i) => slot(shown, i))}
            </div>
          </div>
        </Circle>
        <div className="pull-cue done" aria-hidden="true">
          <svg viewBox="0 0 24 24"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>
          <span>{t('session.pullDone')}</span>
        </div>
        <div className="pull-cue stop" aria-hidden="true">
          <svg viewBox="0 0 24 24"><rect x="6.5" y="6.5" width="11" height="11" rx="1.8" /></svg>
          <span>{t('session.pullStop')}</span>
        </div>
        <svg className={`pause-glyph${isPaused(shown) ? ' on' : ''}`} viewBox="0 0 24 24" aria-hidden="true">
          <rect x="6" y="5" width="4" height="14" rx="1.2" /><rect x="14" y="5" width="4" height="14" rx="1.2" />
        </svg>
        {sessionHint && phase !== 'idle' && phase !== 'break' && phase !== 'paused' && <p className="face-hint under">{t('hint.session')}</p>}
        {strip && (
          <div ref={dotsEl} className="strip-dots" aria-hidden="true">
            {Array.from({ length: slotCount }, (_, i) => (
              <i key={i} className={[i === 0 ? 'ring' : '', i === strip.index ? 'now' : ''].filter(Boolean).join(' ')} />
            ))}
          </div>
        )}
      </div>
      {noticeEl}
      {session && isPaused(session) && <div className="face-controls">{stopButton(session)}</div>}
      {breakSheet}
    </div>
  ) : (
    <div key="rest" className="home-face">
      {pick ? (
        <div ref={faceBox} className="circle-face idle picking" style={{ width: u(faceSize), height: u(faceSize) }} {...surface}>
          <Circle size={faceSize} hold={hold} fill={fillEl} track={trackEl}>
            <div className="strip">
              <div ref={railEl} className="rail">
                {Array.from({ length: slotCount }, (_, i) => queueSlot(i > 0 ? pick.items[i - 1] : null, i, i === pick.index))}
              </div>
            </div>
          </Circle>
          <p className="face-hint under">{t('hint.pick')}</p>
          <div ref={dotsEl} className="strip-dots" aria-hidden="true">
            {Array.from({ length: slotCount }, (_, i) => (
              <i key={i} className={[i === 0 ? 'ring' : '', i === pick.index ? 'now' : ''].filter(Boolean).join(' ')} />
            ))}
          </div>
        </div>
      ) : rest && !prefs.showArc ? (
        <div ref={faceBox} className="circle-face idle bare" {...surface}>
          <div className="home-text">
            <div className="home-title"><Atoms text={rest.name} /></div>
            {rest.of && <div className="gauge-of"><Atoms text={rest.of} /></div>}
            {facts?.wait && (
              <div className="gauge-num" style={{ fontSize: u(30) }}><Atoms text={`in ${facts.wait}`} /></div>
            )}
            {facts && <div className="gauge-sub"><Atoms text={facts.span} /></div>}
            {startHint && <p className="face-hint inline">{t('hint.start')}</p>}
          </div>
        </div>
      ) : (
        <div ref={faceBox} className="circle-face idle" style={{ width: u(faceSize), height: u(faceSize) }} {...surface}>
          {rest ? (
            <Gauge size={faceSize} fracAt={next && facts ? waitFracAt(next) : undefined} frac={1} faded>
              {facts?.wait && (
                <div className="gauge-num" style={{ fontSize: u(mobile ? 50 : 58) }}><Atoms text={facts.wait} /></div>
              )}
              <div className="gauge-name" style={{ fontSize: u(mobile ? 18 : 22) }}><Atoms text={rest.name} /></div>
              {rest.of && <div className="gauge-of"><Atoms text={rest.of} /></div>}
              {facts && <div className="gauge-sub" style={{ fontSize: mobile ? undefined : u(14) }}><Atoms text={facts.span} /></div>}
              {startHint && <p className="face-hint inline">{t('hint.start')}</p>}
            </Gauge>
          ) : (
            startHint && <p className="face-hint">{t('hint.start')}</p>
          )}
        </div>
      )}
      {noticeEl}
    </div>
  )

  // Mobile, and any session, land on the compact header; the desktop wait lands on
  // the hero.
  const compactHeader = session ? (
    mobile ? (
      <div className="home-face compact session">
        <div className="session-arc">
          <Gauge size={230} fracAt={sessionFracAt(session)} breathe paused={isPaused(session)}>
            {sessionNum(session, 40)}
            <div className="gauge-name" style={{ fontSize: u(15) }}>{titleOf(session)}</div>
            {subOf(session) && <span className={subClass(session)}>{subOf(session)}</span>}
          </Gauge>
          {pauseButton(session)}
          {stopButton(session)}
        </div>
      </div>
    ) : (
      <div className="home-face compact">
        <Gauge size={120} fracAt={sessionFracAt(session)} breathe paused={isPaused(session)}>
          {sessionNum(session, 24)}
        </Gauge>
        <div className="home-head">
          <span className="home-head-name">{titleOf(session)}</span>
          {subOf(session) && <span className={subClass(session)}>{subOf(session)}</span>}
        </div>
        {doneButton}
        {pauseButton(session)}
        {stopButton(session)}
      </div>
    )
  ) : next && facts ? (
    <div className="home-face compact">
      {prefs.showArc ? (
        <Gauge size={120} fracAt={waitFracAt(next)} faded>
          {facts.wait && <span className="gauge-num" style={{ fontSize: u(22) }}>{facts.wait}</span>}
        </Gauge>
      ) : (
        facts.wait && <span className="gauge-num" style={{ fontSize: u(22) }}>{facts.wait}</span>
      )}
      <div className="home-head">
        <span className="home-head-name">{label}</span>
        {face?.of && <span className="gauge-of">{face.of}</span>}
        <span className="gauge-sub">{facts.span}</span>
      </div>
    </div>
  ) : null

  const hero = (
    <section className="today-hero">
      {next && facts ? (
        <>
          <div className="today-eyebrow">{t(`face.${facts.eyebrow}`)} {next.wall_time}</div>
          <h1 className="today-title">{label}</h1>
          {face?.of && <p className="today-of">{face.of}</p>}
          <div className="today-wait">
            <div className="today-when">
              {facts.wait && (
                <span className="today-in"><span className="in-word">in</span><span className="in-num">{facts.wait}</span></span>
              )}
              <span className="today-span">{facts.span}</span>
            </div>
            <div className="today-bar" aria-hidden="true"><span className="today-bar-fill" style={{ width: `${waitFracAt(next)() * 100}%` }} /></div>
          </div>
        </>
      ) : upNext ? (
        <>
          <div className="today-eyebrow">{t('face.next')}</div>
          <h1 className="today-title">{entryLeaf(upNext)?.name ?? upNext.task.title}</h1>
          {entryLeaf(upNext) && <p className="today-of">{entryLeaf(upNext)?.of}</p>}
        </>
      ) : (
        events && upNext === null && <h1 className="today-title">{t('today.empty')}</h1>
      )}
    </section>
  )

  // The whole day in time order: what the plan holds and every window the calendar
  // has, the ones already over among them.
  const rows = useMemo(() => {
    const plan = visible
      .filter((ev) => ev.status !== 'dropped')
      .map((ev) => ({
        at: minutesOf(ev.wall_time),
        to: minutesOf(ev.end_wall_time ?? ev.wall_time),
        ev,
      }))
    const cal = (day?.calendar ?? []).map((occ) => ({
      at: minutesOf(occ.start),
      to: minutesOf(occ.end),
      occ,
    }))
    return [...plan, ...cal].sort((a, b) => a.at - b.at || a.to - b.to)
  }, [visible, day])

  const openBlocks = useMemo(
    () => visible.filter((ev) => ev.task && ev.status !== 'done' && ev.status !== 'dropped'),
    [visible],
  )

  const leaveThem = () => {
    setLeft(true)
    try {
      localStorage.setItem(LEFT_KEY, todayIso())
    } catch {
      // storage blocked; the card stays gone for this session
    }
  }

  const pastCloseDay = prefs.closeDay !== '' && now >= minutesOf(prefs.closeDay)
  const closeDay = pastCloseDay && !left && openBlocks.length > 0 && (
    <section className="close-day">
      <p className="close-day-head">{t('closeDay.head')}</p>
      <p className="close-day-line">{t('closeDay.open', { count: openBlocks.length })}</p>
      <div className="close-day-actions">
        <button
          className="btn-fill small"
          disabled={pending}
          onClick={() => act(() => api.carry(todayIso()))}
        >
          {t('closeDay.carry')}
        </button>
        <button className="btn-haze small" disabled={pending} onClick={leaveThem}>
          {t('closeDay.leave')}
        </button>
      </div>
    </section>
  )

  const planRow = (ev: PlanEvent) => {
    const { name, of } = rowParts(ev)
    return (
      <>
        <span className="home-when">{ev.wall_time}<span className="home-when-end"> – {ev.end_wall_time ?? ev.wall_time}</span></span>
        {ev.task && (
          <Tick
            checked={ev.status === 'done'}
            label={t('block.doneFor', { name })}
            onClick={() => finishBlock(ev)}
          />
        )}
        <span className="home-what">
          <span className="home-name">{name}</span>
          {ev.task && <Urgent task={{ ...ev.task, due_at: null }} />}
          {of && <span className="home-of">{of}</span>}
        </span>
        <button className="home-start" aria-label={t('block.startFor', { name })} disabled={pending} onClick={() => start(ev)}>
          <svg viewBox="0 0 24 24" aria-hidden="true">
            <path d="M9 7.5v9l7-4.5z" />
          </svg>
        </button>
        <Overflow label={t('menu.more', { name })} row=".home-list li" items={blockMenuItems(ev)} />
      </>
    )
  }

  const list = (
    <ul className="home-list" onMouseLeave={() => setHoverId(null)}>
      {rows.map((row) =>
        'ev' in row ? (
          <li
            key={`e${row.ev.id}`}
            title={row.ev.prompt}
            onMouseEnter={() => setHoverId(row.ev.id)}
            className={[
              row.ev.id === next?.id ? 'next' : '',
              row.ev.id === hoverId ? 'hover' : '',
              row.ev.task ? 'task' : '',
              row.to <= now ? 'past' : '',
              row.to < now && row.ev.status !== 'done' ? 'overdue' : '',
            ]
              .filter(Boolean)
              .join(' ')}
          >
            {planRow(row.ev)}
          </li>
        ) : (
          <li
            key={`c${row.occ.entry_id}-${row.occ.start}`}
            className={`cal ${row.occ.kind}${row.to <= now ? ' past' : row.at <= now ? ' on' : ''}`}
          >
            <span className="home-when">{row.occ.start}<span className="home-when-end"> – {row.occ.end}</span></span>
            <span className="home-what">{row.occ.title}</span>
          </li>
        ),
      )}
    </ul>
  )

  const compactLanding = mobile || inSession
  // On the phone a session is the whole screen: the day waits until it is over.
  const today = day && !(mobile && inSession) && (
    <div className="home-today">
      <DayLine events={visible} calendar={day.calendar} now={now} compact={mobile} nextId={next?.id} hoverId={hoverId} onHover={setHoverId} end={dayLineEnd(prefs.dayEnd)} onBrief={brief ? openBrief : undefined} />
      {closeDay}
      {list}
      {mobile && <Jot flow openTalk={openTalk} openConversation={openConversation} />}
    </div>
  )

  // ── the choreography ─────────────────────────────────────────
  const home = useRef<HTMLDivElement>(null)
  const stage = useRef<HTMLElement>(null)
  const ground = useRef<HTMLElement>(null)
  const tl = useRef<Timeline | null>(null)
  const st = useRef<Trigger | null>(null)
  const [ready, setReady] = useState(false)
  const choreo = motion && !!events

  const distance = mobile ? PIN_MOBILE : PIN_DESKTOP
  useLayoutEffect(() => {
    if (!motion || !armed) return
    const el = stage.current
    const root = home.current
    if (!el || !root) return
    const topbar = mobile ? null : document.querySelector<HTMLElement>('.shell .topbar')
    const trigger = scrub(
      () => tl.current,
      { trigger: el, start: topbar ? `top ${topbar.offsetHeight}px` : 'top top', end: `+=${distance}`, pin: true, pinSpacing: true, anticipatePin: 1 },
      { down: 0.7, up: 1.2 },
    )
    st.current = trigger
    const barPin = topbar
      ? ScrollTrigger.create({ trigger: topbar, start: 'top top', end: `+=${distance}`, pin: true, pinSpacing: false })
      : null
    // `?nosnap` holds a mid frame for screenshots.
    const unsnap = new URLSearchParams(location.search).has('nosnap') ? () => {} : clampStops(() => trigger)
    const onKey = (e: KeyboardEvent) => {
      if (isTyping(e.target) || e.defaultPrevented) return
      if (e.key === 'ArrowDown' && window.scrollY < trigger.end) {
        e.preventDefault()
        scrollToY(trigger.end)
      } else if (e.key === 'ArrowUp' && window.scrollY <= trigger.end + 1) {
        e.preventDefault()
        scrollToY(trigger.start)
      }
    }
    addEventListener('keydown', onKey)
    // Content that arrives later (the plan, the letter, the calendar) changes the page's height.
    let raf = 0
    const ro = new ResizeObserver(() => {
      cancelAnimationFrame(raf)
      raf = requestAnimationFrame(() => ScrollTrigger.refresh())
    })
    ro.observe(root)
    return () => {
      ro.disconnect()
      cancelAnimationFrame(raf)
      removeEventListener('keydown', onKey)
      unsnap()
      barPin?.kill()
      trigger.kill()
      st.current = null
    }
  }, [motion, mobile, distance, armed])

  // Without the morph there is no pin, but the face and the day are still the two
  // stops a gesture moves between.
  useLayoutEffect(() => {
    if (motion || !armed) return
    const face = home.current?.querySelector<HTMLElement>('.face-still')
    if (!face) return
    return clampStops(() => ({ start: 0, end: face.offsetHeight }))
  }, [motion, armed])

  // Every landing spot is measured from rendered text, so the timeline is rebuilt
  // whenever what is on the face or where it lands could have moved.
  const shape = [
    choreo,
    compactLanding,
    prefs.showArc,
    next?.id,
    label,
    rest?.name,
    rest?.of,
    facts?.eyebrow,
    facts?.wait,
    facts?.span,
    face?.of,
    session?.started_at,
    session?.paused_at,
    !!landing,
    strip?.index,
    strip?.items.length,
    session?.leaf_id,
    session?.leaf_title,
    session?.phase,
    session?.round,
    over,
    sessionHint,
    visible.map((ev) => ev.id).join(','),
    notice?.id,
  ].join('|')
  const [layout, relayout] = useState(0)
  useEffect(() => {
    if (!motion) return
    const bump = () => relayout((n) => n + 1)
    ScrollTrigger.addEventListener('refresh', bump)
    return () => ScrollTrigger.removeEventListener('refresh', bump)
  }, [motion])

  useLayoutEffect(() => {
    if (!choreo) {
      setReady(false)
      return
    }
    let stale = false
    const build = () => {
      if (stale) return
      const el = stage.current
      if (!el) return
      if (tl.current) clearTimeline(tl.current)
      const timeline = gsap.timeline({ paused: true })
      const q = (sel: string) => el.querySelector<HTMLElement>(sel)
      const qa = (sel: string) => [...el.querySelectorAll<HTMLElement>(sel)]
      const to = (targets: HTMLElement[], vars: gsap.TweenVars, at: number) => {
        if (targets.length) timeline.to(targets, vars, at)
      }
      const from = (targets: HTMLElement[], vars: gsap.TweenVars, at: number) => {
        if (targets.length) timeline.from(targets, vars, at)
      }
      if (compactLanding) {
        travel(timeline, q('.face-big .gauge-ring'), q('.home-face.compact .gauge-ring'), { mode: 'box' })
        travel(timeline, q('.face-big .gauge-num'), q('.home-face.compact .gauge-num'), { mode: inSession ? 'box' : 'text' })
        travel(timeline, q('.face-big .gauge-name, .face-big .home-title'), q('.home-face.compact .home-head-name, .home-face.compact .gauge-name'))
        travel(timeline, q('.face-big .gauge-sub'), q('.home-face.compact .home-head .gauge-sub, .home-face.compact .gauge-sub'))
        travel(timeline, q('.face-big .gauge-of'), q('.home-face.compact .home-head .gauge-of'))
        if (inSession) {
          // The controls settle in once the ring has cleared the header row.
          from(qa('.home-face.compact .btn-round, .home-face.compact .btn-fill'), { autoAlpha: 0, scale: 0.85, duration: 0.3, ease: 'power2.out' }, 0.65)
          from(qa('.home-sheet'), { autoAlpha: 0, y: 24, duration: 0.3, ease: 'power2.out' }, 0.62)
        }
        if (!q('.home-face.compact')) to(qa('.face-big .home-text, .face-big .gauge-ring, .face-big .gauge-centre'), { autoAlpha: 0, y: -20, duration: 0.4, ease: 'power2.in' }, 0.2)
        from(qa('.home-today .dayline'), { autoAlpha: 0, y: 28, duration: 0.4, ease: 'power2.out' }, 0.35)
        from(qa('.home-list li'), { autoAlpha: 0, y: 24, duration: 0.35, ease: 'power2.out', stagger: capped(0.04, qa('.home-list li').length) }, 0.42)
        from(qa('.home-today .close-day, .home-today .sofar'), { autoAlpha: 0, y: 24, duration: 0.35, ease: 'power2.out' }, 0.42)
        from(qa('.home-today .jot-wrap'), { autoAlpha: 0, y: 24, duration: 0.35, ease: 'power2.out' }, 0.5)
      } else {
        const ring = q('.face-big .gauge-ring') as SVGSVGElement | null
        const bar = q('.today-bar')
        if (ring && bar) {
          const paths = [...ring.querySelectorAll('path')]
          const flat = (t: number, line?: ArcLine, width = STROKE) => {
            const d = arcPath(t, line)
            for (const p of paths) {
              p.setAttribute('d', d)
              p.setAttribute('stroke-width', width.toFixed(2))
            }
          }
          flat(0)
          const sr = ring.getBoundingClientRect()
          const br = bar.getBoundingClientRect()
          const k = sr.width / VB
          const line: ArcLine = [(br.left - sr.left) / k, (br.right - sr.left) / k, (br.top + br.height / 2 - sr.top) / k]
          const thin = br.height / k
          const fl = { t: 0 }
          timeline
            .to(fl, { t: 1, duration: 1, ease: 'power2.inOut', onUpdate: () => flat(fl.t, line, STROKE + (thin - STROKE) * fl.t) }, 0)
            .to(ring, { autoAlpha: 0, duration: 0.015, ease: 'none' }, 0.985)
            .from(bar, { autoAlpha: 0, duration: 0.015, ease: 'none' }, 0.985)
        } else {
          if (ring) to([ring as unknown as HTMLElement], { autoAlpha: 0, duration: 0.4, ease: 'none' }, 0.2)
          from(qa('.today-bar'), { autoAlpha: 0, duration: 0.4, ease: 'none' }, 0.6)
        }
        from(qa('.in-word'), { autoAlpha: 0, duration: 0.4, ease: 'none' }, 0.6)
        travel(timeline, q('.face-big .gauge-num'), q('.in-num'))
        travel(timeline, q('.face-big .gauge-name, .face-big .home-title'), q('.today-title'))
        travel(timeline, q('.face-big .gauge-sub'), q('.today-span'))
        travel(timeline, q('.face-big .gauge-of'), q('.today-of'))
        from(qa('.today-eyebrow'), { autoAlpha: 0, duration: 0.4, ease: 'none' }, 0.6)
        from(qa('.today-line'), { autoAlpha: 0, y: 28, duration: 0.45, ease: 'power2.out' }, 0.35)
      }
      to(qa('.face-big .chev, .face-big .face-hint, .face-big .slot:not(.now), .face-big .face-controls, .face-big .now-notice-slot'), { autoAlpha: 0, duration: 0.35 }, 0)
      const surfaceEl = q('.face-big .circle-face')
      if (surfaceEl) timeline.set(surfaceEl, { pointerEvents: 'none' }, 0.02)
      tl.current = timeline
      timeline.progress(st.current?.progress ?? 0)
      setReady(true)
    }
    void document.fonts.ready.then(build)
    return () => {
      stale = true
    }
  }, [shape, layout])

  useEffect(
    () => () => {
      if (tl.current) clearTimeline(tl.current)
      tl.current = null
    },
    [],
  )

  // What sits under the stage fades in as it scrolls up, and away again at the top:
  // the letter, then the calendar, whose silhouettes, windows and rows draw
  // themselves in turn. Rebuilt whenever what is under there changes.
  useLayoutEffect(() => {
    if (!motion) return
    const el = ground.current
    if (!el) return
    let undo: (() => void) | null = null
    let raf = 0
    const arm = () => {
      undo?.()
      const qa = (sel: string) => [...el.querySelectorAll<HTMLElement>(sel)]
      const from = (t: Timeline, targets: HTMLElement[], vars: gsap.TweenVars, at: number) => {
        if (targets.length) t.from(targets, vars, at)
      }
      undo = scrollReveal(
        (t) => {
          from(t, qa('.today-ground > :not(#calendar-slot)'), { autoAlpha: 0, y: 28, duration: 0.8, ease: 'power2.out' }, 0)
          from(t, qa('#calendar-slot'), { autoAlpha: 0, y: 40, duration: 1, ease: 'power2.out' }, mobile ? 0 : 0.25)
          from(t, qa('.ws-seg'), { scaleY: 0, transformOrigin: 'top', duration: 0.6, ease: 'power2.out', stagger: capped(0.04, qa('.ws-seg').length) }, 0.35)
          from(t, qa('.cal-line .cal-band'), { scaleX: 0, transformOrigin: 'left center', duration: 0.6, ease: 'power2.out', stagger: capped(0.1, qa('.cal-line .cal-band').length) }, 0.6)
          from(t, qa('.cal-line .dl-label, .cal-line .dl-now'), { autoAlpha: 0, duration: 0.4 }, 1.0)
          from(t, qa('.cal-list li'), { autoAlpha: 0, y: 10, duration: 0.5, ease: 'power2.out', stagger: capped(0.08, qa('.cal-list li').length) }, 0.85)
          from(t, qa('.week'), { autoAlpha: 0, y: 36, duration: 1, ease: 'power2.out' }, 0.45)
          from(t, qa('.week .band'), { autoAlpha: 0, y: 10, duration: 0.6, ease: 'power2.out', stagger: capped(0.05, qa('.week .band').length) }, 0.9)
        },
        { trigger: el, start: mobile ? 'clamp(top 92%)' : 'clamp(top 88%)', end: mobile ? 'clamp(top 45%)' : 'clamp(top 30%)' },
      )
      ScrollTrigger.refresh()
    }
    arm()
    const mo = new MutationObserver(() => {
      cancelAnimationFrame(raf)
      raf = requestAnimationFrame(arm)
    })
    mo.observe(el, { childList: true, subtree: true })
    return () => {
      mo.disconnect()
      cancelAnimationFrame(raf)
      undo?.()
    }
  }, [motion, mobile])

  // A session starting or ending changes the face, so the page goes back to it,
  // and what the face now says arrives rather than appears.
  useEffect(() => {
    if (window.scrollY > 0) scrollToY(0)
    if (inSession) rise(home.current?.querySelector('.gauge-centre'), 14)
  }, [inSession])

  const chevron = (
    <button className="chev" aria-label={t('nav.today')} onClick={() => st.current && scrollToY(st.current.end)}>
      <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M6 14l6-6 6 6" /></svg>
    </button>
  )

  const cls = [
    'home',
    mobile ? 'mobile' : 'desktop',
    inSession ? 'in-session' : '',
    motion ? 'motion' : 'still',
    ready ? 'morph-ready' : '',
    prefs.showArc ? '' : 'no-arc',
  ]
    .filter(Boolean)
    .join(' ')

  return (
    <div ref={home} className={cls}>
      {briefOpen && brief && <BriefSheet text={brief.content} onClose={closeBrief} />}
      <section ref={stage} className="stage" aria-label={t('nav.today')}>
        {motion ? (
          <div className="face-big">
            {bigFace}
            {chevron}
          </div>
        ) : (
          <div className="face-still">
            {bigFace}
          </div>
        )}
        {motion && (compactLanding ? compactHeader : hero)}
        {motion && session && mobile && (
          <div className="home-sheet">
            {doneButton}
            <Jot flow placeholder={t('jot.tellNote')} openTalk={openTalk} openConversation={openConversation} />
          </div>
        )}
        {compactLanding ? today : events && <section className="today-line"><DayLine events={visible} calendar={day?.calendar} now={now} nextId={next?.id} hoverId={hoverId} onHover={setHoverId} end={dayLineEnd(prefs.dayEnd)} onBrief={brief ? openBrief : undefined} />{closeDay}{list}</section>}
      </section>
      <section ref={ground} className="today-ground">
        <section id="calendar-slot">
          <CalendarSection
            notify={notify}
            refresh={refresh}
            onChanged={onChanged}
            day={day}
            blockItems={blockItems}
          />
        </section>
      </section>
    </div>
  )
}
