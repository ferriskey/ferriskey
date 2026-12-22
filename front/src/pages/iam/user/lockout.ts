import type { Schemas } from '@/api/api.client'

export type LockoutState =
  | { kind: 'unlocked' }
  | { kind: 'permanent'; lockedAt: string | null }
  | { kind: 'temporary'; lockedUntil: string }

export type LockoutFields = Pick<
  Schemas.User,
  'permanently_locked' | 'permanently_locked_at' | 'locked_until'
>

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
