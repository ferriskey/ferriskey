import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  EMPTY_TRUST_ANCHOR,
  certificateRulesBody,
  createTrustAnchorBody,
  expiryOf,
  trustAnchorDraft,
  trustAnchorIssues,
  updateTrustAnchorBody,
  type TrustAnchorDraft,
} from './trust-anchors.ts'

const PEM = '-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----'

const draft = (patch: Partial<TrustAnchorDraft> = {}): TrustAnchorDraft => ({
  ...EMPTY_TRUST_ANCHOR,
  name: 'corporate-root',
  certificatePem: PEM,
  ...patch,
})

test('a new trust anchor needs a name and one certificate', () => {
  assert.deepEqual(trustAnchorIssues(draft(), 'create'), {})
  assert.deepEqual(trustAnchorIssues(draft({ name: '  ' }), 'create'), { name: 'required' })
  assert.deepEqual(trustAnchorIssues(draft({ certificatePem: '' }), 'create'), {
    certificatePem: 'required',
  })
  assert.deepEqual(trustAnchorIssues(draft({ certificatePem: 'MIIB' }), 'create'), {
    certificatePem: 'not_a_certificate',
  })
  assert.deepEqual(trustAnchorIssues(draft({ certificatePem: `${PEM}\n${PEM}` }), 'create'), {
    certificatePem: 'not_a_certificate',
  })
  assert.deepEqual(trustAnchorIssues(draft({ certificatePem: `\n${PEM}\n` }), 'create'), {})
})

test('an edited trust anchor keeps its certificate', () => {
  assert.deepEqual(trustAnchorIssues(draft({ certificatePem: '' }), 'edit'), {})
  assert.deepEqual(trustAnchorIssues(draft({ name: '' }), 'edit'), { name: 'required' })
})

test('revocation sources are http urls without credentials', () => {
  for (const accepted of ['', 'http://crl.example/root.crl', 'https://ocsp.example:8080/']) {
    assert.deepEqual(trustAnchorIssues(draft({ crlUrl: accepted, ocspUrl: accepted }), 'create'), {})
  }
  for (const refused of ['crl.example', 'ftp://crl.example/root.crl', 'https://user:pw@crl.example']) {
    assert.deepEqual(trustAnchorIssues(draft({ crlUrl: refused }), 'create'), {
      crlUrl: 'not_a_url',
    })
    assert.deepEqual(trustAnchorIssues(draft({ ocspUrl: refused }), 'create'), {
      ocspUrl: 'not_a_url',
    })
  }
})

test('the bodies trim the text and send no empty url', () => {
  const filled = draft({
    name: ' corporate-root ',
    certificatePem: `\n${PEM}\n`,
    crlUrl: ' http://crl.example/root.crl ',
    acceptUnknownRevocationStatus: true,
  })

  assert.deepEqual(createTrustAnchorBody(filled), {
    name: 'corporate-root',
    certificate_pem: PEM,
    crl_url: 'http://crl.example/root.crl',
    ocsp_url: null,
    accept_unknown_revocation_status: true,
  })
  assert.deepEqual(updateTrustAnchorBody(filled), {
    name: 'corporate-root',
    crl_url: 'http://crl.example/root.crl',
    ocsp_url: null,
    accept_unknown_revocation_status: true,
  })
})

test('a stored trust anchor opens as a draft without its certificate', () => {
  assert.deepEqual(
    trustAnchorDraft({
      name: 'corporate-root',
      crl_url: 'http://crl.example/root.crl',
      ocsp_url: null,
      accept_unknown_revocation_status: true,
    }),
    {
      name: 'corporate-root',
      certificatePem: '',
      crlUrl: 'http://crl.example/root.crl',
      ocspUrl: '',
      acceptUnknownRevocationStatus: true,
    }
  )
})

test('a certificate is valid, about to expire, or expired', () => {
  const now = new Date('2026-12-10T00:00:00Z')

  assert.equal(expiryOf('2028-01-01T00:00:00Z', now), 'valid')
  assert.equal(expiryOf('2026-12-31T00:00:00Z', now), 'expiring')
  assert.equal(expiryOf('2026-12-09T23:59:59Z', now), 'expired')
})

test('only the certificate rules that changed are sent', () => {
  const stored = { requireCertificateAuthentication: true, requireBoundAccessTokens: true }

  assert.deepEqual(certificateRulesBody(stored, stored), {})
  assert.deepEqual(
    certificateRulesBody({ ...stored, requireCertificateAuthentication: false }, stored),
    { require_client_certificate_authentication: false }
  )
  assert.deepEqual(certificateRulesBody({ ...stored, requireBoundAccessTokens: false }, stored), {
    require_certificate_bound_access_tokens: false,
  })
  assert.deepEqual(
    certificateRulesBody(
      { requireCertificateAuthentication: false, requireBoundAccessTokens: false },
      stored
    ),
    {
      require_client_certificate_authentication: false,
      require_certificate_bound_access_tokens: false,
    }
  )
})
