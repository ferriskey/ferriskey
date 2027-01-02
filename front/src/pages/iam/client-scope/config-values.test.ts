import test from 'node:test'
import assert from 'node:assert/strict'

import { withCurrentJsonTypeKey } from './config-values.ts'

test('a claim type saved under the old key moves to the current one', () => {
  assert.deepEqual(withCurrentJsonTypeKey({ 'claim.name': 'level', 'claim.value.type': 'int' }), {
    'claim.name': 'level',
    'jsonType.label': 'int',
  })
})

test('the current key wins when both are saved', () => {
  assert.deepEqual(
    withCurrentJsonTypeKey({ 'jsonType.label': 'boolean', 'claim.value.type': 'String' }),
    { 'jsonType.label': 'boolean' }
  )
})

test('a config without a claim type is left as it is', () => {
  assert.deepEqual(withCurrentJsonTypeKey({ 'claim.name': 'level' }), { 'claim.name': 'level' })
})
