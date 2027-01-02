# Roadmap

The public roadmap is the [ferriskey roadmap project, per milestone](https://github.com/orgs/ferriskey/projects/1/views/7). ferriskey.rs/roadmap redirects there.

This file is the entry point from the repository. The current release is [v0.12.1](https://github.com/ferriskey/ferriskey/releases/tag/v0.12.1).

## Next steps

Planned by release:

- **v0.13**:
  - [mutual TLS client authentication and certificate-bound tokens](https://github.com/ferriskey/ferriskey/issues/2137)
  - [identity provider mappers: claims to roles, groups and attributes](https://github.com/ferriskey/ferriskey/issues/1963)
  - first part of [performance and operational hardening](https://github.com/ferriskey/ferriskey/issues/2046)
  - [external OIDC conformance check](https://github.com/ferriskey/ferriskey/issues/1940)
- **v0.14**:
  - [token signing beyond RS256](https://github.com/ferriskey/ferriskey/issues/2102)
  - login hardening: [per-IP throttling](https://github.com/ferriskey/ferriskey/issues/1597), [progressive account lockout](https://github.com/ferriskey/ferriskey/issues/2218) and [password login turned off per realm](https://github.com/ferriskey/ferriskey/issues/1964)
- **v0.15**:
  - [DPoP and FAPI 2.0 conformance](https://github.com/ferriskey/ferriskey/issues/2107)
  - [cross-domain identity chaining: ID-JAG issuance and the jwt-bearer grant](https://github.com/ferriskey/ferriskey/issues/2173)
- **v0.16**: [signing keys held in OpenBao, Vault or an HSM](https://github.com/ferriskey/ferriskey/issues/2112)
- **v0.17**: [security events exported to a SIEM](https://github.com/ferriskey/ferriskey/issues/2253)

Not yet scheduled:

- [Checking a policy change before it is applied](https://github.com/ferriskey/ferriskey/issues/2118)
- [Post-quantum signatures](https://github.com/ferriskey/ferriskey/issues/2124)
- [Pooled realms: host many tenants as realms on one instance](https://github.com/ferriskey/ferriskey/issues/1610)
- the rest of [performance and operational hardening](https://github.com/ferriskey/ferriskey/issues/2046)

Completed since v0.9.0: [smart account chooser and session-aware login](https://github.com/ferriskey/ferriskey/issues/671), [server-side pagination, sorting and filtering on every listing](https://github.com/ferriskey/ferriskey/issues/1531), [GDPR compliance and user self-service](https://github.com/ferriskey/ferriskey/issues/992) and the [OAuth 2.0 Device Authorization Grant (RFC 8628)](https://github.com/ferriskey/ferriskey/issues/1020).

Every roadmap item that has started has an issue labelled [`epic`](https://github.com/ferriskey/ferriskey/issues?q=is%3Aissue+label%3Aepic).

## Agent and workload identity

AI agents and workloads get the same care as human users. Work on this track carries the [`track:agents`](https://github.com/ferriskey/ferriskey/issues?q=is%3Aissue+label%3Atrack%3Aagents) label.

Available today:

- a realm can be the authorization server of an MCP server, with Client ID Metadata Documents and dynamic client registration ([#1611](https://github.com/ferriskey/ferriskey/pull/1611))
- token exchange (RFC 8693) with delegation and the `act` claim ([#1050](https://github.com/ferriskey/ferriskey/issues/1050), [#1058](https://github.com/ferriskey/ferriskey/issues/1058))
- AuthZEN evaluation on Cedar, with built-in `Agent`, `McpServer` and `Tool` entities
- `private_key_jwt` client authentication

In progress:

- [mutual TLS and certificate-bound tokens](https://github.com/ferriskey/ferriskey/issues/2137), SPIFFE IDs included (v0.13)
- [DPoP](https://github.com/ferriskey/ferriskey/issues/2104) (v0.15)
- [cross-domain identity chaining](https://github.com/ferriskey/ferriskey/issues/2173) (v0.15)
- [role names in Cedar policies](https://github.com/ferriskey/ferriskey/issues/2175)

Under discussion: transaction tokens, workload federation (JWT-SVID and Kubernetes service account tokens as client credentials), CIBA for human approval, and Rich Authorization Requests (RFC 9396). Join the conversation in [the RFC discussion](https://github.com/ferriskey/ferriskey/discussions/2189).

## How the roadmap is maintained

- Each planned item is an issue in the [roadmap project](https://github.com/orgs/ferriskey/projects/1), with a milestone for the release it targets.
- The maintainers review the milestones at each minor release and update this file.
- Items are added or reprioritized through [GitHub Discussions](https://github.com/ferriskey/ferriskey/discussions), following the RFC process described in [GOVERNANCE.md](./GOVERNANCE.md).

## CNCF

FerrisKey applied to the CNCF Sandbox on 2026-11-01 ([cncf/sandbox#547](https://github.com/cncf/sandbox/issues/547)); the follow-up is tracked in [#1623](https://github.com/ferriskey/ferriskey/issues/1623). The answers to the Day 0 General Technical Review live in [docs/cncf/general-technical-review.md](./docs/cncf/general-technical-review.md) and are updated at each minor release.
