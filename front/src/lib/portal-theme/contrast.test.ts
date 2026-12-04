import test from 'node:test'
import assert from 'node:assert/strict'

import { contrastRatio, parseColor, readableMutedColor } from './contrast.ts'
import { defaultTheme, themeToCssVars } from './theme.ts'

function ratio(foreground: string, background: string): number {
  const ink = parseColor(foreground)
  const paper = parseColor(background)
  assert.ok(ink, foreground)
  assert.ok(paper, background)
  return contrastRatio(ink, paper)
}

test('contrast follows the WCAG formula', () => {
  assert.equal(Math.round(ratio('#000000', '#ffffff')), 21)
  assert.equal(ratio('#767676', '#ffffff').toFixed(2), '4.54')
  assert.equal(ratio('#fff', '#ffffff'), 1)
})

test('hex, rgb and hsl notations give the same colour', () => {
  assert.deepEqual(parseColor('#1e212a'), parseColor('rgb(30, 33, 42)'))
  assert.deepEqual(parseColor('#1E212A'), parseColor('rgb(30 33 42)'))
  assert.deepEqual(parseColor('hsl(0, 0%, 100%)'), parseColor('#ffffff'))
  assert.deepEqual(parseColor('hsl(120, 100%, 50%)'), parseColor('#00ff00'))
})

test('a colour the parser does not know, or a translucent one, is not read', () => {
  for (const value of ['', 'red', 'var(--fk-color-body-text)', '#12', 'rgba(0, 0, 0, 0.5)', '#00000080']) {
    assert.equal(parseColor(value), null, value)
  }
})

test('the muted colour reaches 4.5:1 whenever the text colour does', () => {
  const pairs = [
    ['#1e212a', '#ffffff'],
    ['rgb(30, 33, 42)', '#ffffff'],
    ['#374151', '#ffffff'],
    ['#767676', '#ffffff'],
    ['#f5fafc', '#0a0a0a'],
    ['#ffffff', '#635dff'],
  ]

  for (const [text, background] of pairs) {
    const muted = readableMutedColor(text, background)
    assert.ok(ratio(muted, background) >= 4.5, `${text} on ${background} gave ${muted}`)
  }
})

test('the muted colour is lighter than a dark text when contrast allows it', () => {
  const muted = readableMutedColor('#1e212a', '#ffffff')

  assert.notEqual(muted, '#1e212a')
  assert.ok(ratio(muted, '#ffffff') < ratio('#1e212a', '#ffffff'))
})

test('a text colour that cannot be muted is returned as it was', () => {
  assert.equal(readableMutedColor('#999999', '#ffffff'), '#999999')
  assert.equal(readableMutedColor('#767676', '#ffffff'), '#767676')
  assert.equal(readableMutedColor('red', '#ffffff'), 'red')
  assert.equal(readableMutedColor('#1e212a', 'var(--surface)'), '#1e212a')
})

test('the theme exposes an input label colour that stays readable on the field', () => {
  const vars = themeToCssVars(defaultTheme)
  const label = vars['--fk-color-input-label']

  assert.ok(label, 'the variable is emitted')
  assert.ok(ratio(label, defaultTheme.colors.widgetBackground) >= 4.5, label)
})
