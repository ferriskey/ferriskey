import assert from 'node:assert/strict'
import { test } from 'node:test'
import { countPolicies, filterPolicies } from './policy-filter.ts'

const row = (name: string, effect: 'permit' | 'forbid', enabled = true, description?: string) => ({
  policy: { name, description, enabled },
  effect,
})

const rows = [
  row('read-orders', 'permit', true, 'Support reads every order'),
  row('refund', 'permit', false),
  row('block-unverified', 'forbid'),
]

const names = (found: typeof rows) => found.map(({ policy }) => policy.name)

test('counts a disabled policy with its effect too', () => {
  assert.deepEqual(countPolicies(rows), { all: 3, permit: 2, forbid: 1, disabled: 1 })
})

test('searches the name and the description', () => {
  assert.deepEqual(names(filterPolicies(rows, 'all', ' SUPPORT ')), ['read-orders'])
  assert.deepEqual(names(filterPolicies(rows, 'all', 'block')), ['block-unverified'])
})

test('combines the search with the filter', () => {
  assert.deepEqual(names(filterPolicies(rows, 'permit', '')), ['read-orders', 'refund'])
  assert.deepEqual(names(filterPolicies(rows, 'forbid', 'refund')), [])
})
