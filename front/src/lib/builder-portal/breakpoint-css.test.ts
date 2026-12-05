import test from 'node:test'
import assert from 'node:assert/strict'

import { breakpointRule, isSafeCssValue, isSafeNodeId } from './breakpoint-css.ts'

const ADVISORY_PAYLOAD = 'red } } button { background: #f00 !important } @media all { x { color: red'

test('GHSA-6764-7226-gjxj: a value that closes the rule is left out of the stylesheet', () => {
  const rule = breakpointRule('t1', 768, { color: ADVISORY_PAYLOAD, textAlign: 'center' })

  assert.equal(
    rule,
    '@media (min-width: 768px) { [data-fk-id="t1"], [data-sortable-id="t1"] { text-align: center !important; } }',
  )
})

test('GHSA-6764-7226-gjxj: a node whose only override is unsafe emits no rule', () => {
  assert.equal(breakpointRule('t1', 768, { color: ADVISORY_PAYLOAD }), null)
})

test('GHSA-6764-7226-gjxj: a node id that leaves the selector emits no rule', () => {
  for (const id of ['t1"], body { display: none } [x="', 'a b', 'a{', '', 'x'.repeat(65), undefined, 7]) {
    assert.equal(breakpointRule(id, 768, { color: 'red' }), null, String(id))
  }
})

test('keeps the rule the builder has always emitted for ordinary overrides', () => {
  const rule = breakpointRule('node-1764412345678-12', 1024, {
    padding: '32px',
    gridTemplateColumns: 'repeat(2, minmax(0, 1fr))',
    order: 2,
    margin: 0,
    width: undefined,
    gap: '',
  })

  assert.equal(
    rule,
    '@media (min-width: 1024px) { [data-fk-id="node-1764412345678-12"], [data-sortable-id="node-1764412345678-12"] { padding: 32px !important; grid-template-columns: repeat(2, minmax(0, 1fr)) !important; order: 2 !important; margin: 0 !important; } }',
  )
})

test('accepts the values the style helpers and the config panel produce', () => {
  for (const value of [
    'red',
    '#635dff',
    'rgba(0,0,0,0.15)',
    'hsl(210 40% 98% / 0.5)',
    'var(--fk-color-body-text, #111827)',
    'var(--fk-border-input, 1px) solid rgba(0,0,0,0.15)',
    'calc(100vh - 2rem)',
    'min(100%, 420px)',
    '1fr 1fr',
    'flex-start',
    '1.5',
    600,
    0,
    -1,
  ]) {
    assert.equal(isSafeCssValue(value), true, String(value))
  }
})

test('refuses any value that could end its declaration or its rule', () => {
  for (const value of [
    'red; background: blue',
    'red }',
    'red {',
    'red !important',
    'url("https://example.test/x")',
    'url(\'x\')',
    'red /* open',
    'calc(1px',
    'red)',
    'a\nb',
    'red\\',
    '</style>',
    '@import x',
    Number.NaN,
    Number.POSITIVE_INFINITY,
    true,
    null,
    {},
  ]) {
    assert.equal(isSafeCssValue(value), false, String(value))
  }
})

test('accepts the ids the builder and the presets generate', () => {
  for (const id of ['node-1764412345678-12', 'sign-in-card', 'canvas-root', 'a_b', 'x'.repeat(64)]) {
    assert.equal(isSafeNodeId(id), true, id)
  }
})
