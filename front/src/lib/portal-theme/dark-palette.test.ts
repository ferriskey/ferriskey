import test from 'node:test'
import assert from 'node:assert/strict'

import { defaultTheme, mergeWithDefaults } from './theme.ts'
import {
  disableDarkPalette,
  enableDarkPalette,
  hasDarkPalette,
  paletteView,
  setPaletteColor,
} from './dark-palette.ts'

const LIGHT_ONLY = mergeWithDefaults({ colors: { bodyText: '#111111', pageBackground: '#fafafa' } })
const WITH_DARK = mergeWithDefaults({
  colors: { bodyText: '#111111' },
  darkColors: { bodyText: '#f5f5f5', pageBackground: '#0a0a0a' },
})

test('a theme without a dark palette edits its light colours, whatever palette is asked', () => {
  for (const palette of ['light', 'dark'] as const) {
    const edited = setPaletteColor(LIGHT_ONLY, palette, 'bodyText', '#222222')

    assert.equal(edited.colors.bodyText, '#222222')
    assert.equal(hasDarkPalette(edited), false)
  }
})

test('a theme without a dark palette is saved without the dark key', () => {
  const edited = setPaletteColor(LIGHT_ONLY, 'light', 'links', '#000000')

  assert.equal(JSON.stringify(edited).includes('darkColors'), false)
})

test('enabling the dark palette starts it from a copy of the light colours', () => {
  const enabled = enableDarkPalette(LIGHT_ONLY)

  assert.equal(hasDarkPalette(enabled), true)
  assert.deepEqual(paletteView(enabled, 'dark').colors, LIGHT_ONLY.colors)
  assert.deepEqual(enabled.colors, LIGHT_ONLY.colors)
})

test('enabling a dark palette that exists keeps it', () => {
  assert.equal(enableDarkPalette(WITH_DARK), WITH_DARK)
})

test('disabling the dark palette removes the key and keeps every other token', () => {
  const disabled = disableDarkPalette(WITH_DARK)

  assert.equal(hasDarkPalette(disabled), false)
  assert.equal(JSON.stringify(disabled).includes('darkColors'), false)
  assert.deepEqual(disabled, {
    colors: WITH_DARK.colors,
    fonts: WITH_DARK.fonts,
    borders: WITH_DARK.borders,
    spacing: WITH_DARK.spacing,
  })
})

test('disabling a theme without a dark palette changes nothing', () => {
  assert.equal(disableDarkPalette(LIGHT_ONLY), LIGHT_ONLY)
})

test('a colour set on the dark palette leaves the light colours untouched', () => {
  const edited = setPaletteColor(WITH_DARK, 'dark', 'links', '#93c5fd')

  assert.equal(paletteView(edited, 'dark').colors.links, '#93c5fd')
  assert.deepEqual(edited.colors, WITH_DARK.colors)
})

test('a colour set on the light palette leaves the dark colours untouched', () => {
  const edited = setPaletteColor(WITH_DARK, 'light', 'links', '#1d4ed8')

  assert.equal(edited.colors.links, '#1d4ed8')
  assert.deepEqual(paletteView(edited, 'dark').colors, paletteView(WITH_DARK, 'dark').colors)
})

test('the dark view shows the dark colours and defaults for the tokens it misses', () => {
  const view = paletteView(WITH_DARK, 'dark')

  assert.equal(view.colors.bodyText, '#f5f5f5')
  assert.equal(view.colors.pageBackground, '#0a0a0a')
  assert.equal(view.colors.links, defaultTheme.colors.links)
  assert.deepEqual(view.fonts, WITH_DARK.fonts)
  assert.deepEqual(view.borders, WITH_DARK.borders)
  assert.deepEqual(view.spacing, WITH_DARK.spacing)
})

test('the light view is the theme itself', () => {
  assert.equal(paletteView(WITH_DARK, 'light'), WITH_DARK)
})

test('the dark view of a theme without a dark palette is the theme itself', () => {
  assert.equal(paletteView(LIGHT_ONLY, 'dark'), LIGHT_ONLY)
})
