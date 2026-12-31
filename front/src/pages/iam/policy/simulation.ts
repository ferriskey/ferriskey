import type { Schemas } from '@/api/api.client'

export type JsonObject = Record<string, unknown>

/** Reads a JSON object. An empty text is an empty object, anything else is `undefined`. */
export function parseJsonObject(text: string): JsonObject | undefined {
  if (text.trim() === '') return {}
  try {
    const value: unknown = JSON.parse(text)
    return typeof value === 'object' && value !== null && !Array.isArray(value)
      ? (value as JsonObject)
      : undefined
  } catch {
    return undefined
  }
}

/**
 * Describes a user the way the server does when an application asks. A simulation looks nobody up.
 * Groups and user attributes are left out: no endpoint lists the groups of a user, and a
 * simulation takes no attributes.
 */
export function simulatedUser(
  user: Pick<Schemas.User, 'id' | 'username' | 'email' | 'email_verified' | 'enabled'>,
  roleIds: readonly string[],
  organizationIds: readonly string[]
): Schemas.SimulatedEntity {
  return {
    type: 'FerrisKey::User',
    id: user.id,
    properties: {
      username: user.username,
      email_verified: user.email_verified,
      enabled: user.enabled,
      ...(user.email ? { email: user.email } : {}),
    },
    parents: [
      ...roleIds.map((id) => ({ type: 'FerrisKey::Role', id })),
      ...organizationIds.map((id) => ({ type: 'FerrisKey::Organization', id })),
    ],
  }
}
