# Contributing to FerrisKey

Thank you for your interest in contributing to FerrisKey! 🦀

FerrisKey is an open-source Identity and Access Management (IAM) system written in Rust and React. We welcome contributions from anyone willing to help improve it.

---

## 🧭 Where to Start

- 📖 Read the [FerrisKey Docs](https://docs.ferriskey.rs/getting-started/introduction)
- 🐞 Look at the [open issues](https://github.com/ferriskey/ferriskey/issues)
- 💬 Join discussions on [Discord](https://discord.gg/WVV5rq8ANb)
- 📝 Check our [GOVERNANCE.md](./GOVERNANCE.md)
- 🫱 Follow our [Code of Conduct](./CODE_OF_CONDUCT.md)

---

## 🧪 Code Contributions

We use GitHub pull requests for code review.

*Prerequisites:*
- [mise](https://mise.jdx.dev/installing-mise.html), [activated in your shell](https://mise.jdx.dev/getting-started.html): it installs every other tool at the version pinned in [mise.toml](./mise.toml)
- [docker](https://docs.docker.com/engine/install/)

1. Fork the repository
2. Install the tools and the git hooks
```bash
mise trust
mise install
pre-commit install
cd front
pnpm install
```
3. Create a branch (`feat/...`, `fix/...`, `docs/...`)
4. Implement your changes
5. Run tests with `cargo test`
6. Commit with `git commit -s` (see [Developer Certificate of Origin](#dco))
7. Open a PR and fill in the description

Make sure to follow Rust best practices, and try to include unit tests when relevant.

### Tool versions

CI installs its tools from [mise.toml](./mise.toml) too, so a check that passes locally runs the same versions there. After changing a version, run `mise lock` and commit `mise.lock` with it.

The Dockerfile and `tools/pnpm` pin Rust, Node.js, sqlx-cli and pnpm for the images. The `tool-versions` hook fails when they differ from `mise.toml`.

### Dependency updates

[Renovate](https://docs.renovatebot.com/) opens the update pull requests, from the [renovate workflow](./.github/workflows/renovate.yaml) and the rules in [renovate.json](./renovate.json). Nothing is merged automatically: read the release notes, then review the pull request like any other.

Renovate reads `renovate.json` from `main`, so check a change to it, or to a file one of its `customManagers` reads, with a local dry run:

```bash
GITHUB_COM_TOKEN="$(gh auth token)" LOG_LEVEL=debug npx renovate --platform=local --dry-run=lookup
```

The log lists every version Renovate found under `packageFiles with updates`. On `main`, the workflow takes the same options as inputs.

The workflow authenticates as a GitHub App, through the `RENOVATE_APP_CLIENT_ID` variable and the `RENOVATE_APP_PRIVATE_KEY` secret.

---

## 👩‍🔬 Experimental Features

Ferris key uses feature flags to enable experimental features. For now they are only available on the frontend.

To enable a feature, add the following to your `.env` file at `/front` :

```env
VITE_FEATURES="realm-settings"
```

To look for the features in the code, please refer to the `lib/features.ts` file.

---

## 🔀 Pull Request Guidelines

### Philosophy
FerrisKey is built with a clean architecture mindset.

Each layer has a clear responsibility:
- `core` -> domain & business logic
- `api` -> transport & HTTP concerns
- `front` -> user interface

We expect pull requests to respect this separation.

### 🧩 1. One Responsibility per Pull Request
A Pull Request must:
- Address one concern
- Modify one architectural layer whenever possible
- Be small enough to review in < 20 minutes

✅ Good Examples
- Add PKCE validation in `core`
- Add `/introspect` route in `api`
- Add TOTP setup UI in `front`
- Fix SQL constraint in `core` repository

❌ Bad Examples
- Add PKCE support + modify DB schema + update frontend + refactor token logic
- "Refactor OAuth + improve performance + fix tests"

If your change touches multiples layers:
➡️ Split it into multiple PRs


### 🏗 2. Split by Layer

Prefer:
```code
PR 1 → Core: Add domain support
PR 2 → API: Expose route using new domain feature
PR 3 → Frontend: UI integration
```


Instead of:
```code
❌ One massive PR touching core + api + frontend
```

### 📦 3. Size Matters

A PR will likely be refused if:
- It changes too many files
- It mixes refactor + feature
- It introduces unrelated formatting changes
- It includes multiple features

Rule of thumb:
> If your PR title needs “and”, it should probably be split.


### 🧠 4. Reviewability First

Before opening a PR, ask yourself:
- Can someone understand this in 10–20 minutes?
- Does it introduce hidden side effects?
- Is it scoped clearly?

If not → split.


### 🚫 5. PRs That Will Be Rejected

We reserve the right to reject PRs that:
- Break architectural boundaries
- Mix domain and transport logic
- Introduce large unscoped refactors
- Bundle multiple responsibilities

Even if the code works.


### 🪵 6. Commit Hygiene

We encourage:
- Small commits
- Clear commit messages
- Conventional commit style (recommended)

AI tools are welcome and are not credited: see [AI Tools](#ai-tools).

---

<a id="ai-tools"></a>

## 🤖 AI Tools

You may use any AI tool, and you do not have to tell us which one. You are the author of what you submit:

- Read, understand and test all of it, and be able to explain it in your own words.
- Check that what the tool produced can be contributed under Apache-2.0.
- Certify the [DCO](#dco) yourself: only a person can.
- Answer maintainers yourself. Reviews, questions and decisions are between people. If a maintainer asks how a change was made, answer honestly.

Tools do not sign. Configure yours so that it adds no `Co-authored-by`, `Generated-by` or `Assisted-by` line to a commit, and no "generated with" or "made by" line to a pull request, an issue or a comment. A maintainer may ask you to remove them before merging.

We close contributions that nobody has read: unreviewed generated code, reports that were not verified, pull requests opened by an agent with no person behind them.

Bots installed by the maintainers (review, dependency updates) act under their own account, and these rules do not cover them.

### Agent instructions and skills

[AGENTS.md](./AGENTS.md) holds the instructions for coding agents. Claude Code reads it from version 2.1.277, unless there is a `CLAUDE.md` or a `CLAUDE.local.md` in the repository or above it.

[pollen](https://groupbees.github.io/pollen/) deploys the skills declared in [pollen.yaml](./pollen.yaml) into `.claude/skills/` and `.agents/skills/`, which Git ignores:

```bash
just skills
```

Add a skill in `pollen.yaml`, never in those directories. Renovate moves the pinned commit: read what changed in the source between the two commits before merging, as agents will follow it.

---

## 📝 Feature Proposals

For large changes, open an issue first and discuss the proposal with the maintainers. We may ask you to write an RFC if it's an architectural change.

---

## 🧹 Code Style

- Rust: `rustfmt` and `clippy`
- Frontend: TypeScript + Prettier
- SQL: `sqlfluff`; `sqlfluff fix <file>` reformats a new migration. Never edit a migration that is on `main`: sqlx refuses to run when the checksum of an applied one changes. The migrations written before the linter are listed in [.sqlfluffignore](./.sqlfluffignore)
- Use meaningful commit messages (see [Conventional Commits](https://www.conventionalcommits.org/))

---

## 🛡️ Vulnerability Scans

[Trivy](https://trivy.dev/) fails a run on a high or critical vulnerability that has a fix. Everything else it finds is in the Security tab.

| Workflow | What it scans |
| --- | --- |
| [`security.yaml`](.github/workflows/security.yaml) | The lock files on every pull request, and every day with the images of the latest stable release |
| [`docker.yaml`](.github/workflows/docker.yaml) | The images it builds, before pushing them |

To scan the lock files locally:

```bash
trivy fs --scanners vuln --severity HIGH,CRITICAL --ignore-unfixed .
```

A failed scan is fixed by upgrading the dependency or the base image. A failure of the daily scan with no change of yours means that a new vulnerability was published: a fix on `main` clears it for the images once it is released.

---

<a id="dco"></a>

## ✍️ Developer Certificate of Origin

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

## 🧾 License

All contributions must be made under the [Apache 2.0 License](./LICENSE).

By submitting code, you agree to license it under this license.

---

Thanks for contributing to FerrisKey!
