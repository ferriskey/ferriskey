FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS chef

WORKDIR /usr/local/src/ferriskey

RUN cargo install cargo-chef --version 0.1.77 --locked && \
    cargo install sqlx-cli --version 0.9.0 --no-default-features --features postgres

# ── Rust sources: every workspace member, and nothing else ────────────────────
# The whole context would recompile the API whenever the front end changes.
FROM scratch AS rust-sources

COPY Cargo.toml Cargo.lock /
COPY api /api
COPY benches /benches
COPY client /client
COPY core /core
COPY libs /libs

# ── Planner: analyse the workspace and produce recipe.json ────────────────────
FROM chef AS planner
COPY --from=rust-sources / .
RUN cargo chef prepare --recipe-path recipe.json

# ── Builder: cook deps first (cached), then build real source ─────────────────
FROM chef AS builder

COPY --from=planner /usr/local/src/ferriskey/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json

COPY --from=rust-sources / .
# Only this binary is shipped; skip the rest of the workspace.
RUN cargo build --release --bin ferriskey-api

# ── Shared runtime base ───────────────────────────────────────────────────────
# distroless/cc ships glibc, libgcc_s, libssl3/libcrypto3 and ca-certificates —
# exactly the dynamic dependencies of our binaries — in ~34 MB, where
# debian:bookworm-slim plus the equivalent apt packages costs ~106 MB.
# It has no shell and no package manager: every entrypoint used against these
# images (`ferriskey-api`, `sqlx migrate run`) is an exec
# of a binary on PATH, so nothing depends on /bin/sh.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd AS runtime

# distroless defaults WORKDIR to /home/nonroot; keep / as before.
WORKDIR /

# ── API image ─────────────────────────────────────────────────────────────────
FROM runtime AS api

COPY --from=builder /usr/local/src/ferriskey/target/release/ferriskey-api /usr/local/bin/
COPY --from=builder /usr/local/src/ferriskey/core/migrations /usr/local/src/ferriskey/migrations
COPY --from=builder /usr/local/cargo/bin/sqlx /usr/local/bin/

EXPOSE 80

ENTRYPOINT ["ferriskey-api"]

# ── Frontend build ────────────────────────────────────────────────────────────
FROM node:26.15.0-alpine3.24@sha256:5ad993aa6dbdfde1ee44f2e9d3cfba127e9985815965d4269b7ade77b54a8392 AS webapp-build

WORKDIR /usr/local/src/ferriskey

ENV PNPM_HOME="/pnpm"
ENV PATH="/opt/pnpm/node_modules/.bin:$PNPM_HOME:$PATH"

COPY tools/pnpm/package.json tools/pnpm/package-lock.json /opt/pnpm/

RUN npm ci --prefix /opt/pnpm --ignore-scripts

COPY front/package.json front/pnpm-lock.yaml front/pnpm-workspace.yaml ./
COPY front/patches ./patches

RUN pnpm install --frozen-lockfile

COPY front/ .

RUN VITE_API_URL="" pnpm run build

# ── Frontend runtime ──────────────────────────────────────────────────────────
FROM nginxinc/nginx-unprivileged:1.31.7-alpine3.24-slim@sha256:a8cb0f33d51fa107c96fd2bd3a71aaf564ec131e9d2bdf8700944f0ed8b170d7 AS webapp

# The base image is not rebuilt when Alpine fixes a CVE, so its packages are
# upgraded here. CI passes the date: without it, the layer cache would keep
# serving the packages of the first build.
ARG PACKAGES_DATE=
USER root
RUN apk upgrade --no-cache
USER 101

COPY --chown=101:101 front/nginx.conf /etc/nginx/conf.d/default.conf
# Owned by the nginx user (101) so the entrypoint can write API_URL into runtime.json.
COPY --chown=101:101 --from=webapp-build /usr/local/src/ferriskey/dist /usr/share/nginx/html
COPY --chmod=0755 front/docker-entrypoint.sh /docker-entrypoint.d/docker-entrypoint.sh
