'use strict'

const test = require('node:test')
const assert = require('node:assert/strict')
const { snap, cornerOf, glide } = require('./snap')

const area = { x: 0, y: 0, width: 1000, height: 800 }
const box = { size: 100, margin: 20, pull: 40 }

test('a point far from every edge stays where it is', () => {
  assert.deepEqual(snap({ x: 300, y: 300 }, area, box), { x: 300, y: 300 })
})

test('near a corner it is pulled into the corner', () => {
  assert.deepEqual(snap({ x: 860, y: 655 }, area, box), { x: 880, y: 680 })
  assert.deepEqual(snap({ x: 5, y: 30 }, area, box), { x: 20, y: 20 })
})

test('near one edge only that axis is pulled', () => {
  assert.deepEqual(snap({ x: 870, y: 300 }, area, box), { x: 880, y: 300 })
})

test("an edge's midpoint pulls along the edge once the edge has it", () => {
  assert.deepEqual(snap({ x: 430, y: 690 }, area, box), { x: 450, y: 680 })
  assert.deepEqual(snap({ x: 430, y: 300 }, area, box), { x: 430, y: 300 }, 'the middle of the screen is no anchor')
})

test('it never leaves the work area', () => {
  assert.deepEqual(snap({ x: -500, y: 2000 }, area, box), { x: 20, y: 680 })
})

test('a wider pull reaches further', () => {
  assert.deepEqual(snap({ x: 820, y: 620 }, area, box), { x: 820, y: 620 })
  assert.deepEqual(snap({ x: 820, y: 620 }, area, { ...box, pull: 80 }), { x: 880, y: 680 })
})

test('a corner is named only when the point sits exactly in it', () => {
  assert.equal(cornerOf({ x: 880, y: 680 }, area, box), 'bottom-right')
  assert.equal(cornerOf({ x: 20, y: 20 }, area, box), 'top-left')
  assert.equal(cornerOf({ x: 450, y: 680 }, area, box), null)
})

test('a glide eases out and lands exactly on its end', () => {
  const steps = glide({ x: 0, y: 0 }, { x: 100, y: -50 }, 5)
  assert.equal(steps.length, 5)
  assert.deepEqual(steps.at(-1), { x: 100, y: -50 })
  assert.ok(steps[0].x > 20, 'the first step covers more than an even share')
  assert.deepEqual(glide({ x: 3, y: 4 }, { x: 3, y: 4 }, 5), [])
})
