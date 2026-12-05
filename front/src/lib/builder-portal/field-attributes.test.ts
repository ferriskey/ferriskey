import test from 'node:test'
import assert from 'node:assert/strict'

import { FORM_ERROR_ID, fieldAttributes } from './field-attributes.ts'

const VERBATIM = { autoCapitalize: 'none', autoCorrect: 'off', spellCheck: false }
const IN_ERROR = { 'aria-invalid': true, 'aria-describedby': FORM_ERROR_ID }

test('identifier and password fields are typed as they are', () => {
  for (const type of ['email_input', 'username_input', 'password_input', 'password_confirm_input']) {
    assert.deepEqual(fieldAttributes(type, null), VERBATIM, type)
  }
})

test('name, generic and one-time-code fields keep the keyboard defaults', () => {
  for (const type of ['first_name_input', 'last_name_input', 'input', 'totp_input']) {
    assert.deepEqual(fieldAttributes(type, null), {}, type)
  }
})

test('a field of a form in error is marked invalid and points to the error banner', () => {
  assert.deepEqual(fieldAttributes('first_name_input', 'Invalid credentials'), IN_ERROR)
  assert.deepEqual(fieldAttributes('password_input', 'Invalid credentials'), {
    ...VERBATIM,
    ...IN_ERROR,
  })
})

test('a form without an error leaves its fields unmarked', () => {
  for (const formError of [null, undefined, '']) {
    assert.deepEqual(fieldAttributes('first_name_input', formError), {})
  }
})
