import assert from 'node:assert/strict'
import { test } from 'node:test'
import { initialsOf } from './initials.ts'

test('takes the first letter of the first and last words', () => {
  assert.equal(initialsOf('Marie Claire Dupont'), 'MD')
})

test('takes one letter from a single word', () => {
  assert.equal(initialsOf('admin'), 'A')
})

test('keeps a character outside the basic plane whole', () => {
  assert.equal(initialsOf('𝒜da'), '𝒜')
})

test('gives nothing for a blank name', () => {
  assert.equal(initialsOf('  '), '')
})
