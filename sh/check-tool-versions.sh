#!/usr/bin/env bash
# Dependabot bumps the Dockerfile and tools/pnpm but does not read mise.toml:
# without this check, the images drift from what contributors and CI build with.
set -euo pipefail

status=0

check() {
  local tool="$1" source="$2" actual="$3" expected
  expected="$(mise config get --file mise.toml "tools.$tool")"
  if [ "$actual" != "$expected" ]; then
    echo "$tool: mise.toml pins '$expected', $source has '$actual'" >&2
    status=1
  fi
}

check rust.version Dockerfile "$(sed -n 's/^FROM rust:\([0-9.]*\)-.*/\1/p' Dockerfile)"
check node Dockerfile "$(sed -n 's/^FROM node:\([0-9.]*\)-.*/\1/p' Dockerfile)"
check '"cargo:sqlx-cli".version' Dockerfile "$(sed -n 's/.*cargo install sqlx-cli --version \([0-9.]*\).*/\1/p' Dockerfile)"
check pnpm tools/pnpm/package.json "$(sed -n 's/.*"pnpm": "\([0-9.]*\)".*/\1/p' tools/pnpm/package.json)"

if [ "$status" -ne 0 ]; then
  echo "Set the same version on both sides, then run 'mise lock'." >&2
fi
exit "$status"
