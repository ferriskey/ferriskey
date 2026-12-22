import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  MAX_CLIENT_SECRET_GRACE_SECS,
  MAX_CLIENT_SECRET_LIFETIME_SECS,
  secretPolicyBody,
  secretPolicyDirty,
  validateRealmSecretDefaultGrace,
  validateRealmSecretLifetime,
} from './client-secret-policy.ts'

test('realm secret lifetime accepts null or 1..=10 years', () => {
  assert.equal(validateRealmSecretLifetime(null), undefined)
  assert.equal(validateRealmSecretLifetime(1), undefined)
  assert.equal(validateRealmSecretLifetime(MAX_CLIENT_SECRET_LIFETIME_SECS), undefined)
  assert.equal(validateRealmSecretLifetime(0), 'lifetime_out_of_range')
  assert.equal(validateRealmSecretLifetime(-1), 'lifetime_out_of_range')
  assert.equal(validateRealmSecretLifetime(MAX_CLIENT_SECRET_LIFETIME_SECS + 1), 'lifetime_out_of_range')
  assert.equal(validateRealmSecretLifetime(1.5), 'lifetime_out_of_range')
})

test('realm default grace accepts null or 0..=30 days', () => {
  assert.equal(validateRealmSecretDefaultGrace(null), undefined)
  assert.equal(validateRealmSecretDefaultGrace(0), undefined)
  assert.equal(validateRealmSecretDefaultGrace(MAX_CLIENT_SECRET_GRACE_SECS), undefined)
  assert.equal(validateRealmSecretDefaultGrace(-1), 'grace_out_of_range')
  assert.equal(validateRealmSecretDefaultGrace(MAX_CLIENT_SECRET_GRACE_SECS + 1), 'grace_out_of_range')
  assert.equal(validateRealmSecretDefaultGrace(10.5), 'grace_out_of_range')
})

test('secretPolicyBody emits only changed fields including explicit null to clear', () => {
  const pristine = { clientSecretLifetimeSecs: 86_400, clientSecretDefaultGraceSecs: 3_600 }
  assert.equal(secretPolicyDirty(pristine, pristine), false)
  assert.deepEqual(secretPolicyBody(pristine, pristine), {})

  const cleared = { clientSecretLifetimeSecs: null, clientSecretDefaultGraceSecs: 3_600 }
  assert.equal(secretPolicyDirty(cleared, pristine), true)
  assert.deepEqual(secretPolicyBody(cleared, pristine), {
    client_secret_lifetime_secs: null,
  })
})
