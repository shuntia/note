'use strict'

const { contextBridge, ipcRenderer } = require('electron')

contextBridge.exposeInMainWorld('noteWidget', {
  onClock: (fn) => ipcRenderer.on('widget:clock', (_event, clock) => fn(clock)),
  onWords: (fn) => ipcRenderer.on('widget:words', (_event, words) => fn(words)),
  onSide: (fn) => ipcRenderer.on('widget:side', (_event, side) => fn(side === 'right' ? 'right' : 'left')),
  onPlace: (fn) =>
    ipcRenderer.on('widget:place', (_event, place) =>
      fn({ side: place?.side === 'right' ? 'right' : 'left', rise: place?.rise === 'down' ? 'down' : 'up' }),
    ),
  onNotice: (fn) => ipcRenderer.on('widget:notice', (_event, notice) => fn(notice ?? null)),
  onThread: (fn) => ipcRenderer.on('widget:thread', (_event, thread) => fn(thread)),
  onBlur: (fn) => ipcRenderer.on('widget:blur', () => fn()),
  wide: (on) => ipcRenderer.send('widget:wide', on === true),
  drag: (phase, x, y) => ipcRenderer.send('widget:drag', phase, x, y),
  act: (action) => ipcRenderer.send('widget:act', action),
  mode: (mode) => ipcRenderer.send('widget:mode', mode),
  ring: (action) => ipcRenderer.send('widget:ring', action),
  say: (text) => ipcRenderer.send('widget:say', String(text)),
})
