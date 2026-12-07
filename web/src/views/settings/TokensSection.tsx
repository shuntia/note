import { useState, type FormEvent } from 'react'
import { api, ApiError } from '../../api'
import { useLoad } from '../../hooks'
import { t, type Key } from '../../i18n'
import type { Token, TokenCreated, TokenScope } from '../../types'
import { dayOf, type Notify } from './common'

export type Client = 'claude' | 'codex' | 'other'

const CLIENTS: { id: Client; key: Key }[] = [
  { id: 'claude', key: 'settings.tokens.claudeCode' },
  { id: 'codex', key: 'settings.tokens.codex' },
  { id: 'other', key: 'settings.tokens.other' },
]

const SCOPES: { id: TokenScope; key: Key }[] = [
  { id: 'read', key: 'settings.tokens.read' },
  { id: 'write', key: 'settings.tokens.write' },
]

const CLIENT_KEY = 'note.mcpClient'

export function lastClient(): Client {
  try {
    const kept = localStorage.getItem(CLIENT_KEY)
    return CLIENTS.some((c) => c.id === kept) ? (kept as Client) : 'claude'
  } catch {
    return 'claude'
  }
}

export function rememberClient(client: Client): void {
  try {
    localStorage.setItem(CLIENT_KEY, client)
  } catch {
    // storage blocked; the tab holds until the page reloads
  }
}

// What a client needs to reach Note's /mcp with this token.
export function clientSetup(client: Client, token: string, origin: string): string {
  const url = `${origin}/mcp`
  const header = `Authorization: Bearer ${token}`
  const lines: Record<Client, string[]> = {
    claude: [`claude mcp add --transport http note ${url} --header "${header}"`],
    codex: [
      '# ~/.codex/config.toml',
      '[mcp_servers.note]',
      `url = "${url}"`,
      'bearer_token_env_var = "NOTE_TOKEN"',
      '',
      `export NOTE_TOKEN=${token}`,
    ],
    other: [url, header],
  }
  return lines[client].join('\n')
}

export async function copied(text: string): Promise<boolean> {
  if (typeof navigator === 'undefined' || !navigator.clipboard) return false
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    return false
  }
}

export function ScopeSwitch({ value, onPick }: { value: TokenScope; onPick: (scope: TokenScope) => void }) {
  return (
    <div className="seg" role="group" aria-label={t('settings.tokens.scope')}>
      {SCOPES.map((s) => (
        <button key={s.id} type="button" aria-pressed={value === s.id} onClick={() => onPick(s.id)}>
          {t(s.key)}
        </button>
      ))}
    </div>
  )
}

export function TokenReveal({ token, origin }: { token: string; origin: string }) {
  const [client, setClient] = useState<Client>(lastClient)
  const [copyLabel, setCopyLabel] = useState<Key>('markdown.copy')
  const text = clientSetup(client, token, origin)
  const pick = (c: Client) => {
    setClient(c)
    rememberClient(c)
    setCopyLabel('markdown.copy')
  }
  const copy = async () => {
    setCopyLabel((await copied(text)) ? 'markdown.copied' : 'markdown.copyFailed')
  }
  return (
    <div className="set-token-fresh">
      <div className="seg" role="tablist" aria-label={t('settings.tokens.clients')}>
        {CLIENTS.map((c) => (
          <button
            key={c.id}
            type="button"
            role="tab"
            aria-selected={client === c.id}
            aria-pressed={client === c.id}
            onClick={() => pick(c.id)}
          >
            {t(c.key)}
          </button>
        ))}
      </div>
      <div className="code-block set-token-setup" role="tabpanel">
        <pre>
          <code>{text}</code>
        </pre>
        <button type="button" className="code-copy" onClick={() => void copy()}>
          {t(copyLabel)}
        </button>
      </div>
      <span className="set-sub">{t('settings.tokens.copyNow')}</span>
    </div>
  )
}

export function TokenRow({
  token,
  arming,
  onRevoke,
  onDisarm,
}: {
  token: Token
  arming: boolean
  onRevoke: () => void
  onDisarm: () => void
}) {
  const when = token.last_used_at
    ? t('settings.tokens.used', { created: dayOf(token.created_at), used: dayOf(token.last_used_at) })
    : t('settings.tokens.new', { created: dayOf(token.created_at) })
  return (
    <div className="set-row set-token-row">
      <span className="set-row-body">
        <span className="set-label">{token.name}</span>
        <span className="set-sub">
          <span className="set-token-scope" data-scope={token.scope}>
            {t(token.scope === 'write' ? 'settings.tokens.write' : 'settings.tokens.read')}
          </span>
          {` · ${when}`}
        </span>
      </span>
      <button type="button" className="btn-haze small" onClick={onRevoke} onBlur={onDisarm}>
        {arming ? t('settings.tokens.reallyRevoke') : t('settings.tokens.revoke')}
      </button>
    </div>
  )
}

export function TokensSection({ notify }: { notify: Notify }) {
  const [tokens, , setTokens] = useLoad(api.tokens, [])
  const [name, setName] = useState('')
  const [scope, setScope] = useState<TokenScope>('read')
  const [busy, setBusy] = useState(false)
  const [fresh, setFresh] = useState<TokenCreated | null>(null)
  // Revoke is two taps: the first arms the row, the second removes it.
  const [arming, setArming] = useState<number | null>(null)

  const create = async (e: FormEvent) => {
    e.preventDefault()
    const trimmed = name.trim()
    if (!trimmed || busy || !Array.isArray(tokens)) return
    setBusy(true)
    try {
      const made = await api.createToken(trimmed, scope)
      const info: Token = {
        id: made.id,
        name: made.name,
        scope: made.scope,
        created_at: made.created_at,
        last_used_at: made.last_used_at,
      }
      setFresh(made)
      setName('')
      setTokens((all) => (Array.isArray(all) ? [...all, info] : all))
    } catch (err) {
      notify(
        err instanceof ApiError && (err.status === 409 || err.status === 422)
          ? err.message
          : t('settings.tokens.createFailed'),
      )
    } finally {
      setBusy(false)
    }
  }

  const revoke = async (token: Token) => {
    if (arming !== token.id) {
      setArming(token.id)
      return
    }
    setArming(null)
    try {
      await api.revokeToken(token.id)
      setTokens((all) => (Array.isArray(all) ? all.filter((x) => x.id !== token.id) : all))
      if (fresh?.id === token.id) setFresh(null)
    } catch {
      notify(t('settings.tokens.revokeFailed'))
    }
  }

  return (
    <div className="set-fold-body">
      <form className="set-token-form" onSubmit={(e) => void create(e)}>
        <input
          aria-label={t('settings.tokens.name')}
          placeholder={t('settings.tokens.namePlaceholder')}
          maxLength={64}
          spellCheck={false}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <ScopeSwitch value={scope} onPick={setScope} />
        <button
          type="submit"
          className="btn-haze small"
          disabled={busy || !name.trim() || !Array.isArray(tokens)}
        >
          {t('settings.tokens.create')}
        </button>
      </form>
      {fresh && <TokenReveal token={fresh.token} origin={window.location.origin} />}
      {tokens === 'error' && <span className="set-sub">{t('settings.tokens.loadFailed')}</span>}
      {Array.isArray(tokens) && tokens.length === 0 && (
        <span className="set-sub">{t('settings.tokens.none')}</span>
      )}
      {Array.isArray(tokens) &&
        tokens.map((token) => (
          <TokenRow
            key={token.id}
            token={token}
            arming={arming === token.id}
            onRevoke={() => void revoke(token)}
            onDisarm={() => setArming((a) => (a === token.id ? null : a))}
          />
        ))}
    </div>
  )
}
