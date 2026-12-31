import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isBodyFilled } from './policy-body.ts'
import { countPoliciesOf, slotsOf } from './template-slots.ts'

test('finds the blanks of a template', () => {
  assert.deepEqual(slotsOf('permit(principal in ?principal, action, resource);'), ['?principal'])
  assert.deepEqual(slotsOf('permit(principal == ?principal, action, resource in ?resource);'), [
    '?principal',
    '?resource',
  ])
})

test('ignores a blank written in a comment or a string', () => {
  const source = '// ?resource\npermit(principal, action, resource) when { context.a == "?principal" };'
  assert.deepEqual(slotsOf(source), [])
})

test('reads a double slash inside a string as text', () => {
  const source =
    'permit(principal, action == A::Action::"http://a", resource in ?resource);'
  assert.deepEqual(slotsOf(source), ['?resource'])
})

test('counts the policies made from a template', () => {
  const linked = (template_id: string) => ({
    body: { type: 'linked' as const, template_id, links: {} },
  })
  const written = { body: { type: 'static' as const, source: '' } }
  assert.equal(countPoliciesOf('a', [linked('a'), linked('b'), written, linked('a')]), 2)
})

test('a linked policy is filled once every blank has a type and an identifier', () => {
  const body = (links: Record<string, { type: string; id: string }>) => ({
    type: 'linked' as const,
    template_id: 'a',
    links,
  })
  assert.equal(isBodyFilled(body({ '?principal': { type: 'FerrisKey::Role', id: '1' } })), true)
  assert.equal(isBodyFilled(body({ '?principal': { type: 'FerrisKey::Role', id: ' ' } })), false)
  assert.equal(isBodyFilled(body({})), false)
})
