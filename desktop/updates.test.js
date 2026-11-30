'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const { followsNightly, installsQuietly, updateMode } = require('./updates')

const packaged = { packaged: true, dev: false }

test('Windows installs, AppImages and Linux packages update themselves', () => {
  assert.equal(updateMode({ ...packaged, platform: 'win32' }), 'self')
  assert.equal(updateMode({ ...packaged, platform: 'linux', env: { APPIMAGE: '/opt/Note.AppImage' } }), 'self')
  for (const packageType of ['deb', 'rpm', 'pacman']) {
    assert.equal(updateMode({ ...packaged, platform: 'linux', packageType }), 'self')
  }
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
