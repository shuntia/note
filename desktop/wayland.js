'use strict'

/** True on Linux when Electron will draw through Wayland rather than XWayland. */
function onWayland({ platform, env = {}, argv = [] }) {
  if (platform !== 'linux') return false
  const forced = argv.find((a) => a.startsWith('--ozone-platform=') || a.startsWith('--ozone-platform-hint='))?.split('=')[1]
    ?? env.ELECTRON_OZONE_PLATFORM_HINT
  if (forced === 'x11') return false
  if (forced === 'wayland') return true
  return Boolean(env.WAYLAND_DISPLAY) || env.XDG_SESSION_TYPE === 'wayland'
}

const WAYLAND_FEATURES = ['GlobalShortcutsPortal', 'WaylandWindowDecorations']

/**
 * The Chromium switches a Wayland session needs: the portal for the launcher shortcut,
 * client-side decorations where the compositor draws none, and text-input-v3 so fcitx5
 * and IBus reach the page. `NOTE_WAYLAND_IME=0` leaves the input method switches out.
 */
function waylandSwitches({ env = {}, existingFeatures = '' }) {
  const features = [...new Set([...existingFeatures.split(',').filter(Boolean), ...WAYLAND_FEATURES])]
  const switches = [['enable-features', features.join(',')]]
  if (env.NOTE_WAYLAND_IME !== '0') {
    switches.push(['enable-wayland-ime'], ['wayland-text-input-version', env.NOTE_WAYLAND_TEXT_INPUT || '3'])
  }
  return switches
}

module.exports = { onWayland, waylandSwitches }
