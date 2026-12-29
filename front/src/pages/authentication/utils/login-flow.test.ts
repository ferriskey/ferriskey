import test from 'node:test'
import assert from 'node:assert/strict'

import {
  canOfferMagicLink,
  canShowForgotPassword,
  canShowRegistration,
  resolveLoginStep,
} from './login-flow.ts'

test('uses the single-step credentials form when password login is enabled', () => {
  assert.equal(resolveLoginStep(true, false), 'credentials')
  assert.equal(resolveLoginStep(true, true), 'credentials')
})

test('starts at the identifier step when password login is disabled', () => {
  assert.equal(resolveLoginStep(false, false), 'identifier')
})

test('advances to the password step once an exempt account is identified', () => {
  assert.equal(resolveLoginStep(false, true), 'password')
})

test('offers magic link only when both magic link and password login are enabled', () => {
  assert.equal(canOfferMagicLink(true, true), true)
  assert.equal(canOfferMagicLink(true, false), false)
  assert.equal(canOfferMagicLink(false, true), false)
  assert.equal(canOfferMagicLink(false, false), false)
})

test('hides forgot-password on the identifier step and allows it on credentials or password steps', () => {
  assert.equal(canShowForgotPassword(true, 'credentials'), true)
  assert.equal(canShowForgotPassword(true, 'password'), true)
  assert.equal(canShowForgotPassword(true, 'identifier'), false)
  assert.equal(canShowForgotPassword(false, 'credentials'), false)
  assert.equal(canShowForgotPassword(false, 'password'), false)
})

test('hides self-registration whenever password login is disabled', () => {
  assert.equal(canShowRegistration(true, true), true)
  assert.equal(canShowRegistration(true, false), false)
  assert.equal(canShowRegistration(false, true), false)
  assert.equal(canShowRegistration(false, false), false)
})
