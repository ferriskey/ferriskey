import test from 'node:test'
import assert from 'node:assert/strict'

import { isHiddenAtRuntime } from './runtime-visibility.ts'

test('the live portal shows the passkey button only when the realm enables passkeys', () => {
  assert.equal(isHiddenAtRuntime('passkey_button', { runtime: true, passkeyEnabled: true }), false)
  assert.equal(isHiddenAtRuntime('passkey_button', { runtime: true, passkeyEnabled: false }), true)
})

test('the live portal keeps the passkey button hidden until the login settings are known', () => {
  assert.equal(isHiddenAtRuntime('passkey_button', { runtime: true }), true)
})

test('the builder preview always shows the passkey button', () => {
  assert.equal(isHiddenAtRuntime('passkey_button', { passkeyEnabled: false }), false)
  assert.equal(isHiddenAtRuntime('passkey_button', { runtime: false }), false)
})

test('the live portal hides the sign-in link only when the page asks for it', () => {
  assert.equal(isHiddenAtRuntime('back_to_login_link', { runtime: true, hideSignInLink: true }), true)
  assert.equal(isHiddenAtRuntime('back_to_login_link', { runtime: true }), false)
  assert.equal(isHiddenAtRuntime('back_to_login_link', { hideSignInLink: true }), false)
})

test('the passkey setting leaves the other blocks visible', () => {
  for (const type of ['submit_button', 'magic_link_button', 'password_input']) {
    assert.equal(isHiddenAtRuntime(type, { runtime: true, passkeyEnabled: false }), false, type)
  }
})
