'use strict'

const { contextBridge, ipcRenderer } = require('electron')

function listen(channel, fn, read = (value) => value) {
  const listener = (_event, value) => fn(read(value))
  ipcRenderer.on(channel, listener)
  return () => ipcRenderer.removeListener(channel, listener)
}

contextBridge.exposeInMainWorld('noteDesktop', {
  ring: (info) => ipcRenderer.send('desktop:ring', info),
  ringStop: () => ipcRenderer.send('desktop:ringStop'),
  onRingAction: (fn) => listen('desktop:ringAction', fn, (action) => (action === 'answer' ? 'answer' : 'decline')),
  show: () => ipcRenderer.send('desktop:show'),
  attention: () => ipcRenderer.send('desktop:attention'),
  settings: () => ipcRenderer.invoke('desktop:settings'),
  set: (key, on) => ipcRenderer.invoke('desktop:set', key, on),
  bind: (action, accel) => ipcRenderer.invoke('desktop:bind', action, accel),
  changeServer: () => ipcRenderer.send('desktop:changeServer'),
  inCall: (on) => ipcRenderer.send('desktop:inCall', on),
  widgetClock: (clock) => ipcRenderer.send('desktop:widgetClock', clock),
  onWidgetAction: (fn) => listen('desktop:widgetAction', fn, String),
  widgetNotice: (notice) => ipcRenderer.invoke('desktop:widgetNotice', notice),
  onWidgetChat: (fn) => listen('desktop:widgetChat', fn),
  widgetThread: (thread) => ipcRenderer.send('desktop:widgetThread', thread),
  shown: () => ipcRenderer.invoke('desktop:shown'),
  onShown: (fn) => listen('desktop:shown', fn, (shown) => shown === true),
  micAccess: () => ipcRenderer.invoke('desktop:micAccess'),
  micSettings: () => ipcRenderer.send('desktop:micSettings'),
  onOpen: (fn) => {
    const stop = listen('desktop:open', fn, String)
    ipcRenderer.send('desktop:openReady')
    return stop
  },
  onResume: (fn) => listen('desktop:resume', () => fn()),
  about: () => ipcRenderer.invoke('desktop:about'),
})
