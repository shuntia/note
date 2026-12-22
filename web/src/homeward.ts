const ACTIVITY = ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart', 'scroll'] as const

// `idle` runs each time `target` has gone `ms` without any input; input restarts the wait.
export function watchIdle(target: EventTarget, ms: number, idle: () => void): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined
  const wake = () => {
    clearTimeout(timer)
    timer = setTimeout(idle, ms)
  }
  wake()
  for (const type of ACTIVITY) target.addEventListener(type, wake, { passive: true, capture: true })
  return () => {
    clearTimeout(timer)
    for (const type of ACTIVITY) target.removeEventListener(type, wake, { capture: true })
  }
}

// A field holding unsent words keeps the user where they are.
export function drafting(el: Element | null): boolean {
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement) return el.value.trim() !== ''
  return el instanceof HTMLElement && el.isContentEditable && (el.textContent ?? '').trim() !== ''
}
