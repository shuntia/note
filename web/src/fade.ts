type Clock = {
  now: () => number
  set: (fn: () => void, ms: number) => number
  clear: (id: number) => void
}

const realClock: Clock = {
  now: () => Date.now(),
  set: (fn, ms) => window.setTimeout(fn, ms),
  clear: (id) => window.clearTimeout(id),
}

export type Fade = {
  // Held while the user is on the notice (hover, focus); the countdown waits.
  hold(on: boolean): void
  // Out of view (a hidden tab, a minimized window) the countdown waits too.
  view(visible: boolean): void
  stop(): void
}

// `gone` runs once the notice has sat unattended in view for `ms`.
export function makeFade(ms: number, gone: () => void, clock: Clock = realClock): Fade {
  let left = ms
  let held = false
  let visible = true
  let since: number | null = null
  let timer: number | null = null
  let over = false

  const pause = () => {
    if (timer !== null) clock.clear(timer)
    timer = null
    if (since !== null) left -= clock.now() - since
    since = null
  }
  const run = () => {
    if (over || held || !visible || timer !== null) return
    since = clock.now()
    timer = clock.set(() => {
      over = true
      timer = null
      gone()
    }, Math.max(0, left))
  }

  run()
  return {
    hold(on) {
      held = on
      if (on) pause()
      else run()
    },
    view(v) {
      visible = v
      if (v) run()
      else pause()
    },
    stop() {
      over = true
      pause()
    },
  }
}
