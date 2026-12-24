'use strict'

// Where a square of `size` sits at each edge and at the middle, along one axis of the area.
function stops(start, length, size, margin) {
  return { near: start + margin, mid: Math.round(start + (length - size) / 2), far: start + length - size - margin }
}

function pullAxis(v, s, pull, midToo) {
  const options = midToo ? [s.near, s.mid, s.far] : [s.near, s.far]
  let best = v
  let gap = pull
  for (const o of options) {
    if (Math.abs(v - o) <= gap) {
      best = o
      gap = Math.abs(v - o)
    }
  }
  return best
}

// Pulls a square's top-left onto the area's corners and edges, and onto an edge's midpoint once it rests on that
// edge, when within `pull` px; otherwise it stays put, kept inside the area.
function snap(at, area, { size, margin, pull }) {
  const sx = stops(area.x, area.width, size, margin)
  const sy = stops(area.y, area.height, size, margin)
  const clamp = (v, lo, hi) => Math.min(Math.max(v, lo), hi)
  let x = clamp(Math.round(at.x), area.x, area.x + area.width - size)
  let y = clamp(Math.round(at.y), area.y, area.y + area.height - size)
  const onEdgeX = Math.abs(x - sx.near) <= pull || Math.abs(x - sx.far) <= pull
  const onEdgeY = Math.abs(y - sy.near) <= pull || Math.abs(y - sy.far) <= pull
  x = pullAxis(x, sx, pull, onEdgeY && !onEdgeX)
  y = pullAxis(y, sy, pull, onEdgeX && !onEdgeY)
  return { x, y }
}

function cornerOf(at, area, { size, margin }) {
  const sx = stops(area.x, area.width, size, margin)
  const sy = stops(area.y, area.height, size, margin)
  const h = at.x === sx.near ? 'left' : at.x === sx.far ? 'right' : null
  const v = at.y === sy.near ? 'top' : at.y === sy.far ? 'bottom' : null
  return h && v ? `${v}-${h}` : null
}

// The positions of an ease-out move from `from` to `to` in `n` frames, ending exactly on `to`.
function glide(from, to, n) {
  if (from.x === to.x && from.y === to.y) return []
  const out = []
  for (let i = 1; i <= n; i++) {
    const t = 1 - (1 - i / n) ** 3
    out.push({ x: Math.round(from.x + (to.x - from.x) * t), y: Math.round(from.y + (to.y - from.y) * t) })
  }
  return out
}

module.exports = { snap, cornerOf, glide }
