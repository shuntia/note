import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import type { Token } from '../../types'
import { clientSetup, copied, lastClient, rememberClient, ScopeSwitch, TokenReveal, TokenRow } from './TokensSection'

afterEach(() => vi.unstubAllGlobals())

const TOKEN = 'note_abc123'
const ORIGIN = 'https://note.example.net'

function storage(initial: Record<string, string> = {}) {
  const kept = new Map(Object.entries(initial))
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => kept.get(k) ?? null,
    setItem: (k: string, v: string) => void kept.set(k, v),
  })
  return kept
}

const pressed = (html: string) =>
  [...html.matchAll(/<button[^>]*aria-pressed="(true|false)"[^>]*>([^<]*)<\/button>/g)].map((b) => [b[2], b[1]])

test('the scope switch offers read and write and marks the one picked', () => {
  expect(pressed(renderToStaticMarkup(<ScopeSwitch value="read" onPick={() => {}} />))).toEqual([
    ['Read', 'true'],
    ['Write', 'false'],
  ])
  expect(pressed(renderToStaticMarkup(<ScopeSwitch value="write" onPick={() => {}} />))).toEqual([
    ['Read', 'false'],
    ['Write', 'true'],
  ])
})

test('each row shows its scope', () => {
  const row = (scope: Token['scope']) =>
    renderToStaticMarkup(
      <TokenRow
        token={{ id: 1, name: 'cli', scope, created_at: '2026-12-01T00:00:00Z', last_used_at: null }}
        arming={false}
        onRevoke={() => {}}
        onDisarm={() => {}}
      />,
    )
  expect(row('read')).toMatch(/data-scope="read">Read</)
  expect(row('write')).toMatch(/data-scope="write">Write</)
})

test('each client tab fills in the token and the host', () => {
  expect(clientSetup('claude', TOKEN, ORIGIN)).toBe(
    'claude mcp add --transport http note https://note.example.net/mcp --header "Authorization: Bearer note_abc123"',
  )
  const codex = clientSetup('codex', TOKEN, ORIGIN)
  expect(codex).toContain('[mcp_servers.note]\nurl = "https://note.example.net/mcp"\nbearer_token_env_var = "NOTE_TOKEN"')
  expect(codex.split('\n').at(-1)).toBe('export NOTE_TOKEN=note_abc123')
  expect(codex.split('\n').filter((l) => l.includes(TOKEN))).toHaveLength(1)
  expect(clientSetup('other', TOKEN, ORIGIN)).toBe('https://note.example.net/mcp\nAuthorization: Bearer note_abc123')
})

test('the reveal opens on the remembered tab with its text and a copy button', () => {
  storage({ 'note.mcpClient': 'codex' })
  const html = renderToStaticMarkup(<TokenReveal token={TOKEN} origin={ORIGIN} />)
  const tabs = [...html.matchAll(/role="tab" aria-selected="(true|false)"[^>]*>([^<]*)</g)].map((m) => [m[2], m[1]])
  expect(tabs).toEqual([
    ['Claude Code', 'false'],
    ['Codex', 'true'],
    ['Other', 'false'],
  ])
  expect(html).toContain('export NOTE_TOKEN=note_abc123')
  expect(html).toMatch(/class="code-copy">copy</)
})

test('the chosen tab is remembered and an unknown one falls back to claude code', () => {
  const kept = storage()
  expect(lastClient()).toBe('claude')
  rememberClient('other')
  expect(kept.get('note.mcpClient')).toBe('other')
  expect(lastClient()).toBe('other')
  storage({ 'note.mcpClient': 'nope' })
  expect(lastClient()).toBe('claude')
  vi.stubGlobal('localStorage', {
    getItem: () => {
      throw new Error('blocked')
    },
  })
  expect(lastClient()).toBe('claude')
})

test('copy writes the text to the clipboard and reports a refusal', async () => {
  const writeText = vi.fn(() => Promise.resolve())
  vi.stubGlobal('navigator', { clipboard: { writeText } })
  expect(await copied('abc')).toBe(true)
  expect(writeText).toHaveBeenCalledWith('abc')
  vi.stubGlobal('navigator', { clipboard: { writeText: () => Promise.reject(new Error('denied')) } })
  expect(await copied('abc')).toBe(false)
  vi.stubGlobal('navigator', {})
  expect(await copied('abc')).toBe(false)
})
