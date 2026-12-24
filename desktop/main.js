'use strict'

const {
  app,
  BrowserWindow,
  Menu,
  Notification,
  Tray,
  clipboard,
  globalShortcut,
  ipcMain,
  nativeImage,
  net,
  powerMonitor,
  powerSaveBlocker,
  screen,
  shell,
  systemPreferences,
} = require('electron')
const { spawn } = require('node:child_process')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')
const { pauseOthers } = require('./media')
const { normalizeServerUrl, resolveServerUrl } = require('./server-url')
const {
  BIND_DEFAULTS,
  LAUNCHER_HEIGHT,
  accelerator,
  acceleratorLabel,
  centered,
  clampZoom,
  cornerBounds,
  launcherHeight,
  micSettingsUrl,
  ringInfo,
  widgetNotice,
  widgetThread,
  shellBinds,
  spellLanguages,
} = require('./shell')
const {
  CHECK_EVERY_MS,
  QUIET_RELAUNCH_MS,
  RELEASES_URL,
  followsNightly,
  afterPid,
  installsQuietly,
  pickRelease,
  squirrelEvent,
  updateMode,
} = require('./updates')
const { onWayland, waylandSwitches } = require('./wayland')
const { snap, cornerOf, glide } = require('./snap')

const BAKED_URL = require('./package.json').noteUrl
const ICONS = path.join(__dirname, 'icons')
const BACKGROUND = '#f0e8de'
const dev = process.argv.includes('--dev')
const wayland = onWayland({ platform: process.platform, env: process.env, argv: process.argv })

if (wayland) {
  const existingFeatures = app.commandLine.getSwitchValue('enable-features')
  for (const sw of waylandSwitches({ env: process.env, existingFeatures })) app.commandLine.appendSwitch(...sw)
}

let server = null
let appUrl = null
let win = null
let setupWin = null
let widgetWin = null
let widgetClock = null
let ringWin = null
let ringShown = null
let ringLimit = null
let ringBounce = null
let launcherWin = null
let pendingOpen = null
let openReady = false
let callHold = null
let tray = null
let quitting = false
let failures = 0
let updater = null
let squirrelUpdater = null
let moveSetup = null
let updateReady = false

const STRINGS = {
  en: {
    show: 'Show',
    hide: 'Hide',
    startAtLogin: 'Start at login',
    reload: 'Reload',
    forceReload: 'Force Reload',
    quit: 'Quit',
    file: 'File',
    edit: 'Edit',
    view: 'View',
    window: 'Window',
    close: 'Close',
    changeServer: 'Change server…',
    nightly: 'Nightly builds',
    checkUpdates: 'Check for updates',
    updateLog: 'Update log',
    restartToUpdate: 'Restart to update',
    updateReady: 'A new version is ready. Click to restart.',
    settings: 'Settings…',
    trayHint: 'Note keeps running in the tray.',
    openLink: 'Open in browser',
    copyLink: 'Copy link',
    addToDictionary: 'Add to dictionary',
    resetZoom: 'Actual Size',
    zoomIn: 'Zoom In',
    zoomOut: 'Zoom Out',
    widgetPause: 'Pause',
    widgetResume: 'Resume',
    widgetSkipBreak: 'Back to it',
    widgetStop: 'Stop',
    widgetDone: 'Done',
    widgetPaused: 'Paused',
    widgetUntil: 'until {t}',
    widgetRound: 'round {n}',
  },
  ja: {
    show: '表示',
    hide: '隠す',
    startAtLogin: 'ログイン時に起動',
    reload: '再読み込み',
    forceReload: '強制再読み込み',
    quit: '終了',
    file: 'ファイル',
    edit: '編集',
    view: '表示',
    window: 'ウインドウ',
    close: '閉じる',
    changeServer: 'サーバーを変更…',
    nightly: 'ナイトリービルド',
    checkUpdates: 'アップデートを確認',
    updateLog: 'アップデートのログ',
    restartToUpdate: '再起動してアップデート',
    updateReady: '新しいバージョンを準備しました。クリックで再起動します。',
    settings: '設定…',
    trayHint: 'Noteはトレイで動作を続けます。',
    openLink: 'ブラウザで開く',
    copyLink: 'リンクをコピー',
    addToDictionary: '辞書に追加',
    undo: '取り消す',
    redo: 'やり直す',
    cut: '切り取り',
    copy: 'コピー',
    paste: '貼り付け',
    selectAll: 'すべて選択',
    toggleDevTools: '開発者ツール',
    resetZoom: '実際のサイズ',
    zoomIn: '拡大',
    zoomOut: '縮小',
    togglefullscreen: 'フルスクリーン',
    minimize: '最小化',
    zoom: 'ズーム',
    widgetPause: '一時停止',
    widgetResume: '再開',
    widgetSkipBreak: '休憩を終える',
    widgetStop: '終了',
    widgetDone: '完了',
    widgetPaused: '一時停止中',
    widgetUntil: '{t}まで',
    widgetRound: '{n}周目',
  },
}

// The page's own language once it has loaded (it follows the account's
// setting), the system's before that.
let lang = 'en'

function pickLang(tag) {
  const base = String(tag || '').toLowerCase().split('-')[0]
  return base in STRINGS ? base : 'en'
}

const s = (key) => STRINGS[lang][key] ?? STRINGS.en[key]

// A role item with the label for the current language, where Electron's own is English.
const role = (name) => (STRINGS[lang][name] ? { role: name, label: STRINGS[lang][name] } : { role: name })

const statePath = () => path.join(app.getPath('userData'), 'window-state.json')
const configPath = () => path.join(app.getPath('userData'), 'config.json')
const updateLogPath = () => path.join(app.getPath('userData'), 'update.log')

const UPDATE_LOG_MAX = 256 * 1024

function logUpdate(line) {
  try {
    const file = updateLogPath()
    if (fs.existsSync(file) && fs.statSync(file).size > UPDATE_LOG_MAX) fs.renameSync(file, `${file}.old`)
    fs.appendFileSync(file, `${new Date().toISOString()} ${app.getVersion()} ${line}\n`)
  } catch {}
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8'))
  } catch {
    return {}
  }
}

function patchJson(file, patch) {
  const next = { ...readJson(file), ...patch }
  try {
    fs.mkdirSync(path.dirname(file), { recursive: true })
    fs.writeFileSync(file, JSON.stringify(next))
  } catch {}
}

const readState = () => readJson(statePath())
const writeState = (patch) => patchJson(statePath(), patch)

function visibleBounds(bounds) {
  if (!bounds) return undefined
  const area = screen.getDisplayMatching(bounds).workArea
  const overlaps =
    bounds.x < area.x + area.width &&
    bounds.x + bounds.width > area.x &&
    bounds.y < area.y + area.height &&
    bounds.y + bounds.height > area.y
  return overlaps ? bounds : { width: bounds.width, height: bounds.height }
}

const autostartFile = path.join(os.homedir(), '.config', 'autostart', 'note.desktop')

function desktopExecQuote(arg) {
  return /[\s"'\\$`]/.test(arg) ? `"${arg.replace(/(["\\$`])/g, '\\$1')}"` : arg
}

function profileWrapper(name) {
  for (const dir of (process.env.PATH || '').split(path.delimiter)) {
    const candidate = path.join(dir, name)
    if (dir && !dir.startsWith('/nix/store/') && fs.existsSync(candidate)) return candidate
  }
  return undefined
}

// The command that relaunches this build: the AppImage, the Nix wrapper (via a
// profile's bin/ when installed, so it survives garbage collection), the
// packaged binary, or `electron <app dir>` from a checkout.
function launchCommand() {
  if (process.env.APPIMAGE) return [process.env.APPIMAGE]
  const nixExec = process.env.NOTE_DESKTOP_EXEC
  if (nixExec) return [profileWrapper(path.basename(nixExec)) || nixExec]
  if (app.isPackaged) return [process.execPath]
  return [process.execPath, app.getAppPath()]
}

function autostartEntry() {
  const extra = server && (server.source === 'arg' || server.source === 'env') ? [`--url=${server.url}`] : []
  const exec = [...launchCommand(), '--hidden', ...extra].map(desktopExecQuote).join(' ')
  return [
    '[Desktop Entry]',
    'Type=Application',
    'Name=Note',
    `Exec=${exec}`,
    'X-GNOME-Autostart-enabled=true',
    'NoDisplay=true',
    '',
  ].join('\n')
}

const APP_ID = 'net.shuntia.note'
// A Squirrel install keeps each version in its own app-x.y.z folder under the one holding Update.exe.
const squirrelUpdateExe = process.platform === 'win32' ? path.resolve(path.dirname(process.execPath), '..', 'Update.exe') : null
const squirrel = app.isPackaged && Boolean(squirrelUpdateExe) && fs.existsSync(squirrelUpdateExe)
const SQUIRREL_NAME = 'note'
const squirrelHome = process.platform === 'win32' ? path.join(process.env.LOCALAPPDATA ?? '', SQUIRREL_NAME, 'Update.exe') : null
const NSIS_DIR = process.platform === 'win32' ? path.join(process.env.LOCALAPPDATA ?? '', 'Programs', 'note-desktop') : null

// Windows matches the entry by its arguments, so they are passed when reading too; the
// Windows-only answer also counts an entry switched off in Task Manager as off. Under Squirrel
// the entry goes through Update.exe, which starts whichever version is newest.
const LOGIN_ITEM = squirrel
  ? {
      path: squirrelUpdateExe,
      args: ['--processStart', path.basename(process.execPath), '--process-start-args', '--hidden'],
      name: APP_ID,
    }
  : { args: ['--hidden'] }

function autostartEnabled() {
  if (process.platform === 'linux') return fs.existsSync(autostartFile)
  const settings = app.getLoginItemSettings(LOGIN_ITEM)
  return process.platform === 'win32' ? settings.executableWillLaunchAtLogin : settings.openAtLogin
}

function setAutostart(on) {
  if (process.platform === 'linux') {
    if (on) {
      fs.mkdirSync(path.dirname(autostartFile), { recursive: true })
      fs.writeFileSync(autostartFile, autostartEntry())
    } else {
      fs.rmSync(autostartFile, { force: true })
    }
    return
  }
  app.setLoginItemSettings({ openAtLogin: on, ...LOGIN_ITEM })
}

const shortcutPaths = () => ({
  menu: path.join(app.getPath('appData'), 'Microsoft', 'Windows', 'Start Menu', 'Programs', 'Note.lnk'),
  desktop: path.join(app.getPath('desktop'), 'Note.lnk'),
})

function writeShortcuts(withDesktop) {
  const { menu, desktop } = shortcutPaths()
  const link = {
    target: squirrelUpdateExe,
    args: `--processStart "${path.basename(process.execPath)}"`,
    icon: process.execPath,
    iconIndex: 0,
    appUserModelId: APP_ID,
    description: 'Note',
  }
  shell.writeShortcutLink(menu, 'create', link)
  if (withDesktop) shell.writeShortcutLink(desktop, 'create', link)
}

// Squirrel runs the new version with one of these flags and waits for it to exit. The shortcuts are
// written here rather than by Update.exe so they carry the id Windows shows notifications under.
function handleSquirrelEvent() {
  const event = squirrel ? squirrelEvent(process.argv) : null
  if (!event || event === 'firstrun') return false
  logUpdate(`squirrel hook ${event}`)
  const { menu, desktop } = shortcutPaths()
  try {
    if (event === 'install' || event === 'updated') {
      writeShortcuts(event === 'install' || fs.existsSync(desktop))
    } else if (event === 'uninstall') {
      for (const file of [menu, desktop]) fs.rmSync(file, { force: true })
      app.setLoginItemSettings({ openAtLogin: false, ...LOGIN_ITEM })
    }
  } catch {}
  app.exit(0)
  return true
}

// Enabled on first run; afterwards an existing Linux entry is rewritten so it
// follows the current build path (Nix store paths change on every update).
function initAutostart() {
  if (!readState().autostartInitialized) {
    setAutostart(true)
    writeState({ autostartInitialized: true })
  } else if (process.platform === 'linux' && autostartEnabled()) {
    setAutostart(true)
  }
}

const sameOrigin = (url) => {
  if (!appUrl) return false
  try {
    return new URL(url).origin === appUrl.origin
  } catch {
    return false
  }
}

function openExternal(url) {
  if (/^(https?|mailto):/.test(url)) shell.openExternal(url)
}

// Failures are handled by the did-fail-load listener.
function load(url) {
  win?.loadURL(url).catch(() => {})
}

function showOffline() {
  failures += 1
  const delay = Math.min(30, 2 ** Math.min(failures, 5))
  win
    .loadFile(path.join(__dirname, 'offline.html'), {
      query: { target: appUrl.href, host: appUrl.host, delay: String(delay), lang },
    })
    .catch(() => {})
}

function showWindow() {
  if (!win) {
    openSetup()
    return
  }
  if (win.isMinimized()) win.restore()
  win.show()
  win.focus()
  refreshTray()
}

function toggleWindow() {
  if (win?.isVisible() && !setupWin) {
    win.hide()
    refreshTray()
  } else {
    showWindow()
  }
}

function createWindow(startHidden) {
  const saved = readState()
  win = new BrowserWindow({
    ...visibleBounds(saved.bounds),
    width: saved.bounds?.width ?? 1100,
    height: saved.bounds?.height ?? 780,
    minWidth: 360,
    minHeight: 480,
    show: false,
    autoHideMenuBar: true,
    backgroundColor: BACKGROUND,
    icon: path.join(ICONS, '512x512.png'),
    title: 'Note',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      preload: path.join(__dirname, 'preload.js'),
      backgroundThrottling: false,
      autoplayPolicy: 'no-user-gesture-required',
      devTools: dev,
    },
  })
  if (saved.maximized) win.maximize()
  if (saved.fullscreen) win.setFullScreen(true)

  win.once('ready-to-show', () => {
    if (!startHidden) win.show()
  })

  let saveTimer = null
  const saveBounds = () => {
    clearTimeout(saveTimer)
    saveTimer = setTimeout(() => {
      if (!win || win.isDestroyed() || win.isFullScreen()) return
      const maximized = win.isMaximized()
      writeState(maximized ? { maximized } : { maximized, bounds: win.getBounds() })
    }, 400)
  }
  win.on('resize', saveBounds)
  win.on('move', saveBounds)
  win.on('enter-full-screen', () => writeState({ fullscreen: true }))
  win.on('leave-full-screen', () => writeState({ fullscreen: false }))

  win.on('close', (event) => {
    if (quitting) return
    event.preventDefault()
    win.hide()
    refreshTray()
    hintTray()
  })
  win.on('focus', () => win.flashFrame(false))
  const pageGone = () => {
    holdCall(false)
    closeRing()
    openReady = false
  }
  win.webContents.on('did-start-loading', pageGone)
  win.webContents.on('render-process-gone', pageGone)
  const tellShown = () => {
    refreshTray()
    if (!win.isDestroyed()) win.webContents.send('desktop:shown', win.isVisible())
  }
  win.on('show', tellShown)
  win.on('hide', tellShown)
  for (const change of ['show', 'hide', 'minimize', 'restore']) win.on(change, fitWidget)
  win.on('hide', installWhenHidden)

  const { webContents } = win
  webContents.setWindowOpenHandler(({ url }) => {
    if (sameOrigin(url)) load(url)
    else openExternal(url)
    return { action: 'deny' }
  })
  webContents.on('will-navigate', (event, url) => {
    if (sameOrigin(url)) return
    event.preventDefault()
    openExternal(url)
  })
  webContents.on('did-fail-load', (_e, code, _desc, url, isMainFrame) => {
    if (!isMainFrame || code === -3 || !sameOrigin(url)) return
    showOffline()
  })
  webContents.on('did-finish-load', () => {
    if (!sameOrigin(webContents.getURL())) return
    failures = 0
    webContents.setZoomLevel(clampZoom(readState().zoom))
    webContents
      .executeJavaScript('document.documentElement.lang')
      .then((tag) => {
        const next = pickLang(tag)
        if (next === lang) return
        lang = next
        writeState({ lang })
        Menu.setApplicationMenu(appMenu())
        refreshTray()
        widgetWin?.webContents.send('widget:words', widgetWords())
      })
      .catch(() => {})
  })
  webContents.session.setPermissionRequestHandler((wc, permission, callback, details) => {
    if (!sameOrigin(details.requestingUrl || wc.getURL())) return callback(false)
    if (permission === 'media' && process.platform === 'darwin') {
      systemPreferences.askForMediaAccess('microphone').then(callback, () => callback(false))
      return
    }
    callback(true)
  })
  webContents.session.setPermissionCheckHandler((wc, _permission, requestingOrigin) =>
    sameOrigin(requestingOrigin || wc?.getURL() || ''))
  webContents.on('zoom-changed', (_e, direction) => zoomBy(direction === 'in' ? ZOOM_STEP : -ZOOM_STEP))
  webContents.on('context-menu', (_e, params) => contextMenu(params))
  if (process.platform !== 'darwin') {
    const langs = spellLanguages(webContents.session.availableSpellCheckerLanguages, ['en-US', 'ja'])
    if (langs.length) webContents.session.setSpellCheckerLanguages(langs)
  }

  load(appUrl.href)
}

const ZOOM_STEP = 0.5

function setZoom(level) {
  if (!win || !sameOrigin(win.webContents.getURL())) return
  const next = clampZoom(level)
  win.webContents.setZoomLevel(next)
  writeState({ zoom: next })
}

const zoomBy = (step) => win && setZoom(win.webContents.getZoomLevel() + step)

function contextMenu(params) {
  const { webContents } = win
  const items = []
  const gap = () => items.length && items.at(-1).type !== 'separator' && items.push({ type: 'separator' })
  if (params.misspelledWord) {
    for (const word of params.dictionarySuggestions.slice(0, 5)) {
      items.push({ label: word, click: () => webContents.replaceMisspelling(word) })
    }
    items.push({
      label: s('addToDictionary'),
      click: () => webContents.session.addWordToSpellCheckerDictionary(params.misspelledWord),
    })
    gap()
  }
  if (/^https?:/.test(params.linkURL)) {
    items.push(
      { label: s('openLink'), click: () => openExternal(params.linkURL) },
      { label: s('copyLink'), click: () => clipboard.writeText(params.linkURL) },
    )
    gap()
  }
  const can = params.editFlags
  if (params.isEditable) {
    items.push(
      { ...role('cut'), enabled: can.canCut },
      { ...role('copy'), enabled: can.canCopy },
      { ...role('paste'), enabled: can.canPaste },
      { type: 'separator' },
      { ...role('selectAll'), enabled: can.canSelectAll },
    )
  } else if (params.selectionText.trim()) {
    items.push(role('copy'))
  }
  if (items.at(-1)?.type === 'separator') items.pop()
  if (items.length) Menu.buildFromTemplate(items).popup({ window: win })
}

// Closing to the tray says so once, where a closed window usually means a quit app.
function hintTray() {
  if (process.platform === 'darwin' || readState().trayHinted || !Notification.isSupported()) return
  writeState({ trayHinted: true })
  new Notification({ title: 'Note', body: s('trayHint'), silent: true }).show()
}

// A path is handed over once the page says it listens; until then the latest one waits.
function openPath(appPath) {
  if (openReady && win && sameOrigin(win.webContents.getURL())) win.webContents.send('desktop:open', appPath)
  else pendingOpen = appPath
}

// Popups keep a fixed title, the handle compositor window rules match on.
const keepTitle = (w) => w.on('page-title-updated', (event) => event.preventDefault())

const RING_SIZE = { width: 320, height: 96 }
const RING_MARGIN = 12
// Past the page's own ring timeout, in case the page never says the ring stopped.
const RING_LIMIT_MS = 45_000

// Wayland gives no cursor position and places windows itself, so there the primary display stands in.
function activeArea() {
  if (wayland) return screen.getPrimaryDisplay().workArea
  try {
    return screen.getDisplayNearestPoint(screen.getCursorScreenPoint()).workArea
  } catch {
    return screen.getPrimaryDisplay().workArea
  }
}

// The ring floats in a corner without taking focus or raising the main window.
function openRing(info) {
  ringShown = info
  clearTimeout(ringLimit)
  ringLimit = setTimeout(closeRing, RING_LIMIT_MS)
  if (ringWin) {
    ringWin.webContents.send('ring:info', info)
    return
  }
  const popup = new BrowserWindow({
    ...cornerBounds(activeArea(), RING_SIZE, RING_MARGIN),
    show: false,
    frame: false,
    transparent: true,
    hasShadow: false,
    resizable: false,
    maximizable: false,
    minimizable: false,
    fullscreenable: false,
    skipTaskbar: true,
    alwaysOnTop: true,
    title: 'Note ring',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      preload: path.join(__dirname, 'ring-preload.js'),
      devTools: dev,
    },
  })
  ringWin = popup
  keepTitle(popup)
  popup.setAlwaysOnTop(true, 'pop-up-menu')
  popup.setVisibleOnAllWorkspaces(true, { visibleOnFullScreen: true })
  popup.on('closed', () => {
    if (ringWin === popup) ringWin = null
  })
  popup.webContents.on('will-navigate', (event) => event.preventDefault())
  popup.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  popup.webContents.on('did-finish-load', () => popup.webContents.send('ring:info', ringShown))
  popup.once('ready-to-show', () => {
    if (ringWin !== popup) return
    popup.showInactive()
    popup.flashFrame(true)
    if (process.platform === 'darwin') ringBounce = app.dock?.bounce('critical') ?? null
  })
  popup.loadFile(path.join(__dirname, 'ring.html'), { query: { lang } }).catch(() => {})
}

// Forgotten at once, so a ring right after this opens a fresh popup rather than the one closing.
function ringWidget(info) {
  widgetRing = info
  clearTimeout(ringLimit)
  ringLimit = setTimeout(closeRing, RING_LIMIT_MS)
  fitWidget()
  shapeWidget()
  tellWidget()
}

function closeRing() {
  clearTimeout(ringLimit)
  ringLimit = null
  if (widgetRing) {
    widgetRing = null
    tellWidget()
    fitWidget()
  }
  if (ringBounce !== null) app.dock?.cancelBounce(ringBounce)
  ringBounce = null
  const popup = ringWin
  ringWin = null
  if (popup && !popup.isDestroyed()) popup.close()
}

const LAUNCHER_WIDTH = 640

// macOS and Windows draw the frosted glass natively; elsewhere the page paints its own over a transparent window.
function launcherGlass() {
  if (process.platform === 'darwin') return { transparent: true, vibrancy: 'popover', visualEffectState: 'active', roundedCorners: true }
  if (process.platform === 'win32') return { backgroundColor: '#00000000', backgroundMaterial: 'acrylic', roundedCorners: true }
  return { transparent: true, hasShadow: false }
}

// Centred on the box alone, which is all a fresh launcher shows; a reply then grows below it.
function placeLauncher() {
  const { height } = launcherWin.getBounds()
  launcherWin.setBounds(centered(activeArea(), { width: LAUNCHER_WIDTH, height }))
}

function showLauncher() {
  placeLauncher()
  launcherWin.show()
  launcherWin.focus()
  launcherWin.webContents.send('launcher:shown')
}

function hideLauncher() {
  if (!launcherWin?.isVisible()) return
  launcherWin.hide()
  launcherWin.webContents.send('launcher:hidden')
  if (process.platform === 'darwin' && !BrowserWindow.getAllWindows().some((w) => w.isVisible())) app.hide()
}

// A one-line ask from anywhere: the server's own page in a launcher mode, sharing the main window's sign-in.
function toggleLauncher() {
  if (!appUrl) return showWindow()
  if (launcherWin?.isVisible()) return hideLauncher()
  if (launcherWin) return showLauncher()
  const glass = launcherGlass()
  launcherWin = new BrowserWindow({
    ...centered(activeArea(), { width: LAUNCHER_WIDTH, height: LAUNCHER_HEIGHT.min }),
    show: false,
    frame: false,
    resizable: false,
    maximizable: false,
    minimizable: false,
    fullscreenable: false,
    skipTaskbar: true,
    alwaysOnTop: true,
    title: 'Note launcher',
    ...glass,
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      preload: path.join(__dirname, 'launcher-preload.js'),
      devTools: dev,
    },
  })
  keepTitle(launcherWin)
  launcherWin.setAlwaysOnTop(true, 'pop-up-menu')
  launcherWin.setVisibleOnAllWorkspaces(true, { visibleOnFullScreen: true })
  launcherWin.on('blur', hideLauncher)
  launcherWin.on('closed', () => {
    launcherWin = null
  })
  const { webContents } = launcherWin
  webContents.on('will-navigate', (event) => event.preventDefault())
  webContents.setWindowOpenHandler(({ url }) => {
    if (!sameOrigin(url)) openExternal(url)
    return { action: 'deny' }
  })
  launcherWin.once('ready-to-show', showLauncher)
  const page = new URL(appUrl.href)
  page.searchParams.set('launcher', glass.vibrancy || glass.backgroundMaterial ? 'glass' : 'plain')
  launcherWin.loadURL(page.href).catch(() => {})
}

function closeLauncher() {
  if (launcherWin && !launcherWin.isDestroyed()) launcherWin.close()
}

const fromLauncher = (event) =>
  Boolean(launcherWin) && event.sender === launcherWin.webContents && sameOrigin(event.senderFrame?.url ?? '')

ipcMain.on('launcher:hide', (event) => {
  if (fromLauncher(event)) hideLauncher()
})

ipcMain.on('launcher:resize', (event, height) => {
  if (!fromLauncher(event)) return
  const { x, y, width, height: now } = launcherWin.getBounds()
  const next = launcherHeight(height)
  if (width === LAUNCHER_WIDTH && now === next) return
  launcherWin.setBounds({ x, y, width: LAUNCHER_WIDTH, height: next })
})

// The thread a launcher answer belongs to opens in the main window.
ipcMain.on('launcher:open', (event, conversationId) => {
  if (!fromLauncher(event)) return
  hideLauncher()
  showWindow()
  if (Number.isSafeInteger(conversationId) && conversationId > 0) openPath(`chat/${conversationId}`)
})

const WIDGET_DISC = 124
const WIDGET_WIDE = 520
const WIDGET_MARGIN = 24
const WIDGET_CORNERS = ['bottom-right', 'bottom-left', 'top-right', 'top-left']
const WIDGET_CHAT = { width: 380, height: 520 }
// The disc's inset square is what snaps; the window's 8px of padding sits outside it.
const WIDGET_SNAP = { size: WIDGET_DISC, margin: WIDGET_MARGIN, pull: 28 }
const WIDGET_SETTLE_PULL = 72
const WIDGET_SETTLE_FRAMES = 12
// Where the disc's square sits on screen. The window always spans the strip's full length toward the
// screen's middle, and only its shape grows, so extending never resizes or moves it.
let widgetAt = null
let widgetWide = false
let widgetSide = 'left'
let widgetGrab = null
let widgetGliding = null
// 'disc' at rest, or what the widget has opened into: a notice, a ring, or the chat.
let widgetMode = 'disc'
let widgetShown = null
let widgetRing = null
let widgetChatThread = null

function widgetCorner() {
  const corner = readState().widgetCorner
  return corner === 'free' || WIDGET_CORNERS.includes(corner) ? corner : 'bottom-right'
}

function widgetHome() {
  const corner = widgetCorner()
  const saved = readState().widget
  const disc = { width: WIDGET_DISC, height: WIDGET_DISC }
  if (corner === 'free' && saved && visibleBounds({ ...saved, ...disc })?.x !== undefined) return { x: saved.x, y: saved.y }
  const area = screen.getPrimaryDisplay().workArea
  const [v, h] = (corner === 'free' ? 'bottom-right' : corner).split('-')
  return {
    x: h === 'right' ? area.x + area.width - WIDGET_DISC - WIDGET_MARGIN : area.x + WIDGET_MARGIN,
    y: v === 'bottom' ? area.y + area.height - WIDGET_DISC - WIDGET_MARGIN : area.y + WIDGET_MARGIN,
  }
}

// Wayland keeps a window's top-left where the compositor put it, so there it only grows rightward.
function facing() {
  if (wayland) return 'right'
  const area = screen.getDisplayMatching({ ...widgetAt, width: WIDGET_DISC, height: WIDGET_DISC }).workArea
  return widgetAt.x + WIDGET_DISC / 2 > area.x + area.width / 2 ? 'left' : 'right'
}

function widgetArea() {
  return screen.getDisplayMatching({ ...widgetAt, width: WIDGET_DISC, height: WIDGET_DISC }).workArea
}

// The chat opens upward from a disc in the lower half of the screen, downward from one in the upper half.
function widgetRise() {
  if (wayland) return 'down'
  const area = widgetArea()
  return widgetAt.y + WIDGET_DISC / 2 > area.y + area.height / 2 ? 'up' : 'down'
}

function widgetBounds() {
  if (widgetMode === 'chat') {
    const x = widgetSide === 'left' ? widgetAt.x + WIDGET_DISC - WIDGET_CHAT.width : widgetAt.x
    const y = widgetRise() === 'up' ? widgetAt.y + WIDGET_DISC - WIDGET_CHAT.height : widgetAt.y
    return { x, y, ...WIDGET_CHAT }
  }
  const x = widgetSide === 'left' ? widgetAt.x - (WIDGET_WIDE - WIDGET_DISC) : widgetAt.x
  return { x, y: widgetAt.y, width: WIDGET_WIDE, height: WIDGET_DISC }
}

function widgetPlace() {
  widgetWin?.webContents.send('widget:place', { side: widgetSide, rise: widgetRise() })
}

function placeWidget() {
  if (!widgetWin || widgetWin.isDestroyed()) return
  widgetWin.setBounds(widgetBounds())
}

// Clicks outside the shape fall through to whatever is underneath. Only Linux honours a window shape
// on a transparent window; elsewhere the window ignores the mouse at rest but still forwards its moves,
// so hovering the disc reaches the page and widens it.
function shapeWidget() {
  if (!widgetWin || widgetWin.isDestroyed()) return
  const open = widgetWide || widgetMode !== 'disc' || widgetRing !== null
  if (process.platform !== 'linux') {
    widgetWin.setIgnoreMouseEvents(!open, { forward: true })
    return
  }
  const { width, height } = widgetBounds()
  const disc = { x: widgetSide === 'left' ? WIDGET_WIDE - WIDGET_DISC : 0, y: 0, width: WIDGET_DISC, height: WIDGET_DISC }
  try {
    widgetWin.setShape([open ? { x: 0, y: 0, width, height } : disc])
  } catch {}
}

function turnWidget() {
  const side = facing()
  if (side === widgetSide) return
  widgetSide = side
  widgetWin?.webContents.send('widget:side', widgetSide)
  placeWidget()
  shapeWidget()
}

function settleWidget(to) {
  clearInterval(widgetGliding)
  const steps = glide(widgetAt, to, WIDGET_SETTLE_FRAMES)
  const done = () => {
    widgetGliding = null
    const corner = cornerOf(widgetAt, widgetArea(), WIDGET_SNAP)
    writeState(corner ? { widgetCorner: corner } : { widget: widgetAt, widgetCorner: 'free' })
    turnWidget()
    widgetPlace()
  }
  if (!steps.length) return done()
  widgetGliding = setInterval(() => {
    widgetAt = steps.shift()
    placeWidget()
    if (!steps.length) {
      clearInterval(widgetGliding)
      done()
    }
  }, 16)
}

function setWidgetMode(mode) {
  if (mode === widgetMode) return
  widgetMode = mode
  if (mode !== 'notice') widgetShown = null
  placeWidget()
  shapeWidget()
  widgetPlace()
  if (mode === 'chat') {
    widgetWin?.focus()
    win?.webContents.send('desktop:widgetChat', { op: 'open', thread: widgetChatThread })
  }
  fitWidget()
}

// What the widget shows besides the clock, sent again whenever its page loads.
function widgetNews() {
  if (widgetRing) return { kind: 'ring', title: widgetRing.title ?? '' }
  if (widgetShown) return { kind: 'message', title: widgetShown.title, body: widgetShown.body }
  return null
}

function tellWidget() {
  widgetWin?.webContents.send('widget:notice', widgetNews())
}

function widgetWords() {
  const keys = ['widgetPause', 'widgetResume', 'widgetSkipBreak', 'widgetStop', 'widgetDone', 'widgetPaused', 'widgetUntil', 'widgetRound']
  return { lang, ...Object.fromEntries(keys.map((k) => [k, s(k)])) }
}

// The session clock floating over everything else, open only while a session runs.
function openWidget() {
  if (widgetWin) return
  widgetAt = widgetHome()
  widgetWide = false
  widgetSide = facing()
  if (widgetMode === 'chat') widgetMode = 'disc'
  widgetWin = new BrowserWindow({
    ...widgetBounds(),
    show: false,
    frame: false,
    transparent: true,
    hasShadow: false,
    resizable: false,
    maximizable: false,
    minimizable: false,
    fullscreenable: false,
    skipTaskbar: true,
    alwaysOnTop: true,
    title: 'Note widget',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      preload: path.join(__dirname, 'widget-preload.js'),
      devTools: dev,
    },
  })
  keepTitle(widgetWin)
  // Windows keeps the 'floating' through 'status' levels behind the taskbar and other topmost windows.
  widgetWin.setAlwaysOnTop(true, 'screen-saver')
  widgetWin.setVisibleOnAllWorkspaces(true)
  shapeWidget()
  const own = widgetWin
  own.on('closed', () => {
    if (widgetWin === own) widgetWin = null
  })
  own.on('blur', () => {
    if (widgetMode === 'chat') own.webContents.send('widget:blur')
  })
  own.webContents.on('will-navigate', (event) => event.preventDefault())
  own.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  own.webContents.on('did-finish-load', () => {
    own.webContents.send('widget:words', widgetWords())
    own.webContents.send('widget:clock', widgetClock)
    own.webContents.send('widget:place', { side: widgetSide, rise: widgetRise() })
    own.webContents.send('widget:notice', widgetNews())
  })
  own.once('ready-to-show', () => {
    if (!own.isDestroyed()) own.showInactive()
  })
  own.loadFile(path.join(__dirname, 'widget.html'), { hash: widgetSide }).catch(() => {})
}

function closeWidget() {
  const closing = widgetWin
  widgetWin = null
  widgetGrab = null
  clearInterval(widgetGliding)
  widgetGliding = null
  widgetMode = 'disc'
  widgetShown = null
  if (closing && !closing.isDestroyed()) closing.close()
}

const windowAway = () => !win || win.isDestroyed() || !win.isVisible() || win.isMinimized()

// The widget stands in for the main window while it is minimized or hidden: for a running session, and for
// whatever Note says or rings with until the widget folds back to its disc.
function fitWidget() {
  if (windowAway() && (widgetClock || widgetRing || widgetMode !== 'disc')) openWidget()
  else closeWidget()
}

function openSetup() {
  if (setupWin) {
    setupWin.show()
    setupWin.focus()
    return
  }
  const parent = win?.isVisible() ? win : undefined
  setupWin = new BrowserWindow({
    width: 420,
    height: 220,
    resizable: false,
    minimizable: false,
    maximizable: false,
    fullscreenable: false,
    show: false,
    parent,
    modal: Boolean(parent),
    backgroundColor: BACKGROUND,
    icon: path.join(ICONS, '512x512.png'),
    title: 'Note',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      preload: path.join(__dirname, 'setup-preload.js'),
      devTools: dev,
    },
  })
  setupWin.setMenu(null)
  setupWin.once('ready-to-show', () => setupWin.show())
  setupWin.on('closed', () => {
    setupWin = null
    if (!appUrl) app.quit()
  })
  setupWin.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  setupWin.webContents.on('will-navigate', (event) => event.preventDefault())
  setupWin.loadFile(path.join(__dirname, 'setup.html'), { query: { lang, current: appUrl?.href ?? '' } }).catch(() => {})
}

// Any answer from /api/me (signed out is a 401) or a successful root counts as a Note server.
async function reachable(base) {
  for (const [route, accept] of [
    ['api/me', (res) => res.ok || res.status === 401],
    ['', (res) => res.ok],
  ]) {
    try {
      const res = await net.fetch(new URL(route, base).href, { signal: AbortSignal.timeout(8000), cache: 'no-store' })
      if (accept(res)) return true
    } catch {}
  }
  return false
}

function useServer(url) {
  patchJson(configPath(), { serverUrl: url })
  server = { url, source: 'saved' }
  appUrl = new URL(url)
  if (process.platform === 'linux' && autostartEnabled()) setAutostart(true)
  setupWin?.close()
  closeLauncher()
  if (win) {
    failures = 0
    load(appUrl.href)
    showWindow()
  } else {
    createWindow(false)
  }
  refreshTray()
}

ipcMain.handle('setup:connect', async (event, address) => {
  if (!setupWin || event.sender !== setupWin.webContents) return { ok: false, reason: 'unreachable' }
  const url = normalizeServerUrl(address)
  if (!url) return { ok: false, reason: 'invalid' }
  if (!(await reachable(url))) return { ok: false, reason: 'unreachable' }
  useServer(url)
  return { ok: true }
})

// Only the main window's own page on the server may drive the shell.
const fromApp = (event) => Boolean(win) && event.sender === win.webContents && sameOrigin(event.senderFrame?.url ?? '')

// `nightly` is null where the app does not update itself.
const shellSettings = () => ({
  startAtLogin: autostartEnabled(),
  nightly: selfUpdating ? nightlyOn() : null,
  launcher: shortcutLabel(),
  widgetCorner: widgetCorner(),
  binds: binds(),
  launcherTaken: shortcutTaken,
})

ipcMain.handle('desktop:about', (event) => (fromApp(event) ? { version: app.getVersion(), server: appUrl?.host ?? null } : null))

ipcMain.on('desktop:show', (event) => {
  if (fromApp(event)) showWindow()
})

ipcMain.on('desktop:attention', (event) => {
  if (!fromApp(event) || win.isFocused()) return
  if (process.platform === 'darwin') app.dock?.bounce('informational')
  else win.flashFrame(true)
})

ipcMain.handle('desktop:settings', (event) => (fromApp(event) ? shellSettings() : null))

ipcMain.handle('desktop:bind', (event, action, raw) => {
  if (!fromApp(event) || !Object.hasOwn(BIND_DEFAULTS, action)) return null
  const accel = raw === null ? null : accelerator(raw)
  if (raw !== null && !accel) return { ok: false, settings: shellSettings() }
  return { ok: rebind(action, accel), settings: shellSettings() }
})

ipcMain.handle('desktop:shown', (event) => (fromApp(event) ? win.isVisible() : null))

ipcMain.handle('desktop:set', (event, key, on) => {
  if (!fromApp(event)) return null
  if (key === 'widgetCorner') {
    if (!WIDGET_CORNERS.includes(on)) return null
    writeState({ widgetCorner: on })
    if (widgetWin) {
      widgetAt = widgetHome()
      placeWidget()
      turnWidget()
    }
    return shellSettings()
  }
  if (typeof on !== 'boolean') return null
  if (key === 'startAtLogin') {
    setAutostart(on)
    refreshTray()
  } else if (key === 'nightly' && selfUpdating) setNightly(on)
  return shellSettings()
})

// While a call is open the screen stays awake and other players are paused,
// then resumed once it ends.
function holdCall(on) {
  if (on && !callHold) {
    callHold = { blocker: powerSaveBlocker.start('prevent-display-sleep'), resume: pauseOthers() }
  } else if (!on && callHold) {
    const { blocker, resume } = callHold
    callHold = null
    powerSaveBlocker.stop(blocker)
    resume.then((play) => play()).catch(() => {})
  }
}

ipcMain.on('desktop:inCall', (event, on) => {
  if (fromApp(event)) holdCall(on === true)
})

// The clock is plain numbers and flags; null means the session ended, which closes the widget.
ipcMain.on('desktop:widgetClock', (event, clock) => {
  if (!fromApp(event)) return
  widgetClock = clock && typeof clock === 'object' ? clock : null
  widgetWin?.webContents.send('widget:clock', widgetClock)
  fitWidget()
})

const fromWidget = (event) => Boolean(widgetWin) && event.sender === widgetWin.webContents

ipcMain.on('widget:wide', (event, wide) => {
  if (!fromWidget(event) || typeof wide !== 'boolean' || wide === widgetWide) return
  widgetWide = wide
  shapeWidget()
})

// The page drags the disc itself, since a drag region would swallow its click and hover.
ipcMain.on('widget:drag', (event, phase, x, y) => {
  if (!fromWidget(event) || !Number.isFinite(x) || !Number.isFinite(y)) return
  if (widgetMode === 'chat') return
  const raw = () => ({ x: widgetGrab.at.x + x - widgetGrab.x, y: widgetGrab.at.y + y - widgetGrab.y })
  if (phase === 'start') {
    clearInterval(widgetGliding)
    widgetGrab = { x, y, at: widgetAt }
  } else if (phase === 'move' && widgetGrab) {
    widgetAt = snap(raw(), widgetArea(), WIDGET_SNAP)
    placeWidget()
  } else if (phase === 'end' && widgetGrab) {
    const to = snap(raw(), widgetArea(), { ...WIDGET_SNAP, pull: WIDGET_SETTLE_PULL })
    widgetGrab = null
    settleWidget(to)
  }
})

const WIDGET_MODES = ['disc', 'notice', 'chat']
ipcMain.on('widget:mode', (event, mode) => {
  if (fromWidget(event) && WIDGET_MODES.includes(mode)) setWidgetMode(mode)
})

ipcMain.on('widget:ring', (event, action) => {
  if (!fromWidget(event) || !widgetRing) return
  if (action === 'answer') answerRing()
  else if (action === 'decline') declineRing()
})

const SAY_MAX = 4000
ipcMain.on('widget:say', (event, text) => {
  if (!fromWidget(event) || typeof text !== 'string' || !text.trim() || text.length > SAY_MAX) return
  win?.webContents.send('desktop:widgetChat', { op: 'send', thread: widgetChatThread, text: text.trim() })
})

// Shown only while the window is away; the page falls back to a system notification otherwise.
ipcMain.handle('desktop:widgetNotice', (event, raw) => {
  if (!fromApp(event) || !windowAway()) return false
  const notice = widgetNotice(raw)
  if (!notice) return false
  widgetShown = notice
  widgetChatThread = notice.thread ?? widgetChatThread
  if (widgetMode === 'disc') widgetMode = 'notice'
  fitWidget()
  placeWidget()
  shapeWidget()
  tellWidget()
  return true
})

ipcMain.on('desktop:widgetThread', (event, raw) => {
  if (!fromApp(event)) return
  const thread = widgetThread(raw)
  if (!thread) return
  if (thread.thread !== null) widgetChatThread = thread.thread
  widgetWin?.webContents.send('widget:thread', thread)
})

const WIDGET_ACTIONS = ['pause', 'resume', 'skipBreak', 'stop', 'done']
ipcMain.on('widget:act', (event, action) => {
  if (fromWidget(event) && WIDGET_ACTIONS.includes(action)) win?.webContents.send('desktop:widgetAction', action)
})

ipcMain.on('desktop:changeServer', (event) => {
  if (fromApp(event)) openSetup()
})

// A page from before the popup sends no details and expects the window raised.
ipcMain.on('desktop:ring', (event, raw) => {
  if (!fromApp(event)) return
  const info = ringInfo(raw)
  if (info && windowAway() && !ringWin) return ringWidget(info)
  if (info) return openRing(info)
  showWindow()
  if (process.platform === 'darwin') app.dock?.bounce('critical')
  else win.flashFrame(true)
})

ipcMain.on('desktop:ringStop', (event) => {
  if (fromApp(event)) closeRing()
})

const fromRing = (event) => Boolean(ringWin) && event.sender === ringWin.webContents

function answerRing() {
  closeRing()
  showWindow()
  win?.webContents.send('desktop:ringAction', 'answer')
}

function declineRing() {
  closeRing()
  win?.webContents.send('desktop:ringAction', 'decline')
}

ipcMain.on('ring:answer', (event) => {
  if (fromRing(event)) answerRing()
})

ipcMain.on('ring:decline', (event) => {
  if (fromRing(event)) declineRing()
})

// `status` is the OS's own answer where it keeps one (macOS, Windows), else 'unknown'.
function micAccess() {
  let status = 'unknown'
  if (process.platform === 'darwin' || process.platform === 'win32') {
    try {
      status = systemPreferences.getMediaAccessStatus('microphone')
    } catch {}
  }
  return { status, settings: micSettingsUrl(process.platform) !== null }
}

ipcMain.handle('desktop:micAccess', (event) => (fromApp(event) ? micAccess() : null))

ipcMain.on('desktop:micSettings', (event) => {
  const url = micSettingsUrl(process.platform)
  if (fromApp(event) && url) shell.openExternal(url).catch(() => {})
})

ipcMain.on('desktop:openReady', (event) => {
  if (!fromApp(event)) return
  openReady = true
  if (pendingOpen) {
    const waiting = pendingOpen
    pendingOpen = null
    openPath(waiting)
  }
})

// Waking up or getting the network back: the offline page retries now, a loaded page reconnects on its own terms.
function resumed() {
  if (!win || !appUrl) return
  if (sameOrigin(win.webContents.getURL())) {
    win.webContents.send('desktop:resume')
  } else {
    failures = 0
    load(appUrl.href)
  }
}

function packageType() {
  try {
    return fs.readFileSync(path.join(process.resourcesPath, 'package-type'), 'utf8').trim()
  } catch {
    return null
  }
}

const updates = updateMode({
  platform: process.platform,
  packaged: app.isPackaged,
  dev,
  env: process.env,
  packageType: packageType(),
  squirrel,
})
const selfUpdating = updates === 'self' || updates === 'squirrel'
const nightlyOn = () => followsNightly(readJson(configPath()).nightly, app.getVersion())

let updateNotice = null

function readyToInstall() {
  const first = !updateReady
  if (first) logUpdate('update ready')
  updateReady = true
  Menu.setApplicationMenu(appMenu())
  refreshTray()
  installWhenHidden()
  if (first) noticeUpdate()
}

// Skipped when the window is closed and the update is about to go in quietly anyway.
function noticeUpdate() {
  if (!Notification.isSupported()) return
  if (!win?.isVisible() && installsQuietly({ platform: process.platform, env: process.env })) return
  updateNotice = new Notification({ title: 'Note', body: s('updateReady') })
  updateNotice.on('click', installUpdate)
  updateNotice.show()
}

function startUpdates() {
  if (updates === 'squirrel') {
    const { autoUpdater } = require('electron')
    squirrelUpdater = autoUpdater
    squirrelUpdater.on('error', (err) => logUpdate(`squirrel error: ${err?.message ?? err}`))
    squirrelUpdater.on('update-not-available', () => logUpdate('squirrel: up to date'))
    squirrelUpdater.on('update-available', () => logUpdate('squirrel: downloading'))
    squirrelUpdater.on('update-downloaded', readyToInstall)
  } else if (updates === 'self') {
    try {
      updater = require('electron-updater').autoUpdater
    } catch {
      return
    }
    updater.autoDownload = true
    updater.autoInstallOnAppQuit = true
    updater.allowPrerelease = nightlyOn()
    updater.on('error', (err) => logUpdate(`updater error: ${err?.message ?? err}`))
    updater.on('update-downloaded', readyToInstall)
  } else return
  checkUpdates()
  setInterval(checkUpdates, CHECK_EVERY_MS)
}

async function latestRelease() {
  const res = await net.fetch('https://api.github.com/repos/shuntia/note/releases?per_page=30', {
    headers: { Accept: 'application/vnd.github+json' },
  })
  return res.ok ? pickRelease(await res.json(), nightlyOn()) : null
}

// Squirrel downloads and unpacks the new version beside this one, so installing is only a relaunch.
async function checkSquirrel() {
  if (updateReady) return
  const release = await latestRelease()
  if (!release) return logUpdate('squirrel: no release with a feed')
  logUpdate(`squirrel: checking ${release.feed}`)
  squirrelUpdater.setFeedURL({ url: release.feed })
  squirrelUpdater.checkForUpdates()
}

function checkUpdates() {
  if (updates === 'page') shell.openExternal(RELEASES_URL)
  else if (updates === 'squirrel') checkSquirrel().catch((err) => logUpdate(`squirrel check failed: ${err?.message ?? err}`))
  else {
    updater?.checkForUpdates().catch(() => {})
    if (nsisUninstaller()) prepareMove().catch((err) => logUpdate(`move fetch failed: ${err?.message ?? err}`))
  }
}

// An NSIS install leaves for Squirrel: its installer is fetched ahead, and the move runs in place
// of the next install.
const nsisUninstaller = () => {
  if (process.platform !== 'win32' || updates !== 'self') return null
  const file = path.join(path.dirname(process.execPath), 'Uninstall Note.exe')
  return fs.existsSync(file) ? file : null
}

async function prepareMove() {
  if (moveSetup) return
  if (fs.existsSync(squirrelHome)) {
    moveSetup = squirrelHome
    return readyToInstall()
  }
  const release = await latestRelease()
  if (!release?.setup.url) return
  const file = path.join(app.getPath('temp'), path.basename(release.setup.name))
  const fetched = () => fs.existsSync(file) && fs.statSync(file).size === release.setup.size
  if (!fetched()) {
    const res = await net.fetch(release.setup.url)
    if (!res.ok) return
    const part = `${file}.part`
    fs.writeFileSync(part, Buffer.from(await res.arrayBuffer()))
    fs.renameSync(part, file)
    if (!fetched()) return
  }
  moveSetup = file
  readyToInstall()
}

// The NSIS copy installs Squirrel if needed and starts it, which uninstalls this copy once it
// has exited (retireNsis). No script runs the move: a detached powershell.exe started from
// Electron exits 0 without running its command.
function moveToSquirrel(hidden) {
  if (!nsisUninstaller() || !moveSetup) return false
  logUpdate(`moving to Squirrel${hidden ? ' quietly' : ''}`)
  quitting = true
  if (updater) updater.autoInstallOnAppQuit = false
  handOver(hidden).catch((err) => {
    logUpdate(`move failed: ${err?.message ?? err}`)
    quitting = false
  })
  return true
}

async function handOver(hidden) {
  if (!fs.existsSync(squirrelHome)) {
    const code = await new Promise((resolve, reject) => {
      const setup = spawn(moveSetup, ['--silent'], { stdio: 'ignore', windowsHide: true })
      setup.on('error', reject)
      setup.on('exit', resolve)
    })
    logUpdate(`squirrel setup exited ${code}`)
    if (!fs.existsSync(squirrelHome)) throw new Error(`no ${squirrelHome} after setup`)
  }
  const args = [`--after-pid=${process.pid}`, ...(hidden ? ['--hidden'] : [])].join(' ')
  const child = spawn(squirrelHome, ['--processStart', path.basename(process.execPath), '--process-start-args', args], {
    detached: true,
    stdio: 'ignore',
  })
  await new Promise((resolve, reject) => {
    child.on('error', reject)
    child.on('spawn', resolve)
  })
  child.unref()
  logUpdate(`started ${squirrelHome}`)
  app.quit()
}

// Its uninstaller removes shortcuts named like Squirrel's and leaves the login entry, which both
// copies keep under one name, pointing at the deleted exe; both are written again for this copy.
async function retireNsis() {
  const uninstaller = path.join(NSIS_DIR, 'Uninstall Note.exe')
  if (!fs.existsSync(uninstaller)) return
  const autostart = app.getLoginItemSettings({ path: path.join(NSIS_DIR, 'Note.exe'), args: ['--hidden'], name: APP_ID })
    .executableWillLaunchAtLogin
  const withDesktop = fs.existsSync(shortcutPaths().desktop)
  logUpdate(`retiring NSIS install at ${NSIS_DIR}`)
  const code = await new Promise((resolve, reject) => {
    const un = spawn(uninstaller, ['/S', `_?=${NSIS_DIR}`], { stdio: 'ignore', windowsHide: true })
    un.on('error', reject)
    un.on('exit', resolve)
  })
  logUpdate(`NSIS uninstaller exited ${code}`)
  fs.rmSync(NSIS_DIR, { recursive: true, force: true })
  writeShortcuts(withDesktop)
  if (autostart || autostartEnabled()) setAutostart(true)
  app.setLoginItemSettings({ openAtLogin: false, path: path.join(NSIS_DIR, 'Note.exe'), args: ['--hidden'], name: 'electron.app.Note' })
  for (const name of fs.readdirSync(app.getPath('temp'))) {
    if (/^Note-Squirrel-Setup-.+\.exe$/.test(name)) fs.rmSync(path.join(app.getPath('temp'), name), { force: true })
  }
}

function setNightly(on) {
  patchJson(configPath(), { nightly: on })
  if (updater) updater.allowPrerelease = on
  checkUpdates()
  Menu.setApplicationMenu(appMenu())
  refreshTray()
}

const HIDDEN_GRACE_MS = 5000
let hiddenInstall = null

// Where installing is quick and silent, a ready update goes in while the window is closed and
// nothing is in use, and the app comes back to the tray.
function installWhenHidden() {
  if (!updateReady || !installsQuietly({ platform: process.platform, env: process.env })) return
  clearTimeout(hiddenInstall)
  hiddenInstall = setTimeout(() => {
    const busy = !win || win.isVisible() || callHold || ringWin || widgetWin || launcherWin?.isVisible() || setupWin
    if (busy) return
    if (moveToSquirrel(true)) return
    logUpdate('installing quietly')
    writeState({ quietUpdateAt: Date.now() })
    quitting = true
    if (squirrelUpdater) squirrelUpdater.quitAndInstall()
    else updater?.quitAndInstall(true, true)
  }, HIDDEN_GRACE_MS)
}

function installUpdate() {
  if (moveToSquirrel(false)) return
  logUpdate('installing')
  quitting = true
  if (squirrelUpdater) squirrelUpdater.quitAndInstall()
  else updater?.quitAndInstall(true, true)
}

// Shared by the tray and the File menu; empty where this build does not update itself or point anywhere.
function updateItems() {
  if (!updates) return []
  return [
    ...(updateReady ? [{ label: s('restartToUpdate'), click: installUpdate }] : []),
    { label: s('checkUpdates'), click: checkUpdates },
    ...(selfUpdating
      ? [
          { label: s('nightly'), type: 'checkbox', checked: nightlyOn(), click: (item) => setNightly(item.checked) },
          { label: s('updateLog'), enabled: fs.existsSync(updateLogPath()), click: () => shell.openPath(updateLogPath()) },
        ]
      : []),
    { type: 'separator' },
  ]
}

function refreshTray() {
  if (!tray) return
  const visible = win?.isVisible()
  tray.setContextMenu(
    Menu.buildFromTemplate([
      {
        label: visible ? s('hide') : s('show'),
        click: () => (visible ? win.hide() : showWindow()),
      },
      { label: s('changeServer'), click: openSetup },
      {
        label: s('startAtLogin'),
        type: 'checkbox',
        checked: autostartEnabled(),
        click: (item) => {
          setAutostart(item.checked)
          refreshTray()
        },
      },
      { label: s('reload'), enabled: Boolean(appUrl), click: () => load(appUrl.href) },
      { type: 'separator' },
      ...updateItems(),
      { label: s('quit'), click: () => app.quit() },
    ]),
  )
}

function createTray() {
  const image = nativeImage.createFromPath(path.join(ICONS, 'tray.png'))
  tray = new Tray(image)
  tray.setToolTip('Note')
  tray.on('click', toggleWindow)
  refreshTray()
}

function appMenu() {
  const keys = binds()
  const zoom = (name, click, extra = {}) => ({ label: s(name), accelerator: keys[name] ?? undefined, click, ...extra })
  const view = [
    { ...role('reload'), label: s('reload') },
    { ...role('forceReload'), label: s('forceReload') },
    ...(dev ? [role('toggleDevTools')] : []),
    { type: 'separator' },
    zoom('resetZoom', () => setZoom(0)),
    zoom('zoomIn', () => zoomBy(ZOOM_STEP)),
    ...(keys.zoomIn === BIND_DEFAULTS.zoomIn
      ? [{ label: s('zoomIn'), accelerator: 'CommandOrControl+=', click: () => zoomBy(ZOOM_STEP), visible: false }]
      : []),
    zoom('zoomOut', () => zoomBy(-ZOOM_STEP)),
    { type: 'separator' },
    role('togglefullscreen'),
  ]
  const edit = ['undo', 'redo', null, 'cut', 'copy', 'paste', 'selectAll'].map((r) =>
    r ? role(r) : { type: 'separator' },
  )
  return Menu.buildFromTemplate([
    ...(process.platform === 'darwin' ? [{ role: 'appMenu' }] : []),
    {
      label: s('file'),
      submenu: [
        {
          label: s('settings'),
          accelerator: keys.settings ?? undefined,
          enabled: Boolean(appUrl),
          click: () => {
            showWindow()
            openPath('settings')
          },
        },
        { label: s('changeServer'), click: openSetup },
        { type: 'separator' },
        ...updateItems(),
        { role: 'close', label: s('close') },
        { label: s('quit'), accelerator: keys.quit ?? undefined, click: () => app.quit() },
      ],
    },
    { label: s('edit'), submenu: edit },
    { label: s('view'), submenu: view },
    { label: s('window'), submenu: [role('minimize'), ...(process.platform === 'darwin' ? [role('zoom')] : []), { role: 'close', label: s('close') }] },
  ])
}

const binds = () => shellBinds(readState().binds)
let shortcutTaken = false

function registerShortcut(accel) {
  if (!accel) return true
  try {
    return globalShortcut.register(accel, toggleLauncher)
  } catch {
    return false
  }
}

const shortcutLabel = () => {
  const accel = binds().launcher
  return shortcutTaken || !accel ? null : acceleratorLabel(accel, process.platform)
}

// The launcher's new bind holds only if the system grants it; a refused one leaves the old in place.
function rebind(action, accel) {
  const old = binds()
  if (old[action] === accel) return true
  if (action === 'launcher') {
    if (old.launcher && !shortcutTaken) globalShortcut.unregister(old.launcher)
    if (!registerShortcut(accel)) {
      shortcutTaken = !registerShortcut(old.launcher)
      return false
    }
    shortcutTaken = false
  }
  writeState({ binds: { ...(readState().binds ?? {}), [action]: accel } })
  Menu.setApplicationMenu(appMenu())
  return true
}

// Windows shows an app's notifications only under the id its installer gave the shortcut.
if (process.platform === 'win32') app.setAppUserModelId(APP_ID)

// The NSIS copy that started this one holds the single-instance lock until it exits.
function waitOutHandover() {
  const pid = squirrel ? afterPid(process.argv) : null
  if (!pid) return
  const pause = new Int32Array(new SharedArrayBuffer(4))
  for (let i = 0; i < 300; i++) {
    try {
      process.kill(pid, 0)
    } catch {
      return
    }
    Atomics.wait(pause, 0, 0, 100)
  }
}

const squirrelHook = handleSquirrelEvent()
if (!squirrelHook) waitOutHandover()
if (squirrelHook || !app.requestSingleInstanceLock()) {
  app.quit()
} else {
  // `--launcher` is the way in where the shortcut cannot be global: a compositor binding runs it.
  app.on('second-instance', (_e, argv) => {
    if (argv.includes('--squirrel-firstrun')) return
    if (argv.includes('--launcher')) toggleLauncher()
    else if (!argv.includes('--hidden')) showWindow()
  })
  app.on('before-quit', () => {
    quitting = true
    holdCall(false)
    closeRing()
    closeLauncher()
  })
  app.on('will-quit', () => globalShortcut.unregisterAll())
  app.on('activate', showWindow)
  app.on('window-all-closed', () => {})

  app.whenReady().then(() => {
    const launcher = process.argv.includes('--launcher')
    const { quietUpdateAt } = readState()
    const afterQuietUpdate = Number.isFinite(quietUpdateAt) && Date.now() - quietUpdateAt < QUIET_RELAUNCH_MS
    if (quietUpdateAt) writeState({ quietUpdateAt: null })
    const startHidden =
      launcher ||
      afterQuietUpdate ||
      process.argv.includes('--hidden') ||
      (process.platform === 'darwin' && app.getLoginItemSettings().wasOpenedAtLogin)
    lang = pickLang(readState().lang || app.getLocale())
    Menu.setApplicationMenu(appMenu())
    server = resolveServerUrl({
      argv: process.argv,
      env: process.env,
      saved: readJson(configPath()).serverUrl,
      baked: BAKED_URL,
    })
    if (server) appUrl = new URL(server.url)
    initAutostart()
    shortcutTaken = !registerShortcut(binds().launcher)
    powerMonitor.on('resume', resumed)
    createTray()
    startUpdates()
    if (selfUpdating) logUpdate(`started from ${process.execPath} (${updates}${startHidden ? ', hidden' : ''})`)
    if (squirrel) retireNsis().catch((err) => logUpdate(`retiring NSIS failed: ${err?.message ?? err}`))
    if (appUrl) {
      createWindow(startHidden)
      if (launcher) toggleLauncher()
    } else if (!startHidden || launcher) {
      openSetup()
    }
  })
}
