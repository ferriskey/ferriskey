<p align="center">
  <img src="./front/public/logo_ferriskey.png" alt="FerrisKey logo" width="100" />
</p>

<p align="center">
  <a href="https://github.com/ferriskey/ferriskey/actions">
    <img alt="CI" src="https://img.shields.io/github/actions/workflow/status/ferriskey/ferriskey/docker.yaml?label=CI&logo=github" />
  </a>
  <a href="https://github.com/ferriskey/ferriskey/releases">
    <img alt="Release" src="https://img.shields.io/github/v/release/ferriskey/ferriskey?display_name=tag&logo=semantic-release" />
  </a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/ferriskey/ferriskey">
    <img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/ferriskey/ferriskey/badge" />
  </a>
  <a href="https://www.bestpractices.dev/projects/11019">
    <img alt="OpenSSF Best Practices" src="https://www.bestpractices.dev/projects/11019/badge" />
  </a>
  <a href="https://landscape.cncf.io/?item=provisioning--security-compliance--ferriskey">
    <img alt="CNCF Landscape" src="https://img.shields.io/badge/CNCF%20Landscape-5699C6" />
  </a>
  <a href="https://opensource.org/licenses/Apache-2.0">
    <img alt="License" src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" />
  </a>
  <a href="https://github.com/ferriskey/ferriskey/stargazers">
    <img alt="Stars" src="https://img.shields.io/github/stars/ferriskey/ferriskey?logo=github" />
  </a>
  <a href="https://github.com/sponsors/ferriskey">
    <img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-❤-ff69b4?logo=github-sponsors" />
  </a>
</p>

<a id="sponsors"></a>
<p align="center"><sub>Sponsors</sub></p>
<p align="center">
  <a href="https://cloud-iam.com">
    <img src="./docs/logos/cloud-iam.svg" alt="Cloud-IAM" height="40">
  </a>
  &nbsp;&nbsp;&nbsp;
  <a href="https://france-nuage.fr">
    <img src="./docs/logos/france-nuage.png" alt="France Nuage" height="40">
  </a>
  &nbsp;&nbsp;&nbsp;
  <a href="https://www.gilded.ch/">
    <img src="./docs/logos/gilded_health.svg" alt="Gilded Health" height="40">
  </a>
  &nbsp;&nbsp;&nbsp;
  <a href="https://www.nudibranches.tech/">
    <img src="./docs/logos/nudibranches.png" alt="Nudibranches" height="40">
  </a>
</p>

---

# FerrisKey

FerrisKey is an identity and access management (IAM) server written in Rust, with an admin console. It is meant as an open-source alternative to the heavier IAM servers.

## Description

FerrisKey implements OpenID Connect and OAuth 2.0 for your applications and services. The users, roles, clients and credentials of each tenant live in a separate realm.

- **Clients and service accounts**: fine-grained role mapping.
- **Multi-factor authentication** (Trident): TOTP, WebAuthn, magic links and recovery codes, enforced through required actions.
- **Security events** (SeaWatch): a log you can query and export from the console.
- **Webhooks**: notifications on user, client and realm lifecycle events.
- **Operations**: Prometheus metrics on `/metrics`, and a Helm chart published as an OCI artifact.

The architecture is hexagonal (ports and adapters): the domain logic does not depend on the database or the HTTP layer, which implement the ports it defines.

The full documentation is at [docs.ferriskey.rs](https://docs.ferriskey.rs/en/discover/what-is-ferriskey).

## Getting started

### Prerequisites

- [Docker](https://docs.docker.com/engine/install/) with Compose v2
- Git

### Installation

```bash
git clone https://github.com/ferriskey/ferriskey.git
```

```bash
cd ferriskey
```

```bash
docker compose --profile registry up -d
```

This starts PostgreSQL, applies the migrations, then runs the published images of the API and the console.

To run FerrisKey on Kubernetes, see the [chart documentation](./charts/ferriskey/README.md). To build it from source, see [CONTRIBUTING.md](./CONTRIBUTING.md#development-setup).

### Usage

Open the console at <http://localhost:5555> and sign in with `admin` / `admin`. The API listens on <http://localhost:3333>.

To stop the stack and delete its data:

```bash
docker compose --profile registry down -v
```

### Configuration

The API reads its settings from environment variables. The [configuration guide](https://docs.ferriskey.rs/en/discover/guides/configuration) describes them and gives their defaults.

**Change the password of `admin` in the console before exposing an instance.** `ADMIN_PASSWORD` only applies when the account is created, on the first start: setting it later changes nothing.

## Community

- Questions and ideas: [Discussions](https://github.com/ferriskey/ferriskey/discussions) and [Discord](https://discord.gg/WVV5rq8ANb)
- Plans: [public roadmap](https://ferriskey.rs/roadmap) and [ROADMAP.md](./ROADMAP.md)
- Users: [ADOPTERS.md](./ADOPTERS.md), where you can add your organization
- Conduct: [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md)
- Governance: [GOVERNANCE.md](./GOVERNANCE.md), including the [open source commitments](./GOVERNANCE.md#sponsors-and-open-source-commitments), and the [CNCF General Technical Review](./docs/cncf/general-technical-review.md)

## Security

Report vulnerabilities privately, as described in [SECURITY.md](./SECURITY.md), never in a public issue.

## Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md).

## License

Apache-2.0: see [LICENSE](./LICENSE).
