import { expect, test } from 'vitest'
import { bindLabel, canonical, chorded, comboOf, globalOk } from './keys'

const press = (init: Partial<KeyboardEvent>) =>
  ({ ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, ...init }) as KeyboardEvent

test('a press spells a canonical bind', () => {
  expect(comboOf(press({ key: 'n', code: 'KeyN' }), false)).toBe('N')
  expect(comboOf(press({ key: 'K', code: 'KeyK', ctrlKey: true, shiftKey: true }), false)).toBe('CommandOrControl+Shift+K')
  expect(comboOf(press({ key: 'k', code: 'KeyK', metaKey: true }), true)).toBe('CommandOrControl+K')
  expect(comboOf(press({ key: 'å', code: 'KeyA', altKey: true }), true)).toBe('Alt+A')
  expect(comboOf(press({ key: '!', code: 'Digit1', shiftKey: true }), false)).toBe('Shift+1')
  expect(comboOf(press({ key: ' ', code: 'Space', ctrlKey: true }), false)).toBe('CommandOrControl+Space')
  expect(comboOf(press({ key: 'Shift', code: 'ShiftLeft', shiftKey: true }), false)).toBeNull()
})

test('stored binds are reordered or refused', () => {
  expect(canonical('Shift+CommandOrControl+K')).toBe('CommandOrControl+Shift+K')
  expect(canonical('Hyper+K')).toBeNull()
  expect(canonical('Ctrl+Ctrl+K')).toBeNull()
  expect(canonical(3)).toBeNull()
})

test('only chords work inside text fields and globally', () => {
  expect(chorded('N')).toBe(false)
  expect(chorded('Shift+N')).toBe(false)
  expect(chorded('Alt+N')).toBe(true)
  expect(globalOk('F9')).toBe(true)
  expect(globalOk('Shift+N')).toBe(false)
})

test('labels follow the platform', () => {
  expect(bindLabel('CommandOrControl+Shift+Space', true)).toBe('⌘⇧Space')
  expect(bindLabel('CommandOrControl+Shift+Space', false)).toBe('Ctrl+Shift+Space')
})
