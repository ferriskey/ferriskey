export const RELOAD_COOLDOWN_MS = 60_000

const PRELOAD_ERROR = 'vite:preloadError'
const RELOADED_AT_KEY = 'ferriskey-chunk-reloaded-at'

type SessionStore = Pick<Storage, 'getItem' | 'setItem'>

interface ChunkRecovery {
  events: Pick<EventTarget, 'addEventListener'>
  storage: () => SessionStore
  now: () => number
  reload: () => void
}

export function recoverFromMissingChunks({ events, storage, now, reload }: ChunkRecovery): void {
  events.addEventListener(PRELOAD_ERROR, (failure) => {
    if (!claimReload(storage, now())) return

    failure.preventDefault()
    reload()
  })
}

function claimReload(storage: () => SessionStore, at: number): boolean {
  try {
    const store = storage()
    const reloadedAt = Number(store.getItem(RELOADED_AT_KEY))
    if (reloadedAt > 0 && at - reloadedAt < RELOAD_COOLDOWN_MS) return false

    store.setItem(RELOADED_AT_KEY, String(at))
    return true
  } catch {
    return false
  }
}
