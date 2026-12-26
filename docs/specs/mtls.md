# Mutual TLS client authentication and certificate-bound tokens

Epic #2137. One sub-issue is one branch and one pull request, stacked in the order of the table below.

## Goal

A client authenticates with an X.509 certificate instead of a secret, and its access tokens only work with that certificate (RFC 8705).

## Context

FerrisKey reads no client certificate today. `TokenEndpointAuthMethod` has five variants, none for certificates, and `JwtClaim` has no `cnf` claim. The request comes from a deployment that replaces a Keycloak whose clients authenticate with the X509 client authenticator (subject DN, optional regular expression) and that sits behind a TLS-terminating proxy.

## Glossary

- **Client certificate**: the end-entity certificate a client presented during the TLS handshake.
- **Trusted proxy**: a network peer allowed to tell FerrisKey which client certificate it saw.
- **Certificate method**: `tls_client_auth` or `self_signed_tls_client_auth`.
- **Trust anchor**: a CA certificate a realm trusts to issue client certificates.
- **Thumbprint**: base64url, unpadded, of the SHA-256 of the DER certificate (`x5t#S256`).
- **Bound token**: an access or refresh token that carries a thumbprint.

## Invariants

- A certificate is read from a header only on the port of `SERVER_CLIENT_CERT_PORT`, and only when the TCP peer is a trusted proxy. [type: a listener stamps its requests with its `CertificateSource`, and a request without the stamp reads no header; and test]
- Naming the certificate header without trusted proxies, or without its port, stops the process at startup. [type: clap group + check]
- With no certificate setting, no header and no TLS peer certificate is ever read. [test]
- A header that appears twice is ignored. [test]
- The TLS certificate of a trusted proxy is never taken for the certificate of a client. [test]
- A client registered with a certificate method never authenticates with a secret or an assertion, and the reverse. [test]
- A trust anchor of one realm never validates a certificate for another realm. [authentication lists the anchors by the `RealmId` of the client's realm; `get` and `delete` take the realm with the id; `create` and `update` take an anchor that carries its realm; and test]
- Certificate methods cannot be saved on a client while certificate handling is off. [test]
- A bound token is refused where FerrisKey consumes it unless the request carries the certificate of its thumbprint. [test]
- A subject pattern matches the whole distinguished name. [type: anchored at construction]

## Out of scope

- Signing in a person with a certificate or a smart card.
- TLS between FerrisKey and PostgreSQL, LDAP or outbound HTTP targets.
- DPoP (#2104). `cnf` is modelled so `jkt` fits.
- A header that carries the intermediate certificates. A realm registers the CA that issues its client certificates.
- The whole FAPI 2.0 profile (#2105) and other signing algorithms (#2102).

## Design

### Where the certificate comes from

`ServerArgs` gains `client_certificate: Option<ClientCertificateArgs>` (`SERVER_CLIENT_CERT_HEADER`, `SERVER_CLIENT_CERT_TRUSTED_PROXIES` and, since #2190, `SERVER_CLIENT_CERT_PORT`) and `mtls_public_url: Option<String>` (`SERVER_MTLS_PUBLIC_URL`). #2134 adds `SERVER_TLS_CLIENT_AUTH` and `SERVER_MTLS_PORT`.

Certificate handling is on when the header is named, or when the listener itself requests certificates (#2134). `ServerArgs::client_certificates_enabled()` is the single answer.

The extractor `PresentedCertificate(Option<ClientCertificate>)` lives in `ferriskey-api-core`. Each listener stamps its requests with a `CertificateSource` (#2190). On the port of `SERVER_CLIENT_CERT_PORT` the source is the header: it is read when the peer is a trusted proxy, once, in the RFC 9440 form (`:base64:`) or as percent-encoded PEM. On every other port the source is the handshake: the TLS peer certificate when the listener requested one (#2134), and the header is never read. An unreadable value is no certificate.

`SERVER_MTLS_PUBLIC_URL` needs `SERVER_PUBLIC_URL`: without it the issuer follows the `Host` header and would differ on the mTLS host.

### Types

- `ferriskey-domain::certificate`: `ClientCertificate`, `CertificateThumbprint`, later `DistinguishedName`, `SubjectAlternativeNames`, `CertificatePublicKey`. No I/O and no X.509 parser: the domain only reads a distinguished name written as text (RFC 4514) and matches a subject pattern.
- `ferriskey-security::certificate`: `parse_client_certificate(der) -> Result<ClientCertificate, CertificateError>` on `x509-parser`, thumbprint on `aws-lc-rs`.
- `ClientCredential` is unchanged. The certificate travels beside it in `ClientPresentation`, because a secret or assertion client can still ask for bound tokens.

### Ports

- `ClientCertificateVerifier` (core, `client_assertion::ports`), implemented by the type that already implements `ClientAssertionVerifier`, so services keep one generic parameter: `fn verify_certificate(&self, client: &Client, certificate: &ClientCertificate) -> impl Future<Output = Result<ClientProof, CoreError>> + Send`.
- `TrustAnchorRepository` (#2129): list, get, create, update (#2130, the name and the revocation sources) and delete, each for one `RealmId`. `create` takes the number of anchors a realm may hold, 50, and counts under a lock on the realm. An expired certificate is refused at creation, and so is one that cannot sign the certificates of clients: its key usage excludes signing certificates, or its RSA key has fewer than 2048 bits or more than 8192, or its key is an RSASSA-PSS one, which `rustls-webpki` cannot verify with. Trust anchors travel with a realm export. An import reads the thumbprint, the subject and the validity period from the certificate, not from the bundle, and refuses a certificate that could not be registered as a trust anchor or a revocation address that is not valid. It checks neither the number of anchors nor their expiry: only a caller who may create realms can import one.
- `CertificateTrustValidator` (#2129): `fn validate(&self, certificate: &ClientCertificate, anchors: &[TrustAnchor], at: DateTime<Utc>) -> impl Future<Output = Result<(), CertificateTrustError>> + Send`. Adapter on `rustls-webpki`, client-auth key usage required only when the certificate lists key usages. #2130 adds CRL and OCSP inside the adapter; the port does not change.

All ports are generic parameters. No `dyn`, no `async-trait`.

### Client settings

| Field | Lot | Stored as |
|---|---|---|
| `token_endpoint_auth_method`: `self_signed_tls_client_auth` | #2128 | existing column |
| `token_endpoint_auth_method`: `tls_client_auth` | #2129 | existing column |
| `certificate_subject`: `{ kind, value }`, kind one of `subject_dn`, `san_dns`, `san_uri`, `san_ip`, `san_email`. Dynamic registration takes the RFC 8705 names (`tls_client_auth_subject_dn`, …), exactly one | #2129 | `certificate_subject_kind`, `certificate_subject_value` |
| `certificate_subject` of kind `subject_dn_pattern` (FerrisKey extension) | #2131 | same two columns |
| `tls_client_certificate_bound_access_tokens` | #2132 | boolean column |

### Decisions

1. Chain validation happens in FerrisKey against the realm's trust anchors. The proxy forwards without validating. A shared proxy cannot hold the CA of every tenant.
2. A subject DN is compared structurally, in RFC 4514 order, as RFC 8705 and Keycloak's exact mode do. Its values are read from UTF8String, PrintableString, IA5String, NumericString, BMPString, UniversalString and TeletexString (as Latin-1); a value of another type is kept as its encoding, written `#` and hexadecimal, and matches nothing. An email subject is compared exactly before the `@` and without case after it. A pattern is matched against the RFC 4514 string and against the same string with `, ` separators, which is what Keycloak's regular expressions were written for. The named attributes compare without case and with one space for several, except `emailAddress`, compared like an email subject; an attribute of another type compares exactly. A letter never equals one it only looks like: `K` (Kelvin sign) is not `k`. A stored pattern is compiled when its client is read from the store, and serves until that client is read again. The subject is compared once the chain is trusted. The order of the attributes counts, and an authority may change it when it signs: `openssl ca` writes a subject in the order of its policy, so a request for `/O=Acme/CN=svc` signed under a policy that lists `commonName` first is issued as `O=Acme,CN=svc`. Register the subject of the issued certificate, not the one of the request.
3. A self-signed certificate matches a registered JWK by `x5c[0]`, or by public key when the JWK has no `x5c`. The handshake proved possession of that key. Behind a proxy this holds only when the proxy overwrites `SERVER_CLIENT_CERT_HEADER` on every request it forwards to `SERVER_CLIENT_CERT_PORT`: the header is trusted by the port it arrives on and by the address of the proxy, so a value sent by a client and passed on to that port would be taken for a certificate the proxy saw. The validity period of a self-signed certificate is not read (RFC 8705 §2.2): the registered key is what is trusted, and it is withdrawn by removing it from the keys of the client. A confidential client keeps the secret generated when it was created whatever its method: the secret is refused while the method is a certificate one, and serves again once the method is a secret one. The console shows such a secret as refused, so that it can be rotated. An empty `client_secret` counts as none (RFC 6749 §2.3.1).
4. Introspection returns `cnf` and stays `active`. The caller is the resource server with its own certificate (RFC 8705 §3.2). This departs from the acceptance line first written in #2132.
5. The thumbprint is recorded on every refresh token of a bound-token client, and enforced for public clients only. A refresh token that carries one stays bound after its client stops binding tokens. One that carries none is refused once its public client binds them: whoever holds it could bind it to their own certificate, so its user signs in once more. A protocol mapper cannot write `cnf`, and a client metadata document that asks for bound tokens is refused. A confidential client rotates its certificate and keeps its refresh tokens; it authenticates on every refresh. An exchanged token takes the binding of the client that asked for it, never the one of the subject token. A refresh token row keeps the binding of the token it held before its last rotation: replaying that token is judged against its own binding, so one used before binding was turned on still revokes its family.
6. Realm rules (#2133) apply to confidential OpenID Connect clients. A browser client cannot present a certificate, and the console is one; a SAML client never reaches the token endpoint. A rule is checked when a client is registered, dynamically or from its metadata document, each time that document is read again, with the bound tokens an administrator turned on since, on every grant of the token endpoint, on a pushed authorization request, when a device flow starts, when a client is created for the method the request names, and on an update only for the setting the update changes, compared with the stored value: an administrator can still create a client and configure it afterwards, rename or disable a client that breaks a rule, replace its keys, and bring it into line one setting at a time. A client created without a method gets no token until it is in line. Turning a rule on refuses nothing by itself: the clients that break it stop getting tokens. Introspection reads the first rule only: its caller asks for no token, so whether its own tokens are bound does not matter there. Revocation reads neither (#2193): a client that no longer meets a rule can still withdraw the tokens it holds. These endpoints read the rules with the realm, which each instance keeps for `CONFIG_CACHE_TTL_SECONDS` (5 seconds by default): a change applies at once on the instance that saved it and after that delay on the others, like every realm setting read there. The method, the subject and the bound tokens of a client are kept for the same time, so changing them is seen late by the other instances too. Set it to `0` when a change has to apply everywhere at once. A realm read without its settings has no known rules, and the request fails.
7. Certificate methods are refused at the HTTP boundary while certificate handling is off (`check_certificate_method`): whether a certificate can arrive is a property of the deployment, not of the realm. Dynamic registration is told by the handler whether certificates are handled and refuses such metadata itself, after the rate limits and the check that the realm registers clients, so a closed registration still answers 404. A client imported with such a method fails closed.
8. Revocation is set per trust anchor: `crl_url`, `ocsp_url`, and whether an unreadable status is accepted. The responder is asked first and the CRL answers when it does not. A CRL is fetched again once it is an hour old or past its `nextUpdate`; one that cannot be refreshed is used until it expires. A CRL is kept per issuer and address, once for all the realms that use it; the cache holds at most 256 of them and 128 MiB, an estimate of the memory the parsed lists take. When it is full, expired lists leave first, then the realm that uses the most lets go of a list: the most lists when there are too many, the most memory when they weigh too much. A realm uses a list from the moment it reads it until it lets go of it, and a list leaves with the last realm that uses it. The one just fetched can be the one that leaves: it still answers the request and, until it is due, the ones that overlap it, and is fetched again the next time, even within 30 seconds of a failed refresh. A CRL is not used more than five minutes before its `thisUpdate`. A fetched CRL takes the place of the one in use only when it answers for the certificate and is not older; an older one counts as a failed refresh. An OCSP answer is kept until its `nextUpdate`, an hour at most, per responder, and is not asked for again while it is in force. An answer without `nextUpdate` is accepted while its `thisUpdate` is at most an hour old; it is kept five minutes, and never past that hour. No answer is accepted ten days after its `thisUpdate`, the longest one lives under the CA/Browser Forum requirements. One accepted within the five minutes of clock skew after its `nextUpdate` is kept a minute. A request carries a nonce: an answer with another one is not used, and one without any is, because most responders sign their answers in advance. So an old answer can be replayed over plain `http` until its `nextUpdate`, ten days at most, and an old CRL after a restart until its own, which only its authority chooses: publish them over `https` to rule it out. A fetch is given up after 10 seconds, name resolution and body included, and what a source returned is judged at the time it arrived. The certificate has to be still valid once its status is known. A source that fails is left alone for 30 seconds from the failure: a CRL address for its issuer, a responder that does not answer for every certificate, an answer that cannot be used or that reports an unknown status for its certificate. Requests that need the same CRL or the same answer share one fetch, and a CRL still in force is used while another request refreshes it. An unreadable status that a trust anchor accepts is logged with the anchor and its sources; a logged address carries no query string. When several trust anchors in force issued the certificate, each one that checks revocation has to accept it, and up to four are checked at the same time. When none of them checks revocation, the expired ones that issued it still do: an authority renewed with its key and registered without a source does not end revocation. Removing the expired anchor does. Both sources may be plain `http`, as certificate authorities usually publish them: a CRL and an OCSP answer are signed, and the signature is checked against the anchor. `REVOCATION_ALLOW_PRIVATE_ENDPOINTS` lets both sources live on an internal network; link-local addresses and the ones where a cloud serves instance metadata stay refused. The signature of a CRL is checked when it is fetched, away from the async runtime, and again on every request only for a CRL that covers part of the certificates.
9. Acceptance lines are `spec_<issue>_<n>_*` tests: in `api/tests/mtls_*_test.rs` when the line is observed over HTTP, beside the code they cover otherwise (`git grep 'fn spec_21'` lists them). No new cucumber binary: the CI script special-cases `harness = false` binaries by name.
10. When FerrisKey terminates TLS itself (#2134), the handshake accepts any certificate whose key the client proves it holds, as a proxy that forwards without validating would: trust is still decided per realm. The port chooses where the certificate is read, not the peer (#2190). The port of `SERVER_CLIENT_CERT_PORT` reads the header and never a handshake certificate, which there is the proxy's, and it never asks for one. Every other port reads the handshake and never the header, even from a peer inside the trusted range: a route that reaches `SERVER_PORT` cannot hand the API a certificate header. `SERVER_MTLS_PORT` opens a second listener that asks for the certificate; `SERVER_PORT` then never does. `SERVER_CLIENT_CERT_HEADER` turns certificate handling on, and so does `SERVER_TLS_CLIENT_AUTH` set to `request` or `required`; its default, `none`, does not.

## Acceptance

### #2127

1. With no setting, both metadata documents have no `mtls_endpoint_aliases`.
2. With the header, the proxies, `SERVER_PUBLIC_URL` and `SERVER_MTLS_PUBLIC_URL` set, both documents list the token, revocation, introspection, device authorization and pushed authorization endpoints under the mTLS host, the OpenID document also `userinfo_endpoint`, and the other endpoints do not move.
3. `SERVER_CLIENT_CERT_HEADER` without `SERVER_CLIENT_CERT_TRUSTED_PROXIES` is refused at startup. So is `SERVER_MTLS_PUBLIC_URL` without `SERVER_PUBLIC_URL`, or while certificate handling is off (neither the header nor, since #2134, `SERVER_TLS_CLIENT_AUTH`). So is a `SERVER_MTLS_PUBLIC_URL` that is not an `https` origin.
4. A certificate in the header is read when the peer is in a trusted network, in both encodings, on the port of `SERVER_CLIENT_CERT_PORT` since #2190. An RFC 9440 byte sequence is read with or without its `=` padding.
5. The same header from another peer, a repeated header, an empty value and an unparsable value give no certificate.

### #2128

1. A `self_signed_tls_client_auth` client gets a token when its certificate matches a key of its `jwks`.
2. Another certificate, or none, gets `invalid_client`.
3. The same client presenting a secret or an assertion gets `invalid_client`.
4. Saving the method needs `jwks` or `jwks_uri`, and is refused while certificate handling is off.
5. Metadata lists the method only while certificate handling is on.
6. Introspection, revocation, PAR and device authorization accept the same proof.

### #2129

1. A `tls_client_auth` client gets a token when its certificate chains to a trust anchor of its realm and its subject equals the registered value, for a DN and for each SAN kind.
2. A certificate that chains to an anchor of another realm only is refused.
3. An expired certificate, a wrong subject and an unknown issuer are refused.
4. Saving the method needs exactly one subject field.
5. Trust anchors are listed, created and deleted through the API of their realm, by a caller allowed to manage the realm.

### #2130

1. A certificate listed in the CRL of its trust anchor is refused.
2. A certificate an OCSP responder reports revoked is refused.
3. When the status cannot be read the certificate is refused, unless the trust anchor allows it.
4. A CRL above the size limit, or served from a forbidden address, is not read.

### #2131

1. A client with a pattern is accepted when the pattern matches the whole DN.
2. `CN=app` as a pattern does not accept `CN=app-2`.
3. An invalid pattern is refused when the client is saved. A pattern cannot be set through dynamic registration.

### #2132

1. A client with `tls_client_certificate_bound_access_tokens` gets an access token whose `cnf.x5t#S256` is the thumbprint of its certificate, for every grant.
2. The same client without a certificate gets `invalid_request`.
3. Introspection returns `cnf`.
4. A bound token is refused at userinfo, at the admin API and as the subject or actor of a token exchange, without the certificate or with another one.
5. A bound refresh token of a public client is refused with another certificate.
6. Metadata announces `tls_client_certificate_bound_access_tokens` while certificate handling is on.

### #2133

1. With the first rule on, creating a confidential client that names a secret or assertion method, changing a client to one, or registering one is refused, and a client with such a method is refused at the token endpoint with `unauthorized_client`.
2. With the second rule on, turning bound tokens off or registering a client without them is refused, and a confidential client without bound tokens is refused at the token endpoint.
3. Public clients are not affected.
4. A client that breaks a rule is refused with `unauthorized_client` on a pushed authorization request and when it starts a device flow. Introspection refuses it for the first rule and answers for the second. Revocation answers in both cases (#2193).

### #2134

1. With `SERVER_TLS_CLIENT_AUTH=request` a client that presents a certificate over TLS authenticates with it, and one that presents none still connects.
2. With `required` a connection without a certificate fails the handshake.
3. With `SERVER_MTLS_PORT` only that port asks for a certificate.
4. `SERVER_TLS_CLIENT_AUTH` without `SERVER_TLS_CERT` is refused at startup.

### #2135

1. The client page offers the two methods, the subject and the bound-token switch, and saves them.
2. The realm settings list, add and delete trust anchors and hold the two rules.
3. While certificate handling is off the options are disabled and say why.

### #2136

1. Default values render the same manifests as before.
2. With the values set, the Deployment carries `SERVER_CLIENT_CERT_HEADER` and `SERVER_CLIENT_CERT_TRUSTED_PROXIES`, plus `SERVER_PUBLIC_URL` and `SERVER_MTLS_PUBLIC_URL` once the mTLS host is named, and the Ingress and HTTPRoute carry the second host.
3. With the mTLS host named, the HTTPRoute of the public host removes the certificate header (since #2190, whenever the header is set), and the chart refuses to render the Ingress of the mTLS host without `ingress.mtls.tls`.

### #2190

1. `SERVER_CLIENT_CERT_HEADER` without `SERVER_CLIENT_CERT_PORT` is refused at startup. So is a port equal to `SERVER_PORT` or to `SERVER_MTLS_PORT`.
2. A certificate header is read on the port of `SERVER_CLIENT_CERT_PORT` only. The same header from the same trusted proxy through `SERVER_PORT` gives no certificate, and a certificate client gets `invalid_client` there.
3. On a port that reads the handshake, a peer inside the trusted range is read through its handshake certificate and never through its header.
4. The header port is a listener of its own, with or without TLS, and never asks for a certificate in the handshake.
5. With the header set, the Deployment carries `SERVER_CLIENT_CERT_PORT`, the Service exposes a second port, the Ingress and the HTTPRoute of the mTLS host reach it, and the ones of the public host reach `api.server.port`. The chart refuses a header whose port is missing, is not a port number, or equals `api.server.port`. Without the header the manifests do not change.

## Risks

- #2042 is open: the OIDC handlers build `iss` from the `Host` header and ignore `SERVER_PUBLIC_URL`. Until it is fixed, the proxy must send the public host as `Host` on the mTLS virtual host, or a token issued there names the mTLS host as its issuer. `SERVER_MTLS_PUBLIC_URL` already requires `SERVER_PUBLIC_URL`, so nothing has to change in a deployment once #2042 lands. Owner: #2042.

## Simulation

Not needed for #2127 to #2129, #2131 to #2136: no concurrency, timing or retry. #2130 caches CRLs and OCSP answers: its tests pass the instant to `validate`, so no test sleeps.

## Workstreams

| Order | Issue | Branch | Status |
|---|---|---|---|
| 1 | #2127 | `feat/2127-mtls-client-certificate-header` | PR #2138 |
| 2 | #2128 | `feat/2128-mtls-self-signed-client-auth` | PR #2139 |
| 3 | #2129 | `feat/2129-mtls-pki-client-auth` | PR #2140 |
| 4 | #2130 | `feat/2130-mtls-revocation` | PR #2141 |
| 5 | #2131 | `feat/2131-mtls-subject-dn-pattern` | PR #2143 |
| 6 | #2132 | `feat/2132-mtls-certificate-bound-tokens` | PR #2144 |
| 7 | #2133 | `feat/2133-mtls-realm-rules` | PR #2145 |
| 8 | #2134 | `feat/2134-mtls-direct-tls` | PR #2146 |
| 9 | #2135 | `feat/2135-mtls-console` | PR #2147 |
| 10 | #2136 | `feat/2136-mtls-helm-chart` | PR #2148 |

Convergence points, written by the integrator only: `Cargo.toml` files, `mod.rs` and `lib.rs` registrations, `core/migrations/`, `core/src/application/mod.rs`, `api/tests/common/mod.rs`, the router. Regenerated, never hand-merged: `Cargo.lock`, `core/src/entity/` (`sea-orm-cli generate entity -o src/entity --expanded-format`, from a fresh database), `front/src/api/api.client.ts`.

## Verify (exit)

```
cargo fmt --all -- --check
cargo clippy --all --all-targets --exclude ferriskey-client -- -D warnings
cargo check --all-targets
cargo test --workspace --exclude ferriskey-client --lib
DATABASE_NAME=<scratch> cargo test -p ferriskey-api --test <mtls suite> -- --include-ignored
```

Amended: 2026-12-10 acceptance #2127-2 no longer promises a fixed issuer, which depends on #2042.
Amended: 2026-12-10 the admin API takes `certificate_subject` as a kind and a value; the RFC 8705 field names stay on dynamic registration.
Amended: 2026-12-10 #2130 refreshes a CRL when it is read and too old, not from a background task.
Amended: 2026-12-10 after review: a trust anchor outside its own validity period issues nothing; a fetched CRL older than the one in use never replaces it and at most 256 CRLs are kept; an OCSP answer without `nextUpdate` is accepted for an hour after its `thisUpdate`.
Amended: 2026-12-10 realm rules are checked on an update only for the setting the update changes (decision 6).
Amended: 2026-12-11 after review: revocation evidence is judged when it arrives and a fetch has 10 seconds in all (decision 8); a refresh token is bound in the statement that stores or rotates it; a realm rule reaches the other instances after `CONFIG_CACHE_TTL_SECONDS` (decision 6).
Amended: 2026-12-11 after the second review: the subject is compared once the chain is trusted (decision 2); the validity period of a self-signed certificate is not read and a certificate client keeps its secret (decision 3); a realm rule is checked at creation for the method the request names, on an update against the stored value, and never for a SAML client (decision 6); adding, changing or removing a trust anchor records a security event; the HTTPRoute of the public host removes the certificate header and the Ingress of the mTLS host needs its TLS section (#2136-3).
Amended: 2026-12-11 after the third reading of CodeRabbit: a refresh token row keeps the binding of the token it held before its last rotation (decision 5); the mTLS host is an `https` origin and an RFC 9440 byte sequence is read without its padding (#2127-3, #2127-4); a stored subject pattern is compiled when its client is read and again to match (decision 2). Dynamic registration answers a closed realm and its rate limits before it judges certificate metadata (decision 7).
Amended: 2026-12-21 #2190: the certificate header is read on `SERVER_CLIENT_CERT_PORT` only, and the port, not the peer, chooses between the header and the handshake (decisions 3 and 10, #2127-4, #2136-3).
Amended: 2026-12-24 #2195 gives the CRL cache a byte budget and shares it between realms (decision 8), limits a realm to 50 trust anchors (replacing one without interruption takes a free place, since the new one is registered before the old one is deleted), refuses an expired one, and checks the 2048 characters of a revocation address in the domain too.
Amended: 2026-12-25 #2196: names compare by attribute type and a pattern is compiled once (decision 2); an OCSP request carries a nonce, an answer lives ten days at most, an expired anchor checks revocation until its renewal does, and cloud metadata addresses are never contacted (decision 8); a trust anchor has to be able to sign certificates.
Amended: 2026-12-25 #2196, second part: an update of a trust anchor writes only the settings it names, so two updates at the same time do not undo each other, and `null` removes a revocation address; the query string of an address is shown only to a caller who can manage the realm and never written to a security event; changing a realm rule records a security event; an event that cannot be stored is logged and does not fail a change already saved; an import reads a trust anchor from its certificate.
Amended: 2026-12-25 #2196, third part: a public client that binds its tokens refuses a refresh token issued before (decision 5); a client metadata document answers to the realm rules, and rules that cannot be read refuse the request (decision 6); the console shows the secret a certificate client keeps, and an empty secret counts as none (decision 3).
