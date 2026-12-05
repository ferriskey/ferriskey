import test from 'node:test'
import assert from 'node:assert/strict'

import { resolveAutoComplete } from './autocomplete.ts'

function block(type: string, props: Record<string, unknown> = {}) {
  return { type, props }
}

test('a login page hints the identifier as username and the password as current', () => {
  assert.equal(resolveAutoComplete(block('email_input'), 'login'), 'username')
  assert.equal(resolveAutoComplete(block('username_input'), 'login'), 'username')
  assert.equal(resolveAutoComplete(block('password_input'), 'login'), 'current-password')
})

test('register and reset-password pages hint both password fields as new', () => {
  for (const pageType of ['register', 'reset_password'] as const) {
    assert.equal(resolveAutoComplete(block('password_input'), pageType), 'new-password', pageType)
    assert.equal(
      resolveAutoComplete(block('password_confirm_input'), pageType),
      'new-password',
      pageType,
    )
  }
})

test('the email field keeps the email hint away from the login page', () => {
  for (const pageType of ['register', 'magic_link_request', 'forgot_password'] as const) {
    assert.equal(resolveAutoComplete(block('email_input'), pageType), 'email', pageType)
  }
})

test('a generic input keeps the hint its author set, whatever the page', () => {
  for (const pageType of ['login', 'register', undefined] as const) {
    assert.equal(
      resolveAutoComplete(block('input', { autoComplete: 'organization' }), pageType),
      'organization',
    )
    assert.equal(resolveAutoComplete(block('input'), pageType), undefined)
  }
})

test('without a page type the hints stay what they were', () => {
  assert.equal(resolveAutoComplete(block('email_input')), 'email')
  assert.equal(resolveAutoComplete(block('password_input')), 'current-password')
  assert.equal(resolveAutoComplete(block('password_confirm_input')), 'new-password')
  assert.equal(resolveAutoComplete(block('first_name_input')), 'given-name')
  assert.equal(resolveAutoComplete(block('last_name_input')), 'family-name')
  assert.equal(resolveAutoComplete(block('totp_input')), 'one-time-code')
})
