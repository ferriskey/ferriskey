import type { Schemas } from '@/api/api.client'

export type SigningAlgorithm = Schemas.SigningAlgorithm

export const DEFAULT_SIGNING_ALGORITHM: SigningAlgorithm = 'RS256'

/** SAML documents are signed with this one, whatever the realm signs its tokens with. */
export const SAML_ALGORITHM: SigningAlgorithm = 'RS256'

export const SIGNING_ALGORITHMS: SigningAlgorithm[] = ['RS256', 'PS256', 'ES256', 'EdDSA']

export const signingAlgorithmOf = (stored?: string | null): SigningAlgorithm =>
  SIGNING_ALGORITHMS.find((algorithm) => algorithm === stored) ?? DEFAULT_SIGNING_ALGORITHM
