const DEFAULT_REFRESH_BACKOFF_MS = 15_000

type RefreshControllerState<T> = {
  blockedUntil: number
  inFlight: Promise<T> | null
}

function getState<T>(
  states: Map<string, RefreshControllerState<T>>,
  key: string
) {
  let state = states.get(key)

  if (!state) {
    state = {
      blockedUntil: 0,
      inFlight: null,
    }
    states.set(key, state)
  }

  return state
}

export function createRefreshController(
  now: () => number = () => Date.now(),
  backoffMs: number = DEFAULT_REFRESH_BACKOFF_MS
) {
  const states = new Map<string, RefreshControllerState<unknown>>()

  return {
    async run<T>(key: string, factory: () => Promise<T>) {
      const state = getState(states, key)

      if (state.inFlight) {
        return state.inFlight as Promise<T>
      }

      if (state.blockedUntil > now()) {
        throw new Error('refresh temporarily blocked')
      }

      const promise = factory()
        .then((result) => {
          state.blockedUntil = 0
          return result
        })
        .catch((error) => {
          state.blockedUntil = now() + backoffMs
          throw error
        })
        .finally(() => {
          state.inFlight = null
        })

      state.inFlight = promise as Promise<unknown>

      return promise
    },
    reset(key: string) {
      states.delete(key)
    },
  }
}

export const authRefreshController = createRefreshController()

/**
 * Whether a failed refresh means the session is over. Only an `invalid_grant`
 * answer (RFC 6749 §5.2) says the refresh token itself was refused. A server
 * error, a rate limit or a network failure says nothing about the token, so
 * the session is kept and the refresh is tried again after the backoff.
 */
export function refreshEndsSession(error: unknown): boolean {
  if (typeof error !== 'object' || error === null || !('data' in error)) return false
  const { data } = error
  return (
    typeof data === 'object' && data !== null && 'error' in data && data.error === 'invalid_grant'
  )
}
