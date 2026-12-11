import assert from 'node:assert/strict'
import { test } from 'node:test'
import { encodeRequestBody } from './request-body.ts'

test('an object is sent as json unless the endpoint takes a form', () => {
  assert.deepEqual(encodeRequestBody({ client_id: 'web' }, 'json'), {
    body: '{"client_id":"web"}',
    contentType: 'application/json',
  })
})

test('an endpoint that takes a form gets its object as url-encoded fields', () => {
  const encoded = encodeRequestBody(
    { client_id: 'web', scope: 'openid profile', resource: undefined, state: null, max_age: 0 },
    'form-url'
  )

  assert.ok(encoded.body instanceof URLSearchParams)
  assert.equal(encoded.body.toString(), 'client_id=web&scope=openid+profile&max_age=0')
  assert.equal(encoded.contentType, null)
})

test('a field with several values is repeated in the form', () => {
  const encoded = encodeRequestBody({ resource: ['https://a.example', 'https://b.example'] }, 'form-url')

  assert.ok(encoded.body instanceof URLSearchParams)
  assert.deepEqual(encoded.body.getAll('resource'), ['https://a.example', 'https://b.example'])
})

test('a body that is already encoded is sent as it is', () => {
  const form = new URLSearchParams({ grant_type: 'refresh_token' })
  const blob = new Blob(['bundle'])

  assert.deepEqual(encodeRequestBody(form, 'json'), { body: form, contentType: null })
  assert.deepEqual(encodeRequestBody(blob, 'form-url'), { body: blob, contentType: null })
  assert.deepEqual(encodeRequestBody('raw', 'json'), { body: 'raw', contentType: null })
})
