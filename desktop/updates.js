'use strict'

const RELEASES_URL = 'https://github.com/shuntia/note/releases'
const CHECK_EVERY_MS = 4 * 60 * 60 * 1000
const LINUX_PACKAGES = ['deb', 'rpm', 'pacman']

/**
 * How this build gets a newer version: 'squirrel' for a Squirrel.Windows install, which stages
 * each version beside the running one; 'self' when electron-updater can replace it (Windows
 * NSIS, AppImage, and the deb/rpm/pacman packages electron-builder marks with
 * `resources/package-type`); 'page' when the releases page is the way (macOS is unsigned);
 * null when something else owns it (dev, Nix).
 */
function updateMode({ platform, packaged, dev, env = {}, packageType = null, squirrel = false }) {
  if (dev || !packaged || env.NOTE_DESKTOP_EXEC) return null
  if (platform === 'win32') return squirrel ? 'squirrel' : 'self'
  if (platform === 'linux') return env.APPIMAGE || LINUX_PACKAGES.includes(packageType) ? 'self' : 'page'
  if (platform === 'darwin') return 'page'
  return null
}

/** Where an update installs in seconds without asking: the NSIS one-click installer and the AppImage. */
const installsQuietly = ({ platform, env = {} }) => platform === 'win32' || (platform === 'linux' && Boolean(env.APPIMAGE))

// A start this soon after a quiet install is its relaunch, which goes back to the tray.
const QUIET_RELAUNCH_MS = 2 * 60 * 1000

/** Nightlies are followed when chosen, and by default on a build that is itself one. */
const followsNightly = (saved, version) => (typeof saved === 'boolean' ? saved : /-/.test(version))

const SQUIRREL_SETUP = /-Squirrel-Setup-.+\.exe$/

/**
 * The newest release carrying a Squirrel feed, from GitHub's release list (newest first):
 * its feed URL and its Squirrel installer.
 */
function pickRelease(list, nightly) {
  if (!Array.isArray(list)) return null
  for (const r of list) {
    if (!r || r.draft || (r.prerelease && !nightly) || typeof r.tag_name !== 'string') continue
    const assets = Array.isArray(r.assets) ? r.assets : []
    const setup = assets.find((a) => SQUIRREL_SETUP.test(a?.name ?? ''))
    if (!setup || !assets.some((a) => a?.name === 'RELEASES')) continue
    return {
      tag: r.tag_name,
      feed: `${RELEASES_URL}/download/${r.tag_name}`,
      setup: { name: setup.name, url: setup.browser_download_url, size: setup.size },
    }
  }
  return null
}

const SQUIRREL_EVENTS = ['install', 'updated', 'uninstall', 'obsolete', 'firstrun']

/** The hook Squirrel's Update.exe started this process for, if any. */
function squirrelEvent(argv) {
  for (const arg of argv) {
    const m = /^--squirrel-(\w+)$/.exec(arg)
    if (m && SQUIRREL_EVENTS.includes(m[1])) return m[1]
  }
  return null
}

/** The NSIS process a Squirrel copy started by the move waits out, from `--after-pid=N`. */
function afterPid(argv) {
  for (const arg of argv) {
    const m = /^--after-pid=(\d+)$/.exec(arg)
    if (m) return Number(m[1])
  }
  return null
}

module.exports = {
  afterPid,
  CHECK_EVERY_MS,
  QUIET_RELAUNCH_MS,
  RELEASES_URL,
  followsNightly,
  installsQuietly,
  pickRelease,
  squirrelEvent,
  updateMode,
}
