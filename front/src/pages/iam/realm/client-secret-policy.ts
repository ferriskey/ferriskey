export const MIN_CLIENT_SECRET_LIFETIME_SECS = 1
export const MAX_CLIENT_SECRET_LIFETIME_SECS = 315_360_000
export const MIN_CLIENT_SECRET_GRACE_SECS = 0
export const MAX_CLIENT_SECRET_GRACE_SECS = 2_592_000

export type SecretPolicyIssue = 'lifetime_out_of_range' | 'grace_out_of_range'

export interface RealmSecretPolicyDraft {
  clientSecretLifetimeSecs: number | null
  clientSecretDefaultGraceSecs: number | null
}

export function validateRealmSecretLifetime(value: number | null): SecretPolicyIssue | undefined {
  if (value === null) return undefined
  if (
    !Number.isInteger(value) ||
    value < MIN_CLIENT_SECRET_LIFETIME_SECS ||
    value > MAX_CLIENT_SECRET_LIFETIME_SECS
  ) {
    return 'lifetime_out_of_range'
  }
  return undefined
}

export function validateRealmSecretDefaultGrace(
  value: number | null
): SecretPolicyIssue | undefined {
  if (value === null) return undefined
  if (
    !Number.isInteger(value) ||
    value < MIN_CLIENT_SECRET_GRACE_SECS ||
    value > MAX_CLIENT_SECRET_GRACE_SECS
  ) {
    return 'grace_out_of_range'
  }
  return undefined
}

export function secretPolicyDirty(
  draft: RealmSecretPolicyDraft,
  pristine: RealmSecretPolicyDraft
): boolean {
  return (
    draft.clientSecretLifetimeSecs !== pristine.clientSecretLifetimeSecs ||
    draft.clientSecretDefaultGraceSecs !== pristine.clientSecretDefaultGraceSecs
  )
}

export function secretPolicyBody(
  draft: RealmSecretPolicyDraft,
  pristine: RealmSecretPolicyDraft
): {
  client_secret_lifetime_secs?: number | null
  client_secret_default_grace_secs?: number | null
} {
  const body: {
    client_secret_lifetime_secs?: number | null
    client_secret_default_grace_secs?: number | null
  } = {}

  if (draft.clientSecretLifetimeSecs !== pristine.clientSecretLifetimeSecs) {
    body.client_secret_lifetime_secs = draft.clientSecretLifetimeSecs
  }
  if (draft.clientSecretDefaultGraceSecs !== pristine.clientSecretDefaultGraceSecs) {
    body.client_secret_default_grace_secs = draft.clientSecretDefaultGraceSecs
  }

  return body
}
