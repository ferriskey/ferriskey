import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  CERTIFICATE_AUTH_METHODS,
  CERTIFICATE_SUBJECT_KINDS,
  CONFIDENTIAL_AUTH_METHODS,
  authenticationDirty,
  authenticationIssue,
  authenticationKey,
  isConsoleClient,
  needsKeys,
  needsSubject,
  pristineDraft,
  requiresCertificate,
  updateBody,
  usesSecret,
  type AuthenticatedClient,
  type ClientAuthenticationDraft,
} from './client-authentication.ts'

const KEY_SET = { keys: [{ kty: 'EC', crv: 'P-256', x: 'x', y: 'y' }] }

const client = (overrides: Partial<AuthenticatedClient> = {}): AuthenticatedClient => ({
  id: 'c1',
  client_id: 'billing',
  public_client: false,
  token_endpoint_auth_method: 'client_secret_basic',
  jwks: null,
  jwks_uri: null,
  certificate_subject: null,
  tls_client_certificate_bound_access_tokens: false,
  ...overrides,
})

const draftOf = (
  source: AuthenticatedClient,
  patch: Partial<ClientAuthenticationDraft> = {}
): ClientAuthenticationDraft => ({ ...pristineDraft(source), ...patch })

test('the two certificate methods are offered after the four others', () => {
  assert.deepEqual(CERTIFICATE_AUTH_METHODS, ['tls_client_auth', 'self_signed_tls_client_auth'])
  assert.deepEqual(CONFIDENTIAL_AUTH_METHODS, [
    'client_secret_basic',
    'client_secret_post',
    'client_secret_jwt',
    'private_key_jwt',
    'tls_client_auth',
    'self_signed_tls_client_auth',
  ])
  assert.deepEqual(CERTIFICATE_SUBJECT_KINDS, [
    'subject_dn',
    'subject_dn_pattern',
    'san_dns',
    'san_uri',
    'san_ip',
    'san_email',
  ])
})

test('each method says what it needs', () => {
  assert.equal(requiresCertificate('tls_client_auth'), true)
  assert.equal(requiresCertificate('self_signed_tls_client_auth'), true)
  assert.equal(requiresCertificate('private_key_jwt'), false)

  assert.equal(needsKeys('private_key_jwt'), true)
  assert.equal(needsKeys('self_signed_tls_client_auth'), true)
  assert.equal(needsKeys('tls_client_auth'), false)

  assert.equal(needsSubject('tls_client_auth'), true)
  assert.equal(needsSubject('self_signed_tls_client_auth'), false)

  assert.equal(usesSecret('client_secret_basic'), true)
  assert.equal(usesSecret('client_secret_jwt'), true)
  assert.equal(usesSecret('private_key_jwt'), false)
  assert.equal(usesSecret('tls_client_auth'), false)
  assert.equal(usesSecret('self_signed_tls_client_auth'), false)
})

test('the draft is read from the client', () => {
  const stored = client({
    token_endpoint_auth_method: 'tls_client_auth',
    certificate_subject: { kind: 'san_dns', value: 'billing.internal' },
    tls_client_certificate_bound_access_tokens: true,
  })

  assert.deepEqual(pristineDraft(stored), {
    method: 'tls_client_auth',
    keySource: 'jwks_uri',
    jwksUri: '',
    jwks: '',
    subjectKind: 'san_dns',
    subjectValue: 'billing.internal',
    boundAccessTokens: true,
  })
  assert.equal(pristineDraft(client()).subjectKind, 'subject_dn')
  assert.equal(pristineDraft(client({ jwks: KEY_SET })).keySource, 'jwks')
  assert.equal(
    pristineDraft(client({ public_client: true, token_endpoint_auth_method: 'none' })).method,
    'client_secret_basic'
  )
})

test('the key changes with every stored authentication setting', () => {
  const base = authenticationKey(client())

  for (const changed of [
    client({ token_endpoint_auth_method: 'tls_client_auth' }),
    client({ jwks_uri: 'https://app.example/jwks.json' }),
    client({ jwks: KEY_SET }),
    client({ certificate_subject: { kind: 'subject_dn', value: 'CN=billing' } }),
    client({ tls_client_certificate_bound_access_tokens: true }),
  ]) {
    assert.notEqual(authenticationKey(changed), base)
  }
})

test('a certificate from a realm authority needs a subject', () => {
  const stored = client()

  assert.equal(
    authenticationIssue(draftOf(stored, { method: 'tls_client_auth' }), true),
    'subject_required'
  )
  assert.equal(
    authenticationIssue(draftOf(stored, { method: 'tls_client_auth', subjectValue: '  ' }), true),
    'subject_required'
  )
  assert.equal(
    authenticationIssue(
      draftOf(stored, { method: 'tls_client_auth', subjectValue: 'CN=billing,O=Acme' }),
      true
    ),
    undefined
  )
})

test('a self-signed certificate needs the keys of the client', () => {
  const stored = client()
  const selfSigned = { method: 'self_signed_tls_client_auth' } as const

  assert.equal(authenticationIssue(draftOf(stored, selfSigned), true), 'keys_uri_required')
  assert.equal(
    authenticationIssue(draftOf(stored, { ...selfSigned, keySource: 'jwks', jwks: '[]' }), true),
    'keys_invalid_json'
  )
  assert.equal(
    authenticationIssue(
      draftOf(stored, { ...selfSigned, keySource: 'jwks', jwks: JSON.stringify(KEY_SET) }),
      true
    ),
    undefined
  )
  assert.equal(
    authenticationIssue(draftOf(stored, { method: 'private_key_jwt' }), true),
    'keys_uri_required'
  )
})

test('a public client has nothing to check', () => {
  const stored = client({ public_client: true, token_endpoint_auth_method: 'none' })

  assert.equal(authenticationIssue(draftOf(stored, { method: 'tls_client_auth' }), false), undefined)
})

test('only what the method uses makes the form dirty', () => {
  const stored = client()
  const pristine = pristineDraft(stored)

  assert.equal(authenticationDirty(pristine, pristine), false)
  assert.equal(authenticationDirty({ ...pristine, subjectValue: 'CN=ignored' }, pristine), false)
  assert.equal(authenticationDirty({ ...pristine, jwksUri: 'https://ignored' }, pristine), false)
  assert.equal(authenticationDirty({ ...pristine, method: 'tls_client_auth' }, pristine), true)

  const certificate = pristineDraft(
    client({
      token_endpoint_auth_method: 'tls_client_auth',
      certificate_subject: { kind: 'subject_dn', value: 'CN=billing' },
    })
  )
  assert.equal(authenticationDirty({ ...certificate, subjectValue: 'CN=other' }, certificate), true)
  assert.equal(authenticationDirty({ ...certificate, subjectKind: 'san_dns' }, certificate), true)
})

test('saving a certificate method sends the subject and clears the keys', () => {
  const stored = client({ jwks_uri: 'https://app.example/jwks.json' })
  const draft = draftOf(stored, {
    method: 'tls_client_auth',
    subjectKind: 'subject_dn_pattern',
    subjectValue: ' CN=billing-.*,O=Acme ',
  })

  assert.deepEqual(updateBody(draft, pristineDraft(stored), true), {
    token_endpoint_auth_method: 'tls_client_auth',
    jwks: null,
    jwks_uri: null,
    certificate_subject: { kind: 'subject_dn_pattern', value: 'CN=billing-.*,O=Acme' },
  })
})

test('an escaped space at the end of the subject is sent with it', () => {
  const stored = client()
  const sent = (subjectValue: string) =>
    updateBody(
      draftOf(stored, { method: 'tls_client_auth', subjectKind: 'subject_dn', subjectValue }),
      pristineDraft(stored),
      true
    ).certificate_subject?.value

  assert.equal(sent('CN=billing\\ '), 'CN=billing\\ ')
  assert.equal(sent('  CN=billing\\  \n'), 'CN=billing\\ ')
  assert.equal(sent('CN=billing\\\\ '), 'CN=billing\\\\')
  assert.equal(sent(' CN=billing '), 'CN=billing')
})

test('saving a self-signed method sends the keys and clears the subject', () => {
  const stored = client({
    token_endpoint_auth_method: 'tls_client_auth',
    certificate_subject: { kind: 'subject_dn', value: 'CN=billing' },
  })
  const inline = draftOf(stored, {
    method: 'self_signed_tls_client_auth',
    keySource: 'jwks',
    jwks: JSON.stringify(KEY_SET),
  })
  const remote = draftOf(stored, {
    method: 'self_signed_tls_client_auth',
    keySource: 'jwks_uri',
    jwksUri: ' https://app.example/jwks.json ',
  })

  assert.deepEqual(updateBody(inline, pristineDraft(stored), true), {
    token_endpoint_auth_method: 'self_signed_tls_client_auth',
    jwks: KEY_SET,
    jwks_uri: null,
    certificate_subject: null,
  })
  assert.deepEqual(updateBody(remote, pristineDraft(stored), true), {
    token_endpoint_auth_method: 'self_signed_tls_client_auth',
    jwks: null,
    jwks_uri: 'https://app.example/jwks.json',
    certificate_subject: null,
  })
})

test('the bound-token switch is saved on its own', () => {
  const stored = client()
  const pristine = pristineDraft(stored)

  assert.deepEqual(updateBody({ ...pristine, boundAccessTokens: true }, pristine, true), {
    tls_client_certificate_bound_access_tokens: true,
  })
  assert.deepEqual(updateBody(pristine, pristine, true), {})
})

test('a public client only ever saves the bound-token switch', () => {
  const stored = client({ public_client: true, token_endpoint_auth_method: 'none' })
  const pristine = pristineDraft(stored)
  const draft = { ...pristine, method: 'tls_client_auth' as const, boundAccessTokens: true }

  assert.deepEqual(updateBody(draft, pristine, false), {
    tls_client_certificate_bound_access_tokens: true,
  })
})

test('replacing the keys of a client leaves its method unnamed', () => {
  const stored = client({
    token_endpoint_auth_method: 'private_key_jwt',
    jwks_uri: 'https://app.example/jwks.json',
  })
  const draft = draftOf(stored, { jwksUri: 'https://app.example/rotated.json' })

  assert.deepEqual(updateBody(draft, pristineDraft(stored), true), {
    jwks: null,
    jwks_uri: 'https://app.example/rotated.json',
    certificate_subject: null,
  })
})

test('changing the subject of a certificate client leaves its method unnamed', () => {
  const stored = client({
    token_endpoint_auth_method: 'tls_client_auth',
    certificate_subject: { kind: 'subject_dn', value: 'CN=billing' },
  })
  const draft = draftOf(stored, { subjectValue: 'CN=payroll' })

  assert.deepEqual(updateBody(draft, pristineDraft(stored), true), {
    jwks: null,
    jwks_uri: null,
    certificate_subject: { kind: 'subject_dn', value: 'CN=payroll' },
  })
})

test('the client the console signs in through is told apart from the others', () => {
  assert.equal(isConsoleClient(client({ client_id: 'security-admin-console' })), true)
  assert.equal(isConsoleClient(client()), false)
})
