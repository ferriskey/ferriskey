import type { Schemas } from '@/api/api.client'
import { CONSOLE_CLIENT_ID } from '../../authentication/ui/login-providers-helpers.ts'

export type ConfidentialAuthMethod = Exclude<Schemas.TokenEndpointAuthMethod, 'none'>
export type KeySource = 'jwks_uri' | 'jwks'
export type CertificateSubjectKind = Schemas.CertificateSubject['kind']
export type AuthenticationIssue = 'keys_uri_required' | 'keys_invalid_json' | 'subject_required'

export const CERTIFICATE_AUTH_METHODS: readonly ConfidentialAuthMethod[] = [
  'tls_client_auth',
  'self_signed_tls_client_auth',
]

export const CONFIDENTIAL_AUTH_METHODS: readonly ConfidentialAuthMethod[] = [
  'client_secret_basic',
  'client_secret_post',
  'client_secret_jwt',
  'private_key_jwt',
  ...CERTIFICATE_AUTH_METHODS,
]

export const CERTIFICATE_SUBJECT_KINDS: readonly CertificateSubjectKind[] = [
  'subject_dn',
  'subject_dn_pattern',
  'san_dns',
  'san_uri',
  'san_ip',
  'san_email',
]

export interface ClientAuthenticationDraft {
  method: ConfidentialAuthMethod
  keySource: KeySource
  jwksUri: string
  jwks: string
  subjectKind: CertificateSubjectKind
  subjectValue: string
  boundAccessTokens: boolean
}

export type AuthenticatedClient = Pick<
  Schemas.Client,
  | 'id'
  | 'client_id'
  | 'public_client'
  | 'token_endpoint_auth_method'
  | 'jwks'
  | 'jwks_uri'
  | 'certificate_subject'
  | 'tls_client_certificate_bound_access_tokens'
>

export const isConsoleClient = (client: Pick<Schemas.Client, 'client_id'>) =>
  client.client_id === CONSOLE_CLIENT_ID

export const requiresCertificate = (method: Schemas.TokenEndpointAuthMethod) =>
  CERTIFICATE_AUTH_METHODS.some((candidate) => candidate === method)

export const needsKeys = (method: Schemas.TokenEndpointAuthMethod) =>
  method === 'private_key_jwt' || method === 'self_signed_tls_client_auth'

export const needsSubject = (method: Schemas.TokenEndpointAuthMethod) =>
  method === 'tls_client_auth'

export const usesSecret = (method: Schemas.TokenEndpointAuthMethod) =>
  method !== 'private_key_jwt' && !requiresCertificate(method)

export const authenticationKey = (client: AuthenticatedClient) =>
  JSON.stringify([
    client.id,
    client.token_endpoint_auth_method,
    client.jwks ?? null,
    client.jwks_uri ?? null,
    client.certificate_subject ?? null,
    client.tls_client_certificate_bound_access_tokens,
  ])

export const pristineDraft = (client: AuthenticatedClient): ClientAuthenticationDraft => ({
  method:
    client.token_endpoint_auth_method === 'none'
      ? 'client_secret_basic'
      : client.token_endpoint_auth_method,
  keySource: client.jwks ? 'jwks' : 'jwks_uri',
  jwksUri: client.jwks_uri ?? '',
  jwks: client.jwks ? JSON.stringify(client.jwks, null, 2) : '',
  subjectKind: client.certificate_subject?.kind ?? 'subject_dn',
  subjectValue: client.certificate_subject?.value ?? '',
  boundAccessTokens: client.tls_client_certificate_bound_access_tokens,
})

export const parseKeySet = (raw: string): Schemas.ClientJwks | undefined => {
  try {
    const parsed: unknown = JSON.parse(raw)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Schemas.ClientJwks)
      : undefined
  } catch {
    return undefined
  }
}

const inlineKeys = (draft: ClientAuthenticationDraft) =>
  needsKeys(draft.method) && draft.keySource === 'jwks'

export const authenticationIssue = (
  draft: ClientAuthenticationDraft,
  confidential: boolean
): AuthenticationIssue | undefined => {
  if (!confidential) return undefined

  if (needsSubject(draft.method) && draft.subjectValue.trim() === '') return 'subject_required'
  if (inlineKeys(draft) && !parseKeySet(draft.jwks)) return 'keys_invalid_json'
  if (needsKeys(draft.method) && !inlineKeys(draft) && draft.jwksUri.trim() === '') {
    return 'keys_uri_required'
  }

  return undefined
}

const keysDirty = (draft: ClientAuthenticationDraft, pristine: ClientAuthenticationDraft) =>
  draft.keySource !== pristine.keySource ||
  (inlineKeys(draft) ? draft.jwks !== pristine.jwks : draft.jwksUri !== pristine.jwksUri)

const subjectDirty = (draft: ClientAuthenticationDraft, pristine: ClientAuthenticationDraft) =>
  draft.subjectKind !== pristine.subjectKind || draft.subjectValue !== pristine.subjectValue

export const authenticationDirty = (
  draft: ClientAuthenticationDraft,
  pristine: ClientAuthenticationDraft
) =>
  draft.method !== pristine.method ||
  (needsKeys(draft.method) && keysDirty(draft, pristine)) ||
  (needsSubject(draft.method) && subjectDirty(draft, pristine))

export const bindingDirty = (
  draft: ClientAuthenticationDraft,
  pristine: ClientAuthenticationDraft
) => draft.boundAccessTokens !== pristine.boundAccessTokens

const ESCAPES_AT_THE_END = /\\*$/

const withoutOuterSpaces = (value: string) => {
  const trimmed = value.trim()
  const removedAtTheEnd = value.trimStart().slice(trimmed.length)
  const escapes = ESCAPES_AT_THE_END.exec(trimmed)?.[0].length ?? 0

  return escapes % 2 === 1 ? trimmed + removedAtTheEnd.slice(0, 1) : trimmed
}

export const updateBody = (
  draft: ClientAuthenticationDraft,
  pristine: ClientAuthenticationDraft,
  confidential: boolean
): Schemas.UpdateClientValidator => {
  const body: Schemas.UpdateClientValidator = {}

  if (confidential && authenticationDirty(draft, pristine)) {
    const inline = inlineKeys(draft)

    if (draft.method !== pristine.method) body.token_endpoint_auth_method = draft.method
    body.jwks = inline ? (parseKeySet(draft.jwks) ?? null) : null
    body.jwks_uri = needsKeys(draft.method) && !inline ? draft.jwksUri.trim() : null
    body.certificate_subject = needsSubject(draft.method)
      ? ({ kind: draft.subjectKind, value: withoutOuterSpaces(draft.subjectValue) } as Schemas.CertificateSubject)
      : null
  }

  if (bindingDirty(draft, pristine)) {
    body.tls_client_certificate_bound_access_tokens = draft.boundAccessTokens
  }

  return body
}
