# Contributing to FerrisKey

Bug reports and feature requests go to the [issue tracker](https://github.com/ferriskey/ferriskey/issues), questions to [Discussions](https://github.com/ferriskey/ferriskey/discussions) or [Discord](https://discord.gg/WVV5rq8ANb). Report a vulnerability as described in [SECURITY.md](./SECURITY.md), never in a public issue.

Issues labelled [`good first issue`](https://github.com/ferriskey/ferriskey/labels/good%20first%20issue) are a good place to start. Everyone taking part follows the [Code of Conduct](./CODE_OF_CONDUCT.md); [GOVERNANCE.md](./GOVERNANCE.md) says how decisions are made.

## Development setup

To run FerrisKey without changing it, see [README.md](./README.md#getting-started).

Install these two by hand:

- [mise](https://mise.jdx.dev/installing-mise.html), [activated in your shell](https://mise.jdx.dev/getting-started.html): it installs every other tool at the version pinned in [mise.toml](./mise.toml)
- [Docker](https://docs.docker.com/engine/install/) with Compose v2: it runs PostgreSQL and some of the git hooks

Then, from your clone:

```bash
mise trust
```

```bash
mise install
```

```bash
just setup
```

`just setup` installs the console dependencies and the git hooks. With mise activated, it also runs each time you enter the repository. After a pull made from inside it, run `just setup` again or leave and come back.

### Running the local stack

Start PostgreSQL, and accept when asked to run the migrations:

```bash
just dev-setup
```

Run the API on <http://localhost:3333>, restarted on every change:

```bash
just dev
```

In another terminal, run the console on <http://localhost:5555>, with hot reload:

```bash
just dev-web
```

It works when you can sign in to the console with `admin` / `admin`.

The recipes create `api/.env` from [api/env.example](./api/env.example) and `front/.env` from [front/.env.example](./front/.env.example) when they are missing. The [configuration guide](https://docs.ferriskey.rs/en/discover/guides/configuration) describes the settings of the API.

After pulling new migrations, apply them with `just migrate`. It uses `DATABASE_URL` when it is set, and the values of `api/.env` otherwise. `just db-down` deletes the local database. `just --list` shows the other recipes, such as `just dev-test`, which builds and runs the whole stack in containers.

### Tool versions

CI installs its tools from [mise.toml](./mise.toml) too, so a check that passes locally runs the same versions there. After changing a version, run `mise lock` and commit `mise.lock` with it.

The Dockerfile and `tools/pnpm` pin Rust, Node.js, sqlx-cli and pnpm for the images. The `tool-versions` hook fails when they differ from `mise.toml`.

## Running the tests

New behaviour comes with tests, and a fix with a regression test.

Run the Rust and console tests that need no database:

```bash
just test
```

### Rust

Run the tests of one crate:

```bash
cargo test -p ferriskey-domain
```

The tests that need PostgreSQL are marked `#[ignore]`: **a green `just test` or `cargo test` has not run them.** With the database of `just dev-setup` running, run one file of them:

```bash
cargo test -p ferriskey-api --test <file> -- --include-ignored
```

The tests of `api` read `DATABASE_HOST`, `DATABASE_PORT`, `DATABASE_NAME`, `DATABASE_USER` and `DATABASE_PASSWORD`, which default to the local stack. Those of `core` read `DATABASE_URL`. The `oidc_bdd` suite passes without running anything unless `FERRISKEY_BDD=1` is set.

To run every Rust test, as CI does:

```bash
TEST_JOBS=1 FERRISKEY_BDD=1 DATABASE_URL=postgres://ferriskey:ferriskey@localhost:5432/ferriskey ./sh/rust-tests.sh
```

`TEST_JOBS=1` runs one test binary at a time: several at once need more connections than the local database accepts. The script needs [jq](https://jqlang.org/download/), and the SAML tests need `xmlsec1`:

**macOS**

```bash
brew install jq libxmlsec1
```

**Linux** (Debian, Ubuntu)

```bash
sudo apt install -y jq xmlsec1
```

### Console

From `front/`:

```bash
pnpm test
```

After changing a text, check that every language has it:

```bash
pnpm run i18n:parity
```

## Pre-commit hooks

`just setup` installs the hooks of [.pre-commit-config.yaml](./.pre-commit-config.yaml), and they must pass before you push. Run them all:

```bash
pre-commit run --all-files
```

Or one of them:

```bash
pre-commit run <hook-id> --all-files
```

Formatters fix the files themselves: stage the result and commit again. Do not skip a hook with `--no-verify` or `SKIP`, since CI runs the same ones. If a rule is wrong for the project, change its configuration in the same pull request and say why.

Rust is formatted by `rustfmt` and linted by `clippy`, the console by ESLint and Prettier, SQL by `sqlfluff`. `sqlfluff fix <file>` reformats a new migration. Never edit a migration that is on `main`: sqlx refuses to run when the checksum of an applied one changes. [.sqlfluffignore](./.sqlfluffignore) lists the migrations the linter skips.

## Continuous integration

| Workflow | Purpose | Reproduce locally |
| --- | --- | --- |
| [`pre-commit.yaml`](./.github/workflows/pre-commit.yaml) | Every hook but Clippy | `pre-commit run --all-files` |
| [`rust.yaml`](./.github/workflows/rust.yaml) | Clippy, tests and doctests | `pre-commit run rust-clippy --all-files`, then [the Rust tests](#rust) |
| [`i18n-parity.yaml`](./.github/workflows/i18n-parity.yaml) | Every language of the console has every text | `pnpm run i18n:parity`, from `front/` |
| [`docker.yaml`](./.github/workflows/docker.yaml) | Builds, scans and publishes the images | `just dev-test` for the build |
| [`helm.yaml`](./.github/workflows/helm.yaml) | Packages and publishes the chart | `helm lint charts/ferriskey` |
| [`conformance.yaml`](./.github/workflows/conformance.yaml) | OpenID Connect conformance suite | See [conformance/README.md](./conformance/README.md) |
| [`security.yaml`](./.github/workflows/security.yaml) | Vulnerabilities in the lock files and the released images | See [Vulnerability scans](#vulnerability-scans) |
| [`supply-chain.yaml`](./.github/workflows/supply-chain.yaml) | Advisories and licenses of the dependencies | `cargo deny --locked check`, and `pnpm run licenses:check` from `front/` |
| [`codspeed.yaml`](./.github/workflows/codspeed.yaml) | Benchmarks | None: CodSpeed measures them |
| [`fuzz.yaml`](./.github/workflows/fuzz.yaml) | Fuzzes the SAML parser | `cargo +nightly fuzz run <target>`, from `libs/ferriskey-saml/`, with [cargo-fuzz](https://rust-fuzz.github.io/book/cargo-fuzz/setup.html) |

Most of them only start when a pull request changes the files they cover. GitHub only requires the DCO check to merge, but fix the others too before you ask for a review. A pull request also needs the approval of a code owner, signed commits and a branch up to date with `main`.

### Vulnerability scans

[Trivy](https://trivy.dev/) fails a run on a high or critical vulnerability that has a fix. Everything else it finds is in the Security tab. To scan the lock files with [Trivy installed](https://trivy.dev/docs/latest/getting-started/installation/):

```bash
trivy fs --scanners vuln --severity HIGH,CRITICAL --ignore-unfixed .
```

A failed scan is fixed by upgrading the dependency or the base image. A failure of the daily scan with no change of yours means that a new vulnerability was published: a fix on `main` clears it for the images once it is released.

### Dependency updates

[Renovate](https://docs.renovatebot.com/) opens the update pull requests, from the [renovate workflow](./.github/workflows/renovate.yaml) and the rules in [renovate.json](./renovate.json). Nothing is merged automatically: read the release notes, then review the pull request like any other.

Renovate reads `renovate.json` from `main`, so check a change to it, or to a file one of its `customManagers` reads, with a local dry run:

```bash
GITHUB_COM_TOKEN="$(gh auth token)" LOG_LEVEL=debug npx renovate --platform=local --dry-run=lookup
```

The log lists every version Renovate found under `packageFiles with updates`. On `main`, the workflow takes the same options as inputs.

The workflow authenticates as a GitHub App, through the `RENOVATE_APP_CLIENT_ID` variable and the `RENOVATE_APP_PRIVATE_KEY` secret.

## Submitting a change

For a large change, open an issue first and discuss it with the maintainers. They may ask for an RFC when it changes the architecture.

1. Fork the repository and create a branch (`feat/...`, `fix/...`, `docs/...`).
2. Make the change, with its tests and documentation.
3. Commit with `git commit -s` (see [Developer Certificate of Origin](#dco)). Subjects and pull request titles follow [Conventional Commits](https://www.conventionalcommits.org/): `feat(auth): …`.
4. Open a pull request and describe what it changes and why.

### Pull request guidelines

**One concern per pull request, small enough to review in 20 minutes.** Do not mix a refactor with a feature, or add unrelated formatting. If the title needs an "and", split it.

**Split by layer.** Each one has its own responsibility, and a change that crosses several becomes several pull requests, in this order:

1. The domain and its repositories: `core` and the domain crates of `libs/`
2. The HTTP side: `api` and the `libs/ferriskey-api-*` crates
3. The console: `front`

For example, "add PKCE validation in the domain" is a good pull request. "Add PKCE, change the schema, update the console and refactor the tokens" is four.

We may reject a pull request that breaks these boundaries, puts business rules in the HTTP layer or bundles several changes, even if the code works.

<a id="ai-tools"></a>

### AI tools

You may use any AI tool, and you do not have to tell us which one. You are the author of what you submit:

- Read, understand and test all of it, and be able to explain it in your own words.
- Check that what the tool produced can be contributed under Apache-2.0.
- Certify the [DCO](#dco) yourself: only a person can.
- Answer maintainers yourself. Reviews, questions and decisions are between people. If a maintainer asks how a change was made, answer honestly.

Tools do not sign. Configure yours so that it adds no `Co-authored-by`, `Generated-by` or `Assisted-by` line to a commit, and no "generated with" or "made by" line to a pull request, an issue or a comment. A maintainer may ask you to remove them before merging.

We close contributions that nobody has read: unreviewed generated code, reports that were not verified, pull requests opened by an agent with no person behind them.

Bots installed by the maintainers (review, dependency updates) act under their own account, and these rules do not cover them.

#### Agent instructions and skills

[AGENTS.md](./AGENTS.md) holds the instructions for coding agents. Claude Code reads it from version 2.1.277, unless there is a `CLAUDE.md` or a `CLAUDE.local.md` in the repository or above it.

[pollen](https://groupbees.github.io/pollen/) deploys the skills declared in [pollen.yaml](./pollen.yaml) into `.claude/skills/` and `.agents/skills/`, which Git ignores:

```bash
just skills
```

Add a skill in `pollen.yaml`, never in those directories. Renovate moves the pinned commit: read what changed in the source between the two commits before merging, as agents will follow it.

<a id="dco"></a>

### Developer Certificate of Origin

FerrisKey uses the [Developer Certificate of Origin](./DCO) (DCO) instead of a contributor license agreement. By signing off a commit, you certify that you wrote the change or have the right to submit it under the Apache 2.0 License.

Every commit in a pull request must carry a `Signed-off-by` line with your real name and email address:

```
Signed-off-by: Jane Doe <jane.doe@example.com>
```

Git adds it for you:

```bash
git commit -s -m "feat(auth): implement oidc discovery"
```

If a pull request fails the DCO check, add the sign-off to the commits that miss it and force-push the branch. The sign-off uses your `user.name` and `user.email` from the Git configuration, so they must match the commit author:

```bash
git rebase --signoff origin/main
git push --force-with-lease
```

The name and email must match the commit author. Pseudonyms and noreply addresses are not accepted; see the [CNCF DCO guidelines](https://github.com/cncf/foundation/blob/main/policies-guidance/dco-guidelines.md).

## Releasing

Maintainers release by pushing a tag on the commit that sets the version:

| Tag | Published by | What it publishes |
| --- | --- | --- |
| `v<version>`, or `v<version>-rc<n>` for a release candidate | [`release.yaml`](./.github/workflows/release.yaml), [`docker.yaml`](./.github/workflows/docker.yaml) | The GitHub release and the images |
| `ferriskey-<version>` | [`helm.yaml`](./.github/workflows/helm.yaml) | The Helm chart, at the version of its `Chart.yaml` |
