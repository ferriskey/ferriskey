import test from 'node:test'
import assert from 'node:assert/strict'

import {
  MAX_HEADING_CHARS,
  MAX_LOGO_BYTES,
  isBrandPanelEmpty,
  isLogoDataUri,
  isSafeLinkUrl,
  panelSurfaceStyle,
  placementStyle,
  readBrandPanel,
} from './brand-panel.ts'

const PNG = 'data:image/png;base64,iVBORw0KGgo='
const EMPTY = { logo: null, heading: '', items: [], links: [], placement: 'start' }

test('isSafeLinkUrl accepts https and rooted paths', () => {
  for (const url of ['https://example.com/terms', '/privacy', '/a?b=c#d']) {
    assert.equal(isSafeLinkUrl(url), true, url)
  }
})

test('isSafeLinkUrl refuses everything else', () => {
  const refused = [
    'http://example.com',
    'javascript:alert(1)',
    'JaVaScRiPt:alert(1)',
    '//evil.example',
    'data:text/html,x',
    'mailto:a@b.c',
    '',
    'https://',
    '/a b',
    '/a\\b',
    `/${'a'.repeat(2048)}`,
  ]
  for (const url of refused) {
    assert.equal(isSafeLinkUrl(url), false, url)
  }
})

test('isSafeLinkUrl refuses a control character', () => {
  for (const url of ['/a\u0001b', '/a\u007fb', 'https://example.com/\u0085']) {
    assert.equal(isSafeLinkUrl(url), false, JSON.stringify(url))
  }
})

test('isLogoDataUri accepts one sample per allowed mime', () => {
  for (const mime of ['image/png', 'image/jpeg', 'image/webp', 'image/svg+xml']) {
    assert.equal(isLogoDataUri(`data:${mime};base64,AAAA`), true, mime)
  }
})

test('isLogoDataUri refuses other values', () => {
  const refused = [
    'https://example.com/logo.png',
    'data:text/html;base64,AAAA',
    'data:image/png,AAAA',
    'data:image/gif;base64,AAAA',
    'data:image/png;base64,AA AA',
    `data:image/png;base64,${'A'.repeat(MAX_LOGO_BYTES)}`,
  ]
  for (const value of refused) {
    assert.equal(isLogoDataUri(value), false, value.slice(0, 40))
  }
})

test('readBrandPanel round-trips a valid panel', () => {
  const panel = {
    logo: { src: PNG, alt: 'Acme' },
    heading: 'Welcome',
    items: ['One', 'Two'],
    links: [{ label: 'Terms', url: 'https://example.com/terms' }],
    placement: 'end',
  }
  const props = {
    logo: PNG,
    logoAlt: 'Acme',
    heading: 'Welcome',
    items: ['One', 'Two'],
    links: panel.links,
    placement: 'end',
  }
  assert.deepEqual(readBrandPanel(props), panel)
})

test('readBrandPanel drops an unusable logo', () => {
  assert.equal(readBrandPanel({ logo: PNG }).logo, null)
  assert.equal(readBrandPanel({ logo: PNG, logoAlt: '  ' }).logo, null)
  assert.equal(readBrandPanel({ logo: 'https://x.test/a.png', logoAlt: 'a' }).logo, null)
})

test('readBrandPanel bounds and filters items', () => {
  const nine = Array.from({ length: 9 }, (_, i) => `item ${i}`)
  assert.equal(readBrandPanel({ items: nine }).items.length, 6)
  assert.deepEqual(readBrandPanel({ items: ['a', '  ', 3, null, 'b'] }).items, ['a', 'b'])
  assert.equal(readBrandPanel({ items: ['x'.repeat(500)] }).items[0].length, 160)
})

test('readBrandPanel drops unsafe links and keeps safe siblings', () => {
  const links = [
    { label: 'Bad', url: 'javascript:alert(1)' },
    { label: 'Good', url: '/privacy' },
    { label: ' ', url: '/blank' },
  ]
  assert.deepEqual(readBrandPanel({ links }).links, [{ label: 'Good', url: '/privacy' }])
})

test('readBrandPanel cuts links to four', () => {
  const links = Array.from({ length: 6 }, (_, i) => ({ label: `l${i}`, url: `/p${i}` }))
  assert.equal(readBrandPanel({ links }).links.length, 4)
})

test('readBrandPanel truncates heading and falls back on placement', () => {
  const heading = readBrandPanel({ heading: 'h'.repeat(300) }).heading
  assert.equal(heading.length, MAX_HEADING_CHARS)
  assert.equal(readBrandPanel({ placement: 'left' }).placement, 'start')
})

test('readBrandPanel survives garbage', () => {
  assert.deepEqual(readBrandPanel({}), EMPTY)
  assert.deepEqual(readBrandPanel({ items: 'x', links: 3, logo: 42 }), EMPTY)
})

test('placementStyle maps the three placements', () => {
  assert.deepEqual(placementStyle('start'), { order: -1 })
  assert.deepEqual(placementStyle('end'), { order: 1 })
  assert.deepEqual(placementStyle('top'), { order: -1, gridColumn: '1 / -1', flexBasis: '100%' })
})

test('the panel paints the widget surface under its body text', () => {
  const style = panelSurfaceStyle()

  assert.equal(style.backgroundColor, 'var(--fk-color-widget-bg, #ffffff)')
  assert.equal(style.color, 'var(--fk-color-body-text, #1e212a)')
})

test('the panel surface follows the widget radius and padding of the theme', () => {
  const style = panelSurfaceStyle()

  assert.equal(style.borderRadius, 'var(--fk-radius-widget, 12px)')
  assert.equal(style.padding, 'var(--fk-spacing-widget-padding, 32px)')
})

test('a panel with no logo, heading, point or link is empty', () => {
  assert.equal(isBrandPanelEmpty(readBrandPanel({})), true)
  assert.equal(isBrandPanelEmpty(readBrandPanel({ placement: 'top' })), true)
  assert.equal(isBrandPanelEmpty(readBrandPanel({ heading: '   ', items: [''], links: [{ label: '', url: '' }] })), true)
})

test('a panel holding any one piece of content is not empty', () => {
  const filled = [
    { logo: PNG, logoAlt: 'Acme' },
    { heading: 'Acme' },
    { items: ['One point'] },
    { links: [{ label: 'Terms', url: '/terms' }] },
  ]

  for (const props of filled) {
    assert.equal(isBrandPanelEmpty(readBrandPanel(props)), false, JSON.stringify(props))
  }
})
