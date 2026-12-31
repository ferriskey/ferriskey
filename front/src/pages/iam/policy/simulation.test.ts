import assert from 'node:assert/strict'
import { test } from 'node:test'
import { parseJsonObject, simulatedUser } from './simulation.ts'

test('reads a JSON object, and nothing else', () => {
  assert.deepEqual(parseJsonObject('{"mfa": true}'), { mfa: true })
  assert.deepEqual(parseJsonObject('  '), {})
  assert.equal(parseJsonObject('[1]'), undefined)
  assert.equal(parseJsonObject('null'), undefined)
  assert.equal(parseJsonObject('{"mfa":'), undefined)
})

test('describes a user with the roles and organizations as parents', () => {
  const user = { id: 'u1', username: 'ines', email: null, email_verified: true, enabled: true }
  assert.deepEqual(simulatedUser(user, ['r1'], ['o1']), {
    type: 'FerrisKey::User',
    id: 'u1',
    properties: { username: 'ines', email_verified: true, enabled: true },
    parents: [
      { type: 'FerrisKey::Role', id: 'r1' },
      { type: 'FerrisKey::Organization', id: 'o1' },
    ],
  })
})
