import assert from 'node:assert/strict'
import { test } from 'node:test'
import { cedarIssueOf, parseCedarMessage } from './cedar-issue.ts'

test('reads the position and drops the policy identifier', () => {
  assert.deepEqual(parseCedarMessage('1:43: for policy `01a2ce3c`, unrecognized action `nope`'), {
    message: 'unrecognized action `nope`',
    line: 1,
    column: 43,
  })
})

test('keeps a message that has no position', () => {
  assert.deepEqual(parseCedarMessage('unable to link template'), {
    message: 'unable to link template',
  })
})

test('takes the first message of a refused save', () => {
  assert.deepEqual(cedarIssueOf([{ field: 'schema', message: '2:17: unexpected end of input' }]), {
    message: 'unexpected end of input',
    line: 2,
    column: 17,
  })
  assert.equal(cedarIssueOf(undefined), undefined)
})

test('names the policy that a schema breaks, without a position in the schema', () => {
  const errors = [{ field: 'role-lit', message: '1:43: unrecognized action `read`' }]
  assert.deepEqual(cedarIssueOf(errors, 'schema'), { message: 'role-lit: unrecognized action `read`' })
})
