import type { Schemas } from '@/api/api.client'

export type TrustAnchor = Schemas.TrustAnchorResponse
export type TrustAnchorField = 'name' | 'certificatePem' | 'crlUrl' | 'ocspUrl'
export type TrustAnchorIssue = 'required' | 'not_a_certificate' | 'not_a_url'
export type TrustAnchorMode = 'create' | 'edit'
export type CertificateExpiry = 'valid' | 'expiring' | 'expired'

export interface TrustAnchorDraft {
  name: string
  certificatePem: string
  crlUrl: string
  ocspUrl: string
  acceptUnknownRevocationStatus: boolean
}

export interface CertificateRulesDraft {
  requireCertificateAuthentication: boolean
  requireBoundAccessTokens: boolean
}

export const EMPTY_TRUST_ANCHOR: TrustAnchorDraft = {
  name: '',
  certificatePem: '',
  crlUrl: '',
  ocspUrl: '',
  acceptUnknownRevocationStatus: false,
}

export const NO_CERTIFICATE_RULES: CertificateRulesDraft = {
  requireCertificateAuthentication: false,
  requireBoundAccessTokens: false,
}

export const certificateRulesBody = (
  draft: CertificateRulesDraft,
  pristine: CertificateRulesDraft
): Pick<
  Schemas.UpdateRealmSettingValidator,
  'require_client_certificate_authentication' | 'require_certificate_bound_access_tokens'
> => ({
  ...(draft.requireCertificateAuthentication !== pristine.requireCertificateAuthentication
    ? { require_client_certificate_authentication: draft.requireCertificateAuthentication }
    : {}),
  ...(draft.requireBoundAccessTokens !== pristine.requireBoundAccessTokens
    ? { require_certificate_bound_access_tokens: draft.requireBoundAccessTokens }
    : {}),
})

const PEM_BLOCK = /^-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----$/
const EXPIRY_WARNING_DAYS = 30
const DAY_MS = 24 * 60 * 60 * 1000

const isRevocationUrl = (value: string) => {
  try {
    const url = new URL(value)
    return (
      (url.protocol === 'http:' || url.protocol === 'https:') &&
      url.username === '' &&
      url.password === ''
    )
  } catch {
    return false
  }
}

export const trustAnchorIssues = (
  draft: TrustAnchorDraft,
  mode: TrustAnchorMode
): Partial<Record<TrustAnchorField, TrustAnchorIssue>> => {
  const issues: Partial<Record<TrustAnchorField, TrustAnchorIssue>> = {}
  const pem = draft.certificatePem.trim()

  if (draft.name.trim() === '') issues.name = 'required'
  if (mode === 'create' && pem === '') issues.certificatePem = 'required'
  else if (mode === 'create' && !PEM_BLOCK.test(pem)) issues.certificatePem = 'not_a_certificate'

  for (const field of ['crlUrl', 'ocspUrl'] as const) {
    const value = draft[field].trim()
    if (value !== '' && !isRevocationUrl(value)) issues[field] = 'not_a_url'
  }

  return issues
}

const optionalUrl = (value: string) => value.trim() || null

export const updateTrustAnchorBody = (draft: TrustAnchorDraft) =>
  ({
    name: draft.name.trim(),
    crl_url: optionalUrl(draft.crlUrl),
    ocsp_url: optionalUrl(draft.ocspUrl),
    accept_unknown_revocation_status: draft.acceptUnknownRevocationStatus,
  }) satisfies Schemas.UpdateTrustAnchorValidator

export const createTrustAnchorBody = (
  draft: TrustAnchorDraft
): Schemas.CreateTrustAnchorValidator => ({
  ...updateTrustAnchorBody(draft),
  certificate_pem: draft.certificatePem.trim(),
})

export const trustAnchorDraft = (
  anchor: Pick<TrustAnchor, 'name' | 'crl_url' | 'ocsp_url' | 'accept_unknown_revocation_status'>
): TrustAnchorDraft => ({
  name: anchor.name,
  certificatePem: '',
  crlUrl: anchor.crl_url ?? '',
  ocspUrl: anchor.ocsp_url ?? '',
  acceptUnknownRevocationStatus: anchor.accept_unknown_revocation_status,
})

export const expiryOf = (notAfter: string, now: Date): CertificateExpiry => {
  const remaining = Date.parse(notAfter) - now.getTime()

  if (remaining <= 0) return 'expired'

  return remaining <= EXPIRY_WARNING_DAYS * DAY_MS ? 'expiring' : 'valid'
}
