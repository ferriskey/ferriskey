# AGENTS.md

FerrisKey is an identity and access management server: a Rust workspace (API and business logic) and a React console.

Read [CONTRIBUTING.md](./CONTRIBUTING.md) before a change: it holds the setup, the pull request rules and the sign-off. [DEVELOPMENT.md](./DEVELOPMENT.md) covers the local stack.

## Attribution and sign-off

The rules on [AI tools](./CONTRIBUTING.md#ai-tools) apply to you:

- Never credit yourself: no `Co-authored-by`, `Generated-by` or `Assisted-by` line in a commit, no "generated with" line in a pull request, an issue or a comment. Keep `Co-authored-by` lines that name people.
- `git commit -s` certifies the [DCO](./DCO) in the name of the person you work for. Use their Git identity, never one of your own.
- Never open a pull request or an issue, or answer a maintainer, unless the person you work for asked for it and answers for the content.

## Skills

[pollen.yaml](./pollen.yaml) declares the agent skills of the project. If `.claude/skills/` and `.agents/skills/` are missing, run `just skills`.

This file wins over a skill. A skill may name another one that is not deployed: ignore the reference. Known differences:

- New crates go under `libs/`, not at the repository root.
- The [justfile](./justfile) has no `setup`, `lint` or `test` recipe, and `mise.toml` no `enter` hook: use the commands below.
- The extractor that validates a JSON body is `ValidateJson`. Handlers are listed both in the router and in its `OpenApi` derive.
- `api/tests/oidc_bdd.rs` and its Cucumber features stay as they are.
- Commit subjects and pull request titles follow Conventional Commits: `fix(auth): …`.

## Layout

| Path | Content |
| --- | --- |
| `libs/ferriskey-domain`, `libs/ferriskey-security` | Shared domain types, ports and errors; keys and cryptography |
| `libs/ferriskey-<feature>` | The domain of one feature: entities, ports, services, policies |
| `libs/ferriskey-api-<feature>` | The HTTP side of one feature: router, handlers, validators |
| `libs/ferriskey-api-core` | What the API crates share: `AppState`, `Args`, `ApiError`, authentication |
| `core/src/domain` | The domains that have no crate, and re-exports of those that have one |
| `core/src/application` | `ApplicationService`, which wires services to repositories |
| `core/src/infrastructure` | Implementations of the ports: PostgreSQL, LDAP, HTTP, mail |
| `core/src/entity` | SeaORM entities, generated |
| `core/migrations` | SQL migrations |
| `api` | The binary: router composition, OpenAPI, TLS. Integration tests are in `api/tests` |
| `client` | Rust client, generated |
| `front` | React console |

Dependencies point inwards: `api` → `libs/ferriskey-api-*` → `core` → the other `libs/ferriskey-*`. Domain code never imports Axum, SeaORM or sqlx.

Some features have a product name: Trident (MFA), SeaWatch (security events), Abyss (identity providers and federation), Aegis (client scopes and protocol mappers), Compass (login flow traces).

## Rules

### Realms

Every user, client, role and credential belongs to one realm, and a request for one realm must never reach the data of another. Resolve the realm with `RealmScope` and narrow what you load with `Unscoped::in_realm`, never with a hand-written `realm_id` comparison. `realm_scope_ratchet_test` fails when a new file does it by hand.

### Errors

Domain code returns `CoreError` or an error of its own; `libs/ferriskey-api-core/src/error.rs` converts them into `ApiError`. Do not add `.unwrap()` outside tests.

### Endpoints

- A handler calls `state.service` and holds no business rule.
- JSON fields are `snake_case`, except where a specification such as WebAuthn says otherwise.
- A new API crate is registered in `http_server.rs` and `openapi.rs`, in `api/src/application/http/server/`.
- Settings are `clap` arguments with an `env`, in `libs/ferriskey-api-core/src/args.rs`. Add new ones to `api/env.example`.

### Database

- Never edit a migration that is on `main`: sqlx refuses to run when the checksum of an applied one changes, even by a space. Write a new one, with its `.up.sql` and `.down.sql`.
- Never edit `core/src/entity` by hand. After a migration, regenerate it from an up-to-date database, from `core/`: `sea-orm-cli generate entity -o src/entity --expanded-format`. mise does not install `sea-orm-cli`: use `cargo install`, at the version named at the top of the generated files.
- A new table is either exported with a realm or left out on purpose. Classify it in `core/src/infrastructure/realm_transfer/tables.rs`, or a test fails.

### Console

- Call the API through `window.tanstackApi`, in `front/src/api/*.api.ts`. `api.client.ts` and `api.tanstack.ts` are generated: [front/README.md](./front/README.md) has the command.
- Server state is in TanStack Query, client state in Zustand, forms in react-hook-form with Zod.
- No text in the code: add the key to every language of `front/src/locales`, with the terms of its [glossary](./front/src/locales/GLOSSARY.md).

## Checks

Run what covers your change, and say what you did not run.

| Change | Command |
| --- | --- |
| Any | `pre-commit run --all-files` |
| Rust | `cargo clippy --workspace --exclude ferriskey-client --all-targets -- -D warnings` |
| Rust, unit tests | `cargo test -p <crate>` |
| Rust, with the database | `cargo test -p ferriskey-api --test <file> -- --include-ignored` |
| Console, from `front/` | `pnpm run lint`, `pnpm run build`, `pnpm test` |
| Texts of the console, from `front/` | `pnpm run i18n:parity` |

The tests that need PostgreSQL are `#[ignore]`: a green `cargo test` has not run them. Those of `api` read `DATABASE_HOST`, `DATABASE_PORT`, `DATABASE_NAME`, `DATABASE_USER` and `DATABASE_PASSWORD`, which default to the local stack; those of `core` read `DATABASE_URL`. The `oidc_bdd` suite passes without running anything unless `FERRISKEY_BDD=1` is set.

`sh/rust-tests.sh` runs them all, as CI does, once `DATABASE_URL` and `FERRISKEY_BDD` are set.
