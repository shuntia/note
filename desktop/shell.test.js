'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const { LAUNCHER_HEIGHT, centered, clampZoom, cornerBounds, launcherHeight, micSettingsUrl, ringInfo, spellLanguages, widgetNotice, widgetThread } = require('./shell')

test('a ring without details is an old page that wants the window', () => {
  assert.equal(ringInfo(undefined), null)
  assert.equal(ringInfo('x'), null)
  assert.deepEqual(ringInfo({}), { title: null })
  assert.deepEqual(ringInfo({ title: '  Morning check-in ' }), { title: 'Morning check-in' })
  assert.deepEqual(ringInfo({ title: 42 }), { title: null })
  assert.equal(ringInfo({ title: 'あ'.repeat(200) }).title.length, 80)
})

test('the popup sits in the top-right corner of the work area', () => {
  const area = { x: 100, y: 30, width: 1920, height: 1050 }
  assert.deepEqual(cornerBounds(area, { width: 300, height: 90 }, 16), { x: 1704, y: 46, width: 300, height: 90 })
})

test('mic privacy settings exist on macOS and Windows only', () => {
  assert.match(micSettingsUrl('darwin'), /^x-apple\.systempreferences:.*Privacy_Microphone$/)
  assert.equal(micSettingsUrl('win32'), 'ms-settings:privacy-microphone')
  assert.equal(micSettingsUrl('linux'), null)
})

test('the launcher sits centred on the screen', () => {
  const area = { x: 0, y: 24, width: 1920, height: 1056 }
  assert.deepEqual(centered(area, { width: 640, height: 60 }), { x: 640, y: 522, width: 640, height: 60 })
})

test('the launcher grows with its reply up to a cap', () => {
  assert.equal(launcherHeight(10), LAUNCHER_HEIGHT.min)
  assert.equal(launcherHeight(300.2), 301)
  assert.equal(launcherHeight(5000), LAUNCHER_HEIGHT.max)
  assert.equal(launcherHeight(NaN), LAUNCHER_HEIGHT.min)
})

test('zoom stays within a readable range', () => {
  assert.equal(clampZoom(9), 5)
  assert.equal(clampZoom(-9), -3)
  assert.equal(clampZoom(1.5), 1.5)
  assert.equal(clampZoom(undefined), 0)
})

test('spellcheck takes the wanted languages the platform has', () => {
  assert.deepEqual(spellLanguages(['en-GB', 'en-US', 'fr'], ['en-US', 'ja']), ['en-US'])
  assert.deepEqual(spellLanguages(['en-GB', 'ja-JP'], ['en-US', 'ja']), ['en-GB', 'ja-JP'])
  assert.deepEqual(spellLanguages([], ['en-US']), [])
})

test('shell binds are canonical chords or F keys', () => {
  const { accelerator } = require('./shell')
  assert.equal(accelerator('Shift+CommandOrControl+K'), 'CommandOrControl+Shift+K')
  assert.equal(accelerator('Alt+Space'), 'Alt+Space')
  assert.equal(accelerator('F9'), 'F9')
  assert.equal(accelerator('K'), null)
  assert.equal(accelerator('Shift+K'), null)
  assert.equal(accelerator('Ctrl+Ctrl+K'), null)
  assert.equal(accelerator('Hyper+K'), null)
  assert.equal(accelerator('CommandOrControl+'), null)
  assert.equal(accelerator(42), null)
})

test('saved binds fall back to the defaults, and null stays unbound', () => {
  const { BIND_DEFAULTS, shellBinds, acceleratorLabel } = require('./shell')
  assert.deepEqual(shellBinds(undefined), BIND_DEFAULTS)
  const binds = shellBinds({ launcher: 'Alt+Space', quit: null, settings: 'nonsense', extra: 'Alt+X' })
  assert.equal(binds.launcher, 'Alt+Space')
  assert.equal(binds.quit, null)
  assert.equal(binds.settings, BIND_DEFAULTS.settings)
  assert.equal('extra' in binds, false)
  assert.equal(acceleratorLabel('CommandOrControl+Shift+Space', 'darwin'), '⌘⇧Space')
  assert.equal(acceleratorLabel('CommandOrControl+Shift+Space', 'linux'), 'Ctrl+Shift+Space')
})

test('a widget notice keeps its words short and its thread only as a number', () => {
  assert.equal(widgetNotice(null), null)
  assert.equal(widgetNotice({ title: ' ', body: '' }), null)
  assert.deepEqual(widgetNotice({ title: ' Note ', body: 'Start the essay?', thread: 7 }), { title: 'Note', body: 'Start the essay?', thread: 7 })
  assert.equal(widgetNotice({ title: 'x', thread: '7' }).thread, null)
  assert.equal([...widgetNotice({ body: 'あ'.repeat(500) }).body].length, 240)
})

test("a widget thread keeps the latest of Note's and the user's lines", () => {
  assert.equal(widgetThread({}), null)
  const lines = Array.from({ length: 40 }, (_, i) => ({ who: i % 2 ? 'note' : 'me', text: `line ${i}` }))
  const out = widgetThread({ thread: 3, lines: [...lines, { who: 'tool', text: 'x' }, { who: 'me', text: '  ' }], pending: true })
  assert.equal(out.thread, 3)
  assert.equal(out.pending, true)
  assert.equal(out.lines.length, 29, 'the last thirty, less the blank one')
  assert.deepEqual(out.lines.at(-1), { who: 'note', text: 'line 39' })
})
