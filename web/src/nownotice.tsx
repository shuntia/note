import { useEffect, useRef, useState } from 'react'
import { makeFade } from './fade'

export type NowNoticeItem = { id: number; title: string; body: string; conversationId: number }

const LIFETIME_MS = 30_000

// A message from Note, set under the Now arc: a tap opens its thread, and left alone it fades away.
export function NowNotice({ notice, onOpen, onDismiss }: { notice: NowNoticeItem; onOpen: () => void; onDismiss: () => void }) {
  const [leaving, setLeaving] = useState(false)
  const fade = useRef<ReturnType<typeof makeFade> | null>(null)

  useEffect(() => {
    const f = makeFade(LIFETIME_MS, () => setLeaving(true))
    fade.current = f
    f.view(!document.hidden)
    const seen = () => f.view(!document.hidden)
    document.addEventListener('visibilitychange', seen)
    return () => {
      document.removeEventListener('visibilitychange', seen)
      f.stop()
    }
  }, [notice.id])

  const hold = (on: boolean) => () => fade.current?.hold(on)
  return (
    <button
      className={`now-notice${leaving ? ' leaving' : ''}`}
      role="status"
      onClick={onOpen}
      onPointerEnter={hold(true)}
      onPointerLeave={hold(false)}
      onFocus={hold(true)}
      onBlur={hold(false)}
      onAnimationEnd={(e) => {
        if (leaving && e.animationName === 'now-notice-out') onDismiss()
      }}
    >
      {notice.body || notice.title}
    </button>
  )
}
