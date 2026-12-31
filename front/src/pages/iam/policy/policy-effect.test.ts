import assert from 'node:assert/strict'
import { test } from 'node:test'
import { effectOf } from './policy-effect.ts'

test('reads the effect at the start of a policy', () => {
  assert.equal(effectOf('permit(principal, action, resource);'), 'permit')
  assert.equal(effectOf('\n  forbid (principal, action, resource);'), 'forbid')
})

test('skips comments and annotations', () => {
  const source = '// permit nothing\n@id("a \\"b\\" (c)")\n@advice\nforbid(principal, action, resource);'
  assert.equal(effectOf(source), 'forbid')
})

test('has no effect for an empty or unfinished source', () => {
  assert.equal(effectOf(''), undefined)
  assert.equal(effectOf('// only a comment'), undefined)
  assert.equal(effectOf('permits(principal)'), undefined)
})
