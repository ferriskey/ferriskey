import test from 'node:test'
import assert from 'node:assert/strict'

import { RELOAD_COOLDOWN_MS, recoverFromMissingChunks } from './chunk-recovery.ts'

type SessionStore = Pick<Storage, 'getItem' | 'setItem'>

function memoryStore(): SessionStore {
  const entries = new Map<string, string>()

  return {
    getItem: (key) => entries.get(key) ?? null,
    setItem: (key, value) => {
      entries.set(key, value)
    },
  }
}

function page(storage: () => SessionStore) {
  const events = new EventTarget()
  const clock = { at: 1_000_000 }
  const reloads = { count: 0 }

  recoverFromMissingChunks({
    events,
    storage,
    now: () => clock.at,
    reload: () => {
      reloads.count += 1
    },
  })

  const failToLoadAChunk = () => {
    const failure = new Event('vite:preloadError', { cancelable: true })
    events.dispatchEvent(failure)
    return failure
  }

  return { clock, reloads, failToLoadAChunk }
}

test('a chunk that fails to load reloads the page and silences the error', () => {
  const store = memoryStore()
  const { reloads, failToLoadAChunk } = page(() => store)

  const failure = failToLoadAChunk()

  assert.equal(reloads.count, 1)
  assert.equal(failure.defaultPrevented, true)
})

test('a chunk that still fails right after the reload is left to the error boundary', () => {
  const store = memoryStore()
  const { clock, reloads, failToLoadAChunk } = page(() => store)
  failToLoadAChunk()

  clock.at += RELOAD_COOLDOWN_MS - 1
  const failure = failToLoadAChunk()

  assert.equal(reloads.count, 1)
  assert.equal(failure.defaultPrevented, false)
})

test('a chunk that fails long after the last reload reloads the page again', () => {
  const store = memoryStore()
  const { clock, reloads, failToLoadAChunk } = page(() => store)
  failToLoadAChunk()

  clock.at += RELOAD_COOLDOWN_MS
  const failure = failToLoadAChunk()

  assert.equal(reloads.count, 2)
  assert.equal(failure.defaultPrevented, true)
})

test('a reload is remembered across page loads of the same tab', () => {
  const store = memoryStore()
  page(() => store).failToLoadAChunk()

  const reloaded = page(() => store)
  const failure = reloaded.failToLoadAChunk()

  assert.equal(reloaded.reloads.count, 0)
  assert.equal(failure.defaultPrevented, false)
})

test('without session storage the failure is left to the error boundary', () => {
  const { reloads, failToLoadAChunk } = page(() => {
    throw new Error('storage is blocked')
  })

  const failure = failToLoadAChunk()

  assert.equal(reloads.count, 0)
  assert.equal(failure.defaultPrevented, false)
})
