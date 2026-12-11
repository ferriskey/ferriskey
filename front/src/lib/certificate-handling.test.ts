import assert from 'node:assert/strict'
import { test } from 'node:test'
import { certificateHandling } from './certificate-handling.ts'

test('certificate handling is unknown until the server has answered', () => {
  assert.equal(certificateHandling(undefined), 'unknown')
  assert.equal(certificateHandling(undefined, false), 'unknown')
})

test('certificate handling is unavailable when the server could not be asked', () => {
  assert.equal(certificateHandling(undefined, true), 'unavailable')
})

test('an answer already received still counts when asking again fails', () => {
  assert.equal(
    certificateHandling({ token_endpoint_auth_methods_supported: ['tls_client_auth'] }, true),
    'on'
  )
  assert.equal(certificateHandling({}, true), 'off')
})

test('certificate handling follows the methods the server advertises', () => {
  assert.equal(
    certificateHandling({ token_endpoint_auth_methods_supported: ['client_secret_basic'] }),
    'off'
  )
  assert.equal(certificateHandling({}), 'off')
  assert.equal(
    certificateHandling({
      token_endpoint_auth_methods_supported: ['client_secret_basic', 'tls_client_auth'],
    }),
    'on'
  )
})
