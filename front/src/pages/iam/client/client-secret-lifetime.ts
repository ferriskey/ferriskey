export const MIN_CUSTOM_SECRET_LIFETIME_SECS = 1
export const MAX_CUSTOM_SECRET_LIFETIME_SECS = 315_360_000
export const DEFAULT_CUSTOM_SECRET_LIFETIME_SECS = 7_776_000

export type SecretLifetimeMode = 'inherit' | 'never' | 'custom'
export type SecretLifetimeIssue = 'custom_out_of_range'
export type RotateGraceChoice = 'realm_default' | `${number}`

export interface SecretLifetimeDraft {
  mode: SecretLifetimeMode
  customSecs: number | null
}

export function pristineSecretLifetime(
  stored: number | null | undefined
): SecretLifetimeDraft {
  if (stored === null || stored === undefined) {
    return { mode: 'inherit', customSecs: DEFAULT_CUSTOM_SECRET_LIFETIME_SECS }
  }
  if (stored === 0) {
    return { mode: 'never', customSecs: DEFAULT_CUSTOM_SECRET_LIFETIME_SECS }
  }
  return { mode: 'custom', customSecs: stored }
}

export function secretLifetimeValue(draft: SecretLifetimeDraft): number | null {
  switch (draft.mode) {
    case 'inherit':
      return null
    case 'never':
      return 0
    case 'custom':
      return draft.customSecs
  }
}

export function secretLifetimeIssue(
  draft: SecretLifetimeDraft
): SecretLifetimeIssue | undefined {
  if (draft.mode !== 'custom') return undefined
  const value = draft.customSecs
  if (
    value === null ||
    !Number.isInteger(value) ||
    value < MIN_CUSTOM_SECRET_LIFETIME_SECS ||
    value > MAX_CUSTOM_SECRET_LIFETIME_SECS
  ) {
    return 'custom_out_of_range'
  }
  return undefined
}

export function secretLifetimeDirty(
  draft: SecretLifetimeDraft,
  stored: number | null | undefined
): boolean {
  return secretLifetimeValue(draft) !== (stored ?? null)
}

export function isSecretExpiredAt(
  expiresAt: string | null | undefined,
  nowMs: number
): boolean {
  if (!expiresAt) return false
  const parsed = Date.parse(expiresAt)
  return !Number.isNaN(parsed) && parsed <= nowMs
}

export const DEFAULT_ROTATE_GRACE_CHOICE: RotateGraceChoice = 'realm_default'

export function defaultRotateGraceChoice(): RotateGraceChoice {
  return DEFAULT_ROTATE_GRACE_CHOICE
}

export function rotateRequestBody(choice: RotateGraceChoice): { grace_period_secs?: number } {
  if (choice === 'realm_default') return {}
  return { grace_period_secs: Number(choice) }
}

export type DurationUnit = 'seconds' | 'minutes' | 'hours' | 'days'

export function formatDurationParts(seconds: number): { value: number; unit: DurationUnit } {
  if (seconds >= 86_400 && seconds % 86_400 === 0) {
    return { value: seconds / 86_400, unit: 'days' }
  }
  if (seconds >= 3_600 && seconds % 3_600 === 0) {
    return { value: seconds / 3_600, unit: 'hours' }
  }
  if (seconds >= 60 && seconds % 60 === 0) {
    return { value: seconds / 60, unit: 'minutes' }
  }
  return { value: seconds, unit: 'seconds' }
}
