import test from 'node:test'
import assert from 'node:assert/strict'

import { detailSummary } from './event-details.ts'

test('a nested detail is shown as JSON', () => {
  assert.equal(
    detailSummary({ name: 'dept', config: { claim: 'department' } }),
    'name=dept · config={"claim":"department"}'
  )
})

test('scalar details keep their plain form', () => {
  assert.equal(
    detailSummary({ name: 'dept', count: 2, previous: null }),
    'name=dept · count=2 · previous=null'
  )
})

test('the reason and the error code are left out', () => {
  assert.equal(detailSummary({ reason: 'locked', error_code: 'e1' }), null)
})
