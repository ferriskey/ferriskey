import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  DEFAULT_CUSTOM_SECRET_LIFETIME_SECS,
  MAX_CUSTOM_SECRET_LIFETIME_SECS,
  defaultRotateGraceChoice,
  formatDurationParts,
  isSecretExpiredAt,
  pristineSecretLifetime,
  rotateRequestBody,
  secretLifetimeDirty,
  secretLifetimeIssue,
  secretLifetimeValue,
} from './client-secret-lifetime.ts'

test('maps stored secret_lifetime_secs to inherit, never, and custom modes', () => {
  assert.deepEqual(pristineSecretLifetime(null), {
    mode: 'inherit',
    customSecs: DEFAULT_CUSTOM_SECRET_LIFETIME_SECS,
  })
  assert.deepEqual(pristineSecretLifetime(0), {
    mode: 'never',
    customSecs: DEFAULT_CUSTOM_SECRET_LIFETIME_SECS,
  })
  assert.deepEqual(pristineSecretLifetime(86_400), {
    mode: 'custom',
    customSecs: 86_400,
  })

  assert.equal(secretLifetimeValue({ mode: 'inherit', customSecs: 86_400 }), null)
  assert.equal(secretLifetimeValue({ mode: 'never', customSecs: 86_400 }), 0)
  assert.equal(secretLifetimeValue({ mode: 'custom', customSecs: 3_600 }), 3_600)
})

test('validates custom secret lifetime bounds and tracks dirtiness', () => {
  assert.equal(secretLifetimeIssue({ mode: 'inherit', customSecs: 0 }), undefined)
  assert.equal(secretLifetimeIssue({ mode: 'never', customSecs: null }), undefined)
  assert.equal(secretLifetimeIssue({ mode: 'custom', customSecs: 1 }), undefined)
  assert.equal(
    secretLifetimeIssue({ mode: 'custom', customSecs: MAX_CUSTOM_SECRET_LIFETIME_SECS }),
    undefined
  )
  assert.equal(secretLifetimeIssue({ mode: 'custom', customSecs: 0 }), 'custom_out_of_range')
  assert.equal(secretLifetimeIssue({ mode: 'custom', customSecs: null }), 'custom_out_of_range')
  assert.equal(
    secretLifetimeIssue({ mode: 'custom', customSecs: MAX_CUSTOM_SECRET_LIFETIME_SECS + 1 }),
    'custom_out_of_range'
  )

  assert.equal(secretLifetimeDirty(pristineSecretLifetime(null), null), false)
  assert.equal(secretLifetimeDirty({ mode: 'never', customSecs: 86_400 }, null), true)
  assert.equal(secretLifetimeDirty({ mode: 'never', customSecs: 86_400 }, 0), false)
})

test('detects expired secrets against current timestamp', () => {
  const now = Date.parse('2026-12-22T12:00:00Z')
  assert.equal(isSecretExpiredAt(null, now), false)
  assert.equal(isSecretExpiredAt('2026-12-22T12:00:01Z', now), false)
  assert.equal(isSecretExpiredAt('2026-12-22T12:00:00Z', now), true)
  assert.equal(isSecretExpiredAt('2026-12-22T11:59:59Z', now), true)
})

test('rotate request defaults to realm_default and sends explicit 0 for immediate cut-off', () => {
  assert.equal(defaultRotateGraceChoice(), 'realm_default')

  assert.deepEqual(rotateRequestBody('realm_default'), {})
  assert.deepEqual(rotateRequestBody('0'), { grace_period_secs: 0 })
  assert.deepEqual(rotateRequestBody('3600'), { grace_period_secs: 3_600 })
})

test('formatDurationParts picks the coarsest exact duration unit', () => {
  assert.deepEqual(formatDurationParts(0), { value: 0, unit: 'seconds' })
  assert.deepEqual(formatDurationParts(45), { value: 45, unit: 'seconds' })
  assert.deepEqual(formatDurationParts(300), { value: 5, unit: 'minutes' })
  assert.deepEqual(formatDurationParts(7_200), { value: 2, unit: 'hours' })
  assert.deepEqual(formatDurationParts(7_776_000), { value: 90, unit: 'days' })
})
