import { z } from 'zod'
import { translate } from '@/lib/i18n'

const LONGEST_LIFETIME = 2147483647

const sessionLifetimeError = { error: () => translate('client:validation.session_lifetime_invalid') }

const sessionLifetime = z
  .number(sessionLifetimeError)
  .int(sessionLifetimeError)
  .min(1, sessionLifetimeError)
  .max(LONGEST_LIFETIME, sessionLifetimeError)
  .nullable()
  .optional()

export const updateClientSchema = z.object({
  clientId: z.string().min(1, { error: () => translate('client:validation.client_id_required') }),
  name: z.string().min(1, { error: () => translate('client:validation.name_required') }),
  enabled: z.boolean().optional(),
  directAccessGrantsEnabled: z.boolean().optional(),
  oauthDeviceCodeGrantEnabled: z.boolean().optional(),
  tokenExchangeEnabled: z.boolean().optional(),
  requirePkce: z.boolean().optional(),
  requirePushedAuthorizationRequests: z.boolean().optional(),
  accessTokenLifetime: z.number().nullable().optional(),
  refreshTokenLifetime: z.number().nullable().optional(),
  idTokenLifetime: z.number().nullable().optional(),
  temporaryTokenLifetime: z.number().nullable().optional(),
  ssoSessionIdleTimeout: sessionLifetime,
  ssoSessionMaxLifespan: sessionLifetime,
  offlineSessionIdleTimeout: sessionLifetime,
  offlineSessionMaxLifespan: sessionLifetime,
  backchannelLogoutUri: z
    .string()
    .refine((value) => value.trim() === '' || /^https?:\/\//i.test(value.trim()), {
      error: () => translate('client:validation.backchannel_logout_uri_invalid'),
    })
    .optional(),
  backchannelLogoutSessionRequired: z.boolean().optional(),
})

export type UpdateClientSchema = z.infer<typeof updateClientSchema>

const SESSION_LIFETIMES = [
  'ssoSessionIdleTimeout',
  'ssoSessionMaxLifespan',
  'offlineSessionIdleTimeout',
  'offlineSessionMaxLifespan',
] as const

export type SessionLifetimeErrors = Partial<Record<(typeof SESSION_LIFETIMES)[number], string>>

export const sessionLifetimeErrors = (error: z.ZodError): SessionLifetimeErrors =>
  Object.fromEntries(
    SESSION_LIFETIMES.map((key) => [
      key,
      error.issues.find((issue) => issue.path[0] === key)?.message,
    ])
  )
