import { useEffect, useState } from 'react'
import type { Schemas } from '@/api/api.client'

export type LockoutState =
  | { kind: 'unlocked' }
  | { kind: 'permanent'; lockedAt: string | null }
  | { kind: 'temporary'; lockedUntil: string }

export type LockoutFields = Pick<
  Schemas.User,
  'permanently_locked' | 'permanently_locked_at' | 'locked_until'
>

const MAX_TIMEOUT_MS = 2_147_483_647

export function getUserLockoutState(
  user: LockoutFields,
  nowMs: number = Date.now()
): LockoutState {
  if (user.permanently_locked) {
    return {
      kind: 'permanent',
      lockedAt: user.permanently_locked_at ?? null,
    }
  }
  if (user.locked_until) {
    const untilMs = new Date(user.locked_until).getTime()
    if (!Number.isNaN(untilMs) && untilMs > nowMs) {
      return {
        kind: 'temporary',
        lockedUntil: user.locked_until,
      }
    }
  }
  return { kind: 'unlocked' }
}

export function isUserLocked(user: LockoutFields, nowMs: number = Date.now()): boolean {
  return getUserLockoutState(user, nowMs).kind !== 'unlocked'
}

/**
 * Tracks a timestamp that ticks once when the earliest temporary lockout
 * among `users` expires so badges and unlock buttons clear without a manual reload.
 */
export function useLockoutNow(users: readonly (LockoutFields | null | undefined)[]): number {
  const [nowMs, setNowMs] = useState(() => Date.now())

  const earliestExpiryMs = users.reduce<number | null>((earliest, user) => {
    if (!user || user.permanently_locked || !user.locked_until) return earliest
    const untilMs = new Date(user.locked_until).getTime()
    if (Number.isNaN(untilMs) || untilMs <= nowMs) return earliest
    return earliest === null || untilMs < earliest ? untilMs : earliest
  }, null)

  useEffect(() => {
    if (earliestExpiryMs === null) return
    let id: number | undefined
    const schedule = () => {
      const remaining = earliestExpiryMs - Date.now()
      if (remaining <= 0) {
        setNowMs(Date.now())
        return
      }
      const delay = Math.min(Math.max(remaining + 50, 50), MAX_TIMEOUT_MS)
      id = window.setTimeout(() => {
        const now = Date.now()
        if (now >= earliestExpiryMs) {
          setNowMs(now)
        } else {
          schedule()
        }
      }, delay)
    }
    schedule()
    return () => {
      if (id !== undefined) window.clearTimeout(id)
    }
  }, [earliestExpiryMs])

  return nowMs
}
