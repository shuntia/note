'use strict'

const { contextBridge, ipcRenderer } = require('electron')

contextBridge.exposeInMainWorld('noteWidget', {
  onClock: (fn) => ipcRenderer.on('widget:clock', (_event, clock) => fn(clock)),
  onWords: (fn) => ipcRenderer.on('widget:words', (_event, words) => fn(words)),
  onSide: (fn) => ipcRenderer.on('widget:side', (_event, side) => fn(side === 'right' ? 'right' : 'left')),
  wide: (on) => ipcRenderer.send('widget:wide', on === true),
  drag: (phase, x, y) => ipcRenderer.send('widget:drag', phase, x, y),
  act: (action) => ipcRenderer.send('widget:act', action),
  close: () => ipcRenderer.send('widget:close'),
  show: () => ipcRenderer.send('widget:show'),
})
