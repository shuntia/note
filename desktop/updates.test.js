'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const { followsNightly, installsQuietly, moveScript, pickRelease, squirrelEvent, updateMode } = require('./updates')

const packaged = { packaged: true, dev: false }

test('Windows installs, AppImages and Linux packages update themselves', () => {
  assert.equal(updateMode({ ...packaged, platform: 'win32' }), 'self')
  assert.equal(updateMode({ ...packaged, platform: 'linux', env: { APPIMAGE: '/opt/Note.AppImage' } }), 'self')
  for (const packageType of ['deb', 'rpm', 'pacman']) {
    assert.equal(updateMode({ ...packaged, platform: 'linux', packageType }), 'self')
  }
})

test('a Squirrel install updates through Squirrel', () => {
  assert.equal(updateMode({ ...packaged, platform: 'win32', squirrel: true }), 'squirrel')
})

test('macOS and an unmarked Linux build point at the releases page', () => {
  assert.equal(updateMode({ ...packaged, platform: 'darwin' }), 'page')
  assert.equal(updateMode({ ...packaged, platform: 'linux' }), 'page')
  assert.equal(updateMode({ ...packaged, platform: 'linux', packageType: 'snap' }), 'page')
})

test('dev runs, checkouts and the Nix build never update', () => {
  assert.equal(updateMode({ packaged: true, dev: true, platform: 'win32' }), null)
  assert.equal(updateMode({ packaged: false, dev: false, platform: 'linux', env: { APPIMAGE: '/x' } }), null)
  assert.equal(updateMode({ ...packaged, platform: 'linux', packageType: 'pacman', env: { NOTE_DESKTOP_EXEC: '/nix/store/x/bin/note-desktop' } }), null)
})

test('a nightly build follows nightlies until told otherwise', () => {
  assert.equal(followsNightly(undefined, '0.1.0-nightly.202611300900'), true)
  assert.equal(followsNightly(undefined, '0.1.0'), false)
  assert.equal(followsNightly(false, '0.1.0-nightly.202611300900'), false)
  assert.equal(followsNightly(true, '0.1.0'), true)
})

test('only Windows and the AppImage install while the window is closed', () => {
  assert.equal(installsQuietly({ platform: 'win32' }), true)
  assert.equal(installsQuietly({ platform: 'linux', env: { APPIMAGE: '/opt/Note.AppImage' } }), true)
  assert.equal(installsQuietly({ platform: 'linux' }), false)
  assert.equal(installsQuietly({ platform: 'darwin' }), false)
})

const asset = (name) => ({ name, browser_download_url: `https://example.test/${name}`, size: 10 })
const release = (tag, prerelease, names = ['RELEASES', `Note-Squirrel-Setup-${tag.slice(1)}.exe`]) => ({
  tag_name: tag,
  prerelease,
  draft: false,
  assets: names.map(asset),
})

test('the Squirrel feed is the newest release with one, nightly only when followed', () => {
  const list = [release('v0.1.0-nightly.202612030100', true), release('v0.1.0', false)]
  assert.equal(pickRelease(list, true).tag, 'v0.1.0-nightly.202612030100')
  const stable = pickRelease(list, false)
  assert.equal(stable.feed, 'https://github.com/shuntia/note/releases/download/v0.1.0')
  assert.deepEqual(stable.setup, { name: 'Note-Squirrel-Setup-0.1.0.exe', url: 'https://example.test/Note-Squirrel-Setup-0.1.0.exe', size: 10 })
})

test('releases without a Squirrel feed, drafts and garbage are passed over', () => {
  const list = [
    { ...release('v0.2.0', false), draft: true },
    release('v0.1.9', false, ['Note-Setup-0.1.9.exe', 'latest.yml']),
    null,
    release('v0.1.8', false),
  ]
  assert.equal(pickRelease(list, false).tag, 'v0.1.8')
  assert.equal(pickRelease({ message: 'rate limited' }, false), null)
})

test('Squirrel hooks are read from the arguments', () => {
  assert.equal(squirrelEvent(['Note.exe', '--squirrel-updated', '0.1.1']), 'updated')
  assert.equal(squirrelEvent(['Note.exe', '--squirrel-firstrun']), 'firstrun')
  assert.equal(squirrelEvent(['Note.exe', '--hidden']), null)
  assert.equal(squirrelEvent(['Note.exe', '--squirrel-bogus']), null)
})

test('the move script quotes every path and waits for this process first', () => {
  const script = moveScript({
    pid: 42,
    uninstaller: "C:\\Users\\O'Neil\\Programs\\note\\Uninstall Note.exe",
    installDir: "C:\\Users\\O'Neil\\Programs\\note",
    setup: 'C:\\Temp\\Note-Squirrel-Setup-0.1.0.exe',
    squirrelName: 'note',
    exeName: 'Note.exe',
    hidden: true,
    log: 'C:\\Users\\x\\Note\\update.log',
  })
  const lines = script.split('\n')
  assert.equal(lines[1], 'Wait-Process -Id 42 -Timeout 60')
  assert.match(script, /'_\?=C:\\Users\\O''Neil\\Programs\\note'/)
  assert.match(script, /'note\\Update\.exe'/)
  assert.match(lines[0], /^Start-Transcript -LiteralPath 'C:\\Users\\x\\Note\\update\.log' -Append/)
  assert.match(lines.at(-2), /'--processStart', 'Note\.exe', '--process-start-args', '--hidden'$/)
  assert.ok(lines.findIndex((l) => l.includes('Uninstall')) < lines.findIndex((l) => l.includes('--silent')))
})
