import test from 'node:test'
import assert from 'node:assert/strict'

import { createRefreshController, refreshEndsSession } from './auth-refresh-controller.ts'

test('refresh controller coalesces concurrent requests', async () => {
  const controller = createRefreshController()
  let calls = 0

  const factory = async () => {
    calls += 1
    await new Promise((resolve) => setTimeout(resolve, 10))
    return 'ok'
  }

  const [first, second] = await Promise.all([
    controller.run('master', factory),
    controller.run('master', factory),
  ])

  assert.equal(first, 'ok')
  assert.equal(second, 'ok')
  assert.equal(calls, 1)
})

test('refresh controller blocks retries during backoff window', async () => {
  const controller = createRefreshController(() => 1_000)
  let calls = 0

  const factory = async () => {
    calls += 1
    throw new Error('refresh failed')
  }

  await assert.rejects(controller.run('master', factory), /refresh failed/)
  await assert.rejects(controller.run('master', factory), /refresh temporarily blocked/)
  assert.equal(calls, 1)
})

test('refresh controller retries after backoff expires', async () => {
  let now = 1_000
  const controller = createRefreshController(() => now)
  let calls = 0

  const factory = async () => {
    calls += 1
    if (calls === 1) {
      throw new Error('refresh failed')
    }

    return 'ok'
  }

  await assert.rejects(controller.run('master', factory), /refresh failed/)

  now = 20_000
  const result = await controller.run('master', factory)

  assert.equal(result, 'ok')
  assert.equal(calls, 2)
})

function failedRefresh(status: number, data?: unknown) {
  return Object.assign(new Error(`refresh failed: HTTP ${status}`), { status, data })
}

test('a refresh token refused with invalid_grant ends the session', () => {
  const error = failedRefresh(400, {
    error: 'invalid_grant',
    error_description: 'The token is invalid or expired.',
  })

  assert.equal(refreshEndsSession(error), true)
})

test('a server error during refresh keeps the session', () => {
  assert.equal(refreshEndsSession(failedRefresh(503)), false)
  assert.equal(refreshEndsSession(failedRefresh(500, { message: 'Internal Server Error' })), false)
})

test('a rate-limited refresh keeps the session', () => {
  assert.equal(refreshEndsSession(failedRefresh(429)), false)
})

test('a refresh that times out with 408 keeps the session', () => {
  assert.equal(refreshEndsSession(failedRefresh(408)), false)
})

test('a network failure during refresh keeps the session', () => {
  assert.equal(refreshEndsSession(new TypeError('Failed to fetch')), false)
})

test('a refresh skipped during the backoff window keeps the session', async () => {
  const controller = createRefreshController(() => 1_000)
  await assert.rejects(
    controller.run('master', async () => {
      throw failedRefresh(503)
    })
  )

  const blocked = await controller.run('master', async () => 'ok').catch((error: unknown) => error)

  assert.equal(refreshEndsSession(blocked), false)
})

test('a refresh refused with invalid_client ends the session', () => {
  const error = failedRefresh(401, {
    error: 'invalid_client',
    error_description: 'Client authentication failed.',
  })

  assert.equal(refreshEndsSession(error), true)
})

test('a refresh refused with a plain FerrisKey error ends the session', () => {
  const error = failedRefresh(404, {
    code: 'E_NOT_FOUND',
    status: 404,
    message: 'Realm not found',
  })

  assert.equal(refreshEndsSession(error), true)
})

test('a refresh answered with temporarily_unavailable keeps the session', () => {
  const error = failedRefresh(400, {
    error: 'temporarily_unavailable',
    error_description: 'The server is temporarily unable to handle the request.',
  })

  assert.equal(refreshEndsSession(error), false)
})
