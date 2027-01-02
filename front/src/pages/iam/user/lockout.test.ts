import test from 'node:test'
import assert from 'node:assert/strict'
import { getUserLockoutState, isUserLocked } from './lockout.ts'

const NOW = Date.parse('2026-12-22T12:00:00.000Z')

test('returns unlocked when neither permanent nor future temporary lock is set', () => {
  const state = getUserLockoutState(
    {
      permanently_locked: false,
      permanently_locked_at: null,
      locked_until: null,
    },
    NOW
  )
  assert.deepEqual(state, { kind: 'unlocked' })
  assert.equal(isUserLocked({ permanently_locked: false, locked_until: null }, NOW), false)
})

test('returns unlocked when temporary lock has expired', () => {
  const state = getUserLockoutState(
    {
      permanently_locked: false,
      permanently_locked_at: null,
      locked_until: '2026-12-22T11:59:59.000Z',
    },
    NOW
  )
  assert.deepEqual(state, { kind: 'unlocked' })
})

test('returns temporary when locked_until is in the future', () => {
  const lockedUntil = '2026-12-22T12:15:00.000Z'
  const state = getUserLockoutState(
    {
      permanently_locked: false,
      permanently_locked_at: null,
      locked_until: lockedUntil,
    },
    NOW
  )
  assert.deepEqual(state, { kind: 'temporary', lockedUntil })
  assert.equal(
    isUserLocked({ permanently_locked: false, locked_until: lockedUntil }, NOW),
    true
  )
})

test('prefers permanent lock over temporary locked_until', () => {
  const lockedAt = '2026-12-22T11:45:00.000Z'
  const state = getUserLockoutState(
    {
      permanently_locked: true,
      permanently_locked_at: lockedAt,
      locked_until: '2026-12-22T12:15:00.000Z',
    },
    NOW
  )
  assert.deepEqual(state, { kind: 'permanent', lockedAt })
  assert.equal(
    isUserLocked(
      { permanently_locked: true, permanently_locked_at: lockedAt, locked_until: null },
      NOW
    ),
    true
  )
})
