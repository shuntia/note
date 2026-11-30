'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const { onWayland, waylandSwitches } = require('./wayland')

test('a Wayland session is seen from its display or session type', () => {
  assert.equal(onWayland({ platform: 'linux', env: { WAYLAND_DISPLAY: 'wayland-1' } }), true)
  assert.equal(onWayland({ platform: 'linux', env: { XDG_SESSION_TYPE: 'wayland' } }), true)
  assert.equal(onWayland({ platform: 'linux', env: { DISPLAY: ':0' } }), false)
  assert.equal(onWayland({ platform: 'darwin', env: { WAYLAND_DISPLAY: 'wayland-1' } }), false)
})

test('a forced X11 platform wins over the session', () => {
  const env = { WAYLAND_DISPLAY: 'wayland-1' }
  assert.equal(onWayland({ platform: 'linux', env, argv: ['--ozone-platform=x11'] }), false)
  assert.equal(onWayland({ platform: 'linux', env: { ...env, ELECTRON_OZONE_PLATFORM_HINT: 'x11' } }), false)
  assert.equal(onWayland({ platform: 'linux', env: {}, argv: ['--ozone-platform-hint=wayland'] }), true)
})

test('features already asked for are kept alongside the Wayland ones', () => {
  const [[name, value]] = waylandSwitches({ existingFeatures: 'Foo,GlobalShortcutsPortal' })
  assert.equal(name, 'enable-features')
  assert.deepEqual(value.split(','), ['Foo', 'GlobalShortcutsPortal', 'WaylandWindowDecorations'])
})

test('the input method switches follow the environment', () => {
  assert.deepEqual(waylandSwitches({}).slice(1), [['enable-wayland-ime'], ['wayland-text-input-version', '3']])
  assert.deepEqual(waylandSwitches({ env: { NOTE_WAYLAND_TEXT_INPUT: '1' } })[2], ['wayland-text-input-version', '1'])
  assert.equal(waylandSwitches({ env: { NOTE_WAYLAND_IME: '0' } }).length, 1)
})
