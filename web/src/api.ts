import { t } from './i18n'
import type { Mic, MicPatch } from './mic'
import type { ModelOffer, ModelPick } from './models'
import type {
  AdminGate,
  AdminLog,
  AdminStatus,
  AdminTraces,
  AdminUser,
  AlertPatch,
  CalendarEntry,
  CalendarKind,
  Carried,
  Conversation,
  DayView,
  FailureReason,
  FlattenResult,
  LiveTurn,
  Goal,
  GoalState,
  InboxItem,
  InboxPage,
  InspectUser,
  Invite,
  InviteCreated,
  JoinInfo,
  Me,
  MemoryFact,
  MemoryHit,
  NewStep,
  NewTask,
  Outage,
  PlanEvent,
  QueueEntry,
  Passkey,
  AboutDoc,
  BuiltPrompt,
  PromptKind,
  RunOrder,
  SecurityState,
  SessionStart,
  Settings,
  SettingsSaved,
  Tuning,
  NewShare,
  Share,
  ShareInfo,
  ShareMessage,
  SharePatch,
  ShareThread,
  ShareVisit,
  ShareTurn,
  SqlResult,
  TalkMessage,
  TalkPending,
  TalkReply,
  TaskCreated,
  TaskNode,
  TaskNotify,
  TaskState,
  TaskUpdate,
  TaskUrgency,
  VoiceChoice,
  KeyKind,
  LlmKey,
  Token,
  TokenCreated,
  TokenScope,
  TotpEnrolment,
  TraceDetail,
  TriggerLogEntry,
  WorkSession,
} from './types'
import type {
  AssertionJSON,
  CreationChallenge,
  RegistrationJSON,
  RequestChallenge,
} from './webauthn'

export const WRITABLE_SETTINGS = [
  'display_name',
  'timezone',
  'timezone_auto',
  'nightly_time',
  'close_day_time',
  'chores_times',
  'calls_until',
  'morning_until',
  'brief_time',
  'template',
  'show_arc_between_sessions',
  'counter',
  'nightly_enabled',
  'checkins_enabled',
  'triggers_per_day',
  'pomodoro_enabled',
  'pomodoro_work_min',
  'pomodoro_break_min',
  'session_end_notify',
  'overrun_wakes',
  'show_triggers',
  'idle_nudge_min',
  'ring_for',
  'voice_voice',
  'voice_cue',
  'matrix_send',
  'matrix_ping',
  'language',
  'model',
  'effort',
  'day_start',
  'tuning',
] as const

export type WritableSetting = (typeof WRITABLE_SETTINGS)[number]

// Tuning travels as only the values that changed.
export type SettingsPatch = Partial<Omit<Pick<Settings, WritableSetting>, 'tuning'>> & { tuning?: Partial<Tuning> }

type NewTaskOpts = {
  duration_min?: number
  parent_id?: number
  is_now?: boolean
  due_at?: string | null
  due_on?: string | null
  url?: string
  notify?: TaskNotify
  progress?: number
  category?: string
  goal_id?: number
  children?: NewTask[]
}

type NewGoal = { title: string; description?: string; due_at?: string | null; due_on?: string | null }

type GoalPatch = {
  title?: string
  description?: string
  state?: GoalState
  due_at?: string | null
  due_on?: string | null
}

// A calendar entry recurs on `days` or happens once on `on_date`, never both.
type CalendarFields = {
  title: string
  kind: CalendarKind
  quiet: boolean
  start_time: string
  end_time: string
  days: number
  on_date: string | null
}

type TaskPatch = {
  state?: TaskState
  is_now?: boolean
  notes?: string
  due_at?: string | null
  due_on?: string | null
  url?: string
  notify?: TaskNotify
  progress?: number
  category?: string
  urgency?: TaskUrgency
  // null detaches the task from whatever goal it was on.
  goal_id?: number | null
  // null makes it a root.
  parent_id?: number | null
  // 0-based among its siblings after any parent change; past the end is last.
  position?: number
}

// `reason` says why the assistant could not answer; `detail` is the provider's
// own words, sent to admins only.
export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
    public reason?: FailureReason,
    public detail?: string,
  ) {
    super(message)
  }
}

let onUnauthorized: (() => void) | null = null

// Lets the shell drop back to the login screen when any request finds the session expired.
export function setOnUnauthorized(fn: () => void) {
  onUnauthorized = fn
}

// Keepalive keeps a request started during `pagehide` alive past the unload; it
// carries a body cap, so a rare oversized payload goes out the ordinary way.
const KEEPALIVE_MAX_BODY = 60_000

// `quiet401` is for admin elevation, where a 401 means the grant is gone rather
// than the session.
type Options = RequestInit & { quiet401?: boolean }

async function request<T>(path: string, init?: Options): Promise<T> {
  const method = init?.method?.toUpperCase()
  if (!method || method === 'GET' || method === 'HEAD') return send<T>(path, init)
  try {
    return await send<T>(path, init)
  } finally {
    staleAll()
  }
}

async function send<T>(path: string, init?: Options): Promise<T> {
  const { quiet401, ...rest } = init ?? {}
  const body = rest.body
  const res = await fetch(path, {
    headers: body ? { 'Content-Type': 'application/json' } : undefined,
    keepalive: typeof body === 'string' ? body.length <= KEEPALIVE_MAX_BODY : true,
    ...rest,
  })
  if (!res.ok) {
    if (res.status === 401 && path !== '/api/login' && !quiet401) onUnauthorized?.()
    let message = t('api.failed', { status: res.status })
    let reason: FailureReason | undefined
    let detail: string | undefined
    try {
      const body: unknown = await res.json()
      if (typeof body === 'object' && body !== null) {
        const fields = body as { error?: unknown; reason?: unknown; detail?: unknown }
        if (typeof fields.error === 'string') message = fields.error
        if (typeof fields.reason === 'string') reason = fields.reason as FailureReason
        if (typeof fields.detail === 'string') detail = fields.detail
      }
    } catch {
      // no JSON body on this error
    }
    throw new ApiError(res.status, message, reason, detail)
  }
  const text = await res.text()
  return (text ? JSON.parse(text) : undefined) as T
}

// Surface reads are kept and served again until a write, a server event or age
// makes them stale; a stale one that cannot be refetched is served as it was.
const KEPT_MS = 5 * 60_000
const kept = new Map<string, { value: unknown; at: number; era: number }>()
const inFlight = new Map<string, { promise: Promise<unknown>; era: number }>()
let era = 0

export function staleAll() {
  era += 1
}

// A failure the server did not choose: no answer, or a gateway or server error.
function unreachable(e: unknown): boolean {
  return !(e instanceof ApiError) || e.status >= 500
}

// `fresh` asks the server whatever is kept, for a caller watching for a change.
function keep<T>(path: string, fresh = false): Promise<T> {
  const hit = kept.get(path)
  if (!fresh && hit && hit.era === era && Date.now() - hit.at < KEPT_MS) return Promise.resolve(structuredClone(hit.value) as T)
  const running = inFlight.get(path)
  if (!fresh && running && running.era === era) return running.promise as Promise<T>
  const asked = era
  const promise = send<T>(path)
    .then(
      (value) => {
        if (asked === era) kept.set(path, { value: structuredClone(value), at: Date.now(), era: asked })
        return value
      },
      (e: unknown) => {
        if (hit && unreachable(e)) return structuredClone(hit.value) as T
        throw e
      },
    )
    .finally(() => {
      if (inFlight.get(path)?.promise === promise) inFlight.delete(path)
    })
  inFlight.set(path, { promise, era: asked })
  return promise
}

export function forgetKept() {
  kept.clear()
  inFlight.clear()
  staleAll()
}

export const api = {
  me: () => request<Me>('/api/me'),
  login: (username: string, password: string) =>
    request<void>('/api/login', { method: 'POST', body: JSON.stringify({ username, password }) }),
  logout: () => request<void>('/api/logout', { method: 'POST' }),
  onboardingDone: () => request<void>('/api/onboarding/done', { method: 'POST' }),
  join: {
    info: (token: string) => request<JoinInfo>(`/api/join/${encodeURIComponent(token)}`),
    // 404 once the invite is used, revoked or expired; 409 when the username is taken.
    submit: (token: string, username: string, password: string) =>
      request<void>(`/api/join/${encodeURIComponent(token)}`, {
        method: 'POST',
        body: JSON.stringify({ username, password }),
      }),
  },
  day: (date: string) => keep<DayView>(`/api/day/${date}`),
  planRange: (from: string, to: string) =>
    keep<{ days: Record<string, PlanEvent[]> }>(
      `/api/plan/range?${new URLSearchParams({ from, to }).toString()}`,
    ),
  carry: (date: string) => request<Carried>(`/api/plan/${date}/carry`, { method: 'POST' }),
  eventAction: (id: number, action: 'done' | 'drop') =>
    request<void>(`/api/events/${id}/${action}`, { method: 'POST' }),
  shift: (id: number, minutes: number) =>
    request<void>(`/api/events/${id}/shift`, { method: 'POST', body: JSON.stringify({ minutes }) }),
  snooze: (id: number, minutes: number) =>
    request<void>(`/api/events/${id}/snooze`, { method: 'POST', body: JSON.stringify({ minutes }) }),
  setEventAlert: (id: number, alert: boolean) =>
    request<void>(`/api/events/${id}/alert`, { method: 'POST', body: JSON.stringify({ alert }) }),
  moveTomorrow: (id: number) =>
    request<{ event_id: number; date: string }>(`/api/events/${id}/move_tomorrow`, {
      method: 'POST',
    }),
  tasks: () => keep<TaskNode[]>('/api/tasks'),
  addTask: (title: string, opts?: NewTaskOpts) =>
    request<TaskCreated>('/api/tasks', { method: 'POST', body: JSON.stringify({ title, ...opts }) }),
  // The server rejects unknown fields, and undefined keys drop out of the body,
  // so a patch carries exactly the fields the caller set.
  patchTask: (id: number, patch: TaskPatch) =>
    request<TaskUpdate>(`/api/tasks/${id}`, { method: 'PATCH', body: JSON.stringify(patch) }),
  splitTask: (id: number, steps: NewStep[]) =>
    request<TaskNode>(`/api/tasks/${id}/split`, {
      method: 'POST',
      body: JSON.stringify({ steps }),
    }),
  flattenTask: (id: number) =>
    request<FlattenResult>(`/api/tasks/${id}/flatten`, { method: 'POST' }),
  // Every state, so a caller that only wants the open ones says so itself.
  goals: () => keep<Goal[]>('/api/goals'),
  addGoal: (fields: NewGoal) =>
    request<Goal>('/api/goals', { method: 'POST', body: JSON.stringify(fields) }),
  patchGoal: (id: number, patch: GoalPatch) =>
    request<Goal>(`/api/goals/${id}`, { method: 'PATCH', body: JSON.stringify(patch) }),
  // 401 when `current` is wrong, 422 when the new one is too short.
  changePassword: (current: string, next: string) =>
    request<void>('/api/password', {
      method: 'POST',
      body: JSON.stringify({ current, new: next }),
      quiet401: true,
    }),
  llmKey: () => keep<LlmKey | null>('/api/settings/llm-key'),
  // The model an OpenRouter key saved without one runs on; null when it must name one.
  llmKeyDefault: () => keep<{ model: string | null }>('/api/settings/llm-key/default'),
  saveLlmKey: (kind: KeyKind, key: string, model: string, base_url: string) =>
    request<LlmKey>('/api/settings/llm-key', { method: 'PUT', body: JSON.stringify({ kind, key, model, base_url }) }),
  removeLlmKey: () => request<void>('/api/settings/llm-key', { method: 'DELETE' }),
  tokens: () => keep<Token[]>('/api/tokens'),
  createToken: (name: string, scope: TokenScope) =>
    request<TokenCreated>('/api/tokens', { method: 'POST', body: JSON.stringify({ name, scope }) }),
  revokeToken: (id: number) => request<void>(`/api/tokens/${id}`, { method: 'DELETE' }),
  conversations: () => keep<Conversation[]>('/api/conversations'),
  triggerLog: () => keep<{ events: TriggerLogEntry[] }>('/api/triggers').then((r) => r.events),
  renameConversation: (id: number, title: string) =>
    request<void>(`/api/conversations/${id}`, {
      method: 'PATCH',
      body: JSON.stringify({ title }),
    }),
  deleteConversation: (id: number) =>
    request<void>(`/api/conversations/${id}`, { method: 'DELETE' }),
  conversationMessages: (id: number) => request<TalkMessage[]>(`/api/conversations/${id}/messages`),
  talkLive: () => request<LiveTurn | null>('/api/talk/live'),
  // Settles once the turn has ended; without an id it stops whichever turn the user has running.
  stopTalk: (conversationId?: number) =>
    request<void>('/api/talk/stop', {
      method: 'POST',
      body: JSON.stringify(conversationId === undefined ? {} : { conversation_id: conversationId }),
    }),
  // A new thread opens with `opensWith`; an existing one keeps its own pick.
  talk: (message: string, conversationId?: number, opensWith?: ModelPick, signal?: AbortSignal) =>
    request<TalkReply | TalkPending>('/api/talk', {
      method: 'POST',
      signal,
      body: JSON.stringify(
        conversationId === undefined
          ? { message, ...opensWith }
          : { message, conversation_id: conversationId },
      ),
    }),
  models: () => keep<ModelOffer>('/api/models'),
  setConversationModel: (id: number, pick: ModelPick) =>
    request<ModelPick>(`/api/conversations/${id}/model`, { method: 'PUT', body: JSON.stringify(pick) }),
  settings: (fresh = false) => keep<Settings>('/api/settings', fresh),
  presence: () => request<void>('/api/presence', { method: 'POST' }),
  // The server rejects unknown fields, so only the writable keys actually set go on the
  // wire. Bell toggles apply to the template the request leaves selected.
  saveSettings: (patch: SettingsPatch, alerts?: AlertPatch[]) => {
    const body: SettingsPatch & { alerts?: AlertPatch[] } = {}
    for (const key of WRITABLE_SETTINGS) {
      const value = patch[key]
      if (value !== undefined) Object.assign(body, { [key]: value })
    }
    if (alerts?.length) body.alerts = alerts
    return request<SettingsSaved>('/api/settings', { method: 'PUT', body: JSON.stringify(body) })
  },
  aboutGet: () => keep<AboutDoc>('/api/about'),
  debugPrompt: (kind: PromptKind) => request<BuiltPrompt>(`/api/debug/prompt?kind=${kind}`),
  // Blank content clears it.
  aboutPut: (content: string) =>
    request<AboutDoc>('/api/about', { method: 'PUT', body: JSON.stringify({ content }) }),
  // A search covers every category, so `q` and `category` never travel together.
  memoryList: (params: { category?: string; q?: string }) => {
    const search = new URLSearchParams()
    if (params.q) search.set('q', params.q)
    else if (params.category) search.set('category', params.category)
    const query = search.toString()
    return keep<{ items: MemoryHit[] }>(`/api/memory${query ? `?${query}` : ''}`)
  },
  memoryRead: (id: string) => keep<MemoryFact>(`/api/memory/${encodeURIComponent(id)}`),
  memoryEdit: (id: string, patch: { summary?: string; body?: string }) =>
    request<Pick<MemoryFact, 'id' | 'category' | 'summary' | 'body' | 'created'>>(
      `/api/memory/${encodeURIComponent(id)}`,
      { method: 'PATCH', body: JSON.stringify(patch) },
    ),
  memoryForget: (id: string) =>
    request<void>(`/api/memory/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  inboxList: (params: { before?: string; limit?: number } = {}) => {
    const search = new URLSearchParams()
    if (params.before) search.set('before', params.before)
    if (params.limit) search.set('limit', String(params.limit))
    const query = search.toString()
    return keep<InboxPage>(`/api/inbox${query ? `?${query}` : ''}`)
  },
  inboxRead: (id: number) => keep<InboxItem>(`/api/inbox/${id}`),
  inboxRefresh: () =>
    request<{ requested_at: string }>('/api/inbox/refresh', { method: 'POST' }),
  vapidKey: () => request<{ key: string }>('/api/push/vapid_public_key'),
  pushSubscribe: (sub: PushSubscriptionJSON) =>
    request<void>('/api/push/subscribe', { method: 'POST', body: JSON.stringify(sub) }),
  pushUnsubscribe: (endpoint: string) =>
    request<void>('/api/push/unsubscribe', { method: 'POST', body: JSON.stringify({ endpoint }) }),
  voiceLink: (mxid: string) =>
    request<{ mxid: string; state: 'invited'; room_id: string }>('/api/voice/link', {
      method: 'POST',
      body: JSON.stringify({ mxid }),
    }),
  voiceUnlink: () => request<void>('/api/voice/link', { method: 'DELETE' }),
  voiceTest: () => request<{ call_id: string }>('/api/voice/test', { method: 'POST' }),
  voiceVoices: () => keep<{ voices: VoiceChoice[] }>('/api/voice/voices'),
  voiceMics: () => keep<{ mics: Mic[] }>('/api/voice/mics'),
  voiceMicSet: (client: string, patch: MicPatch) =>
    request<Mic>(`/api/voice/mics/${encodeURIComponent(client)}`, { method: 'PUT', body: JSON.stringify(patch) }),
  notifyTest: () => request<{ via: string }>('/api/notify/test', { method: 'POST' }),
  openWorkSession: () => request<WorkSession | null>('/api/sessions/open'),
  outages: () => request<{ outages: Outage[] }>('/api/outages'),
  // Opening one ends whatever was still running, farewell and all.
  startWorkSession: (fields: SessionStart) =>
    request<WorkSession>('/api/sessions', { method: 'POST', body: JSON.stringify(fields) }),
  pauseWorkSession: (id: number) =>
    request<WorkSession>(`/api/sessions/${id}/pause`, { method: 'POST' }),
  resumeWorkSession: (id: number) =>
    request<WorkSession>(`/api/sessions/${id}/resume`, { method: 'POST' }),
  // No leaf: the next open leaf after the current one under the session's task;
  // the leaf stays put when none follows.
  advanceWorkSession: (id: number, leaf_id?: number) =>
    request<WorkSession>(`/api/sessions/${id}/advance`, {
      method: 'POST',
      body: JSON.stringify(leaf_id === undefined ? {} : { leaf_id }),
    }),
  skipBreak: (id: number) =>
    request<WorkSession>(`/api/sessions/${id}/skip_break`, { method: 'POST' }),
  // Rests the running session on another task, keeping its clock.
  pointWorkSession: (id: number, fields: SessionStart) =>
    request<WorkSession>(`/api/sessions/${id}/point`, { method: 'POST', body: JSON.stringify(fields) }),
  // Finishes the current task and moves on to the next; `undoWorkSession` takes the last one back.
  doneWorkSession: (id: number) => request<WorkSession>(`/api/sessions/${id}/done`, { method: 'POST' }),
  undoWorkSession: (id: number) => request<WorkSession>(`/api/sessions/${id}/undo`, { method: 'POST' }),
  // `discard` deletes a session younger than a minute instead of ending it.
  endWorkSession: (id: number, outcome: 'done' | 'stopped', discard = false) =>
    request<{ ended: number | null }>(`/api/sessions/${id}/end`, {
      method: 'POST',
      body: JSON.stringify({ outcome, ...(discard && { discard: true }) }),
    }),
  rounds: () => keep<{ rounds: number }>('/api/sessions/today'),
  // Today's order, then the priority queue behind it.
  candidates: (limit = 5) => keep<QueueEntry[]>(`/api/tasks/candidates?limit=${limit}`),
  setDayOrder: (date: string, task_ids: number[]) =>
    request<RunOrder>(`/api/day/${date}/order`, { method: 'PUT', body: JSON.stringify({ task_ids }) }),
  calendar: () => keep<{ entries: CalendarEntry[] }>('/api/calendar'),
  addCalendarEntry: (fields: CalendarFields) =>
    request<CalendarEntry>('/api/calendar', { method: 'POST', body: JSON.stringify(fields) }),
  // The server rejects unknown fields and keeps whatever the patch leaves out; an empty
  // string is how a date is cleared.
  patchCalendarEntry: (id: number, patch: Partial<CalendarFields>) =>
    request<CalendarEntry>(`/api/calendar/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    }),
  deleteCalendarEntry: (id: number) =>
    request<void>(`/api/calendar/${id}`, { method: 'DELETE' }),
  skipCalendarDate: (id: number, date: string) =>
    request<void>(`/api/calendar/${id}/skip`, { method: 'POST', body: JSON.stringify({ date }) }),
  unskipCalendarDate: (id: number, date: string) =>
    request<void>(`/api/calendar/${id}/skip/${date}`, { method: 'DELETE' }),
  shares: () => keep<Share[]>('/api/shares'),
  createShare: (body: NewShare) => request<Share>('/api/shares', { method: 'POST', body: JSON.stringify(body) }),
  updateShare: (id: number, body: SharePatch) =>
    request<Share>(`/api/shares/${id}`, { method: 'PATCH', body: JSON.stringify(body) }),
  revokeShare: (id: number) => request<void>(`/api/shares/${id}`, { method: 'DELETE' }),
  shareThreads: (id: number) => keep<ShareThread[]>(`/api/shares/${id}/threads`),
  shareVisits: (id: number) => keep<ShareVisit[]>(`/api/shares/${id}/visits`),
  share: {
    info: (token: string) => request<ShareInfo>(`/api/share/${token}`, { quiet401: true }),
    messages: (token: string, thread: number) =>
      request<ShareMessage[]>(`/api/share/${token}/messages?thread=${thread}`, { quiet401: true }),
    send: (token: string, message: string, thread: number | null) =>
      request<ShareTurn>(`/api/share/${token}/messages`, {
        method: 'POST',
        body: JSON.stringify(thread === null ? { message } : { message, thread }),
        quiet401: true,
      }),
  },
}

const SECURITY = '/api/security'

// Proof from a factor the account already holds, which adding or dropping
// another needs once there is one.
export type FactorProof = { code: string } | { assertion: AssertionJSON } | Record<string, never>

// Every mutating call carries the account password: adding or dropping a second
// factor asks for it again, whatever the session already proved.
export const security = {
  state: () => keep<SecurityState>(SECURITY),
  challenge: () => request<RequestChallenge>(`${SECURITY}/challenge`, { method: 'POST' }),
  passkeyChallenge: (password: string, proof: FactorProof = {}) =>
    request<CreationChallenge>(`${SECURITY}/passkeys/challenge`, {
      method: 'POST',
      body: JSON.stringify({ password, ...proof }),
    }),
  addPasskey: (name: string, credential: RegistrationJSON) =>
    request<Passkey>(`${SECURITY}/passkeys`, {
      method: 'POST',
      body: JSON.stringify({ name, credential }),
    }),
  renamePasskey: (id: number, name: string) =>
    request<Passkey>(`${SECURITY}/passkeys/${id}`, {
      method: 'PATCH',
      body: JSON.stringify({ name }),
    }),
  removePasskey: (id: number, password: string, proof: FactorProof = {}) =>
    request<void>(`${SECURITY}/passkeys/${id}`, {
      method: 'DELETE',
      body: JSON.stringify({ password, ...proof }),
    }),
  totpStart: (password: string, proof: FactorProof = {}) =>
    request<TotpEnrolment>(`${SECURITY}/totp/start`, {
      method: 'POST',
      body: JSON.stringify({ password, ...proof }),
    }),
  totpConfirm: (code: string) =>
    request<void>(`${SECURITY}/totp/confirm`, { method: 'POST', body: JSON.stringify({ code }) }),
  totpRemove: (password: string, proof: FactorProof = {}) =>
    request<void>(`${SECURITY}/totp`, { method: 'DELETE', body: JSON.stringify({ password, ...proof }) }),
}

const ADMIN = '/api/admin'

// Every grant-protected route answers 401 when elevation has expired; the panel
// handles that itself rather than dropping the whole session.
const guarded = <T,>(path: string, init?: RequestInit) =>
  request<T>(`${ADMIN}${path}`, { ...init, quiet401: true })

export const admin = {
  gate: () => request<AdminGate>(`${ADMIN}/gate`),
  elevate: (password: string, code?: string) =>
    request<void>(`${ADMIN}/elevate`, {
      method: 'POST',
      body: JSON.stringify(code ? { password, code } : { password }),
      quiet401: true,
    }),
  elevateChallenge: () =>
    request<RequestChallenge>(`${ADMIN}/elevate/challenge`, { method: 'POST', quiet401: true }),
  elevateWithPasskey: (password: string, assertion: AssertionJSON) =>
    request<void>(`${ADMIN}/elevate`, {
      method: 'POST',
      body: JSON.stringify({ password, assertion }),
      quiet401: true,
    }),
  drop: () => request<void>(`${ADMIN}/drop`, { method: 'POST' }),
  status: () => guarded<AdminStatus>('/status'),
  users: () => guarded<AdminUser[]>('/users'),
  createUser: (username: string, password: string, admin: boolean) =>
    guarded<{ id: number }>('/users', {
      method: 'POST',
      body: JSON.stringify({ username, password, admin }),
    }),
  patchUser: (
    id: number,
    patch: { role?: 'admin' | 'member'; disabled?: boolean; password?: string },
  ) => guarded<void>(`/users/${id}`, { method: 'PATCH', body: JSON.stringify(patch) }),
  invites: () => guarded<Invite[]>('/invites'),
  createInvite: (fields: { admin: boolean; username?: string; days: number }) =>
    guarded<InviteCreated>('/invites', { method: 'POST', body: JSON.stringify(fields) }),
  revokeInvite: (id: number) => guarded<void>(`/invites/${id}`, { method: 'DELETE' }),
  revokeSessions: (id: number) =>
    guarded<{ revoked: number }>(`/users/${id}/revoke_sessions`, { method: 'POST' }),
  log: (params: { limit?: number; kind?: string; before_id?: number }) => {
    const search = new URLSearchParams()
    if (params.limit !== undefined) search.set('limit', String(params.limit))
    if (params.kind) search.set('kind', params.kind)
    if (params.before_id !== undefined) search.set('before_id', String(params.before_id))
    const query = search.toString()
    return guarded<AdminLog>(`/log${query ? `?${query}` : ''}`)
  },
  traces: (params: { limit?: number; kind?: string; outcome?: string; before_id?: number }) => {
    const search = new URLSearchParams()
    if (params.limit !== undefined) search.set('limit', String(params.limit))
    if (params.kind) search.set('kind', params.kind)
    if (params.outcome) search.set('outcome', params.outcome)
    if (params.before_id !== undefined) search.set('before_id', String(params.before_id))
    const query = search.toString()
    return guarded<AdminTraces>(`/traces${query ? `?${query}` : ''}`)
  },
  trace: (id: number) => guarded<TraceDetail>(`/traces/${id}`),
  inspectUser: (id: number) => guarded<InspectUser>(`/inspect/users/${id}`),
  putConfig: (id: number, toml: string) =>
    guarded<void>(`/inspect/users/${id}/config`, {
      method: 'PUT',
      body: JSON.stringify({ toml }),
    }),
  conversationMessages: (id: number, cid: number) =>
    guarded<TalkMessage[]>(`/inspect/users/${id}/conversations/${cid}`),
  memoryGet: (id: number, mid: string) =>
    guarded<{ content: string }>(`/inspect/users/${id}/memory/${encodeURIComponent(mid)}`),
  memoryPut: (id: number, mid: string, content: string) =>
    guarded<void>(`/inspect/users/${id}/memory/${encodeURIComponent(mid)}`, {
      method: 'PUT',
      body: JSON.stringify({ content }),
    }),
  sql: (sql: string) =>
    guarded<SqlResult>('/inspect/sql', { method: 'POST', body: JSON.stringify({ sql }) }),
}
