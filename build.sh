#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if [[ ! -d "frontend/node_modules" ]]; then
  (cd frontend && pnpm install)
fi

(cd frontend && pnpm typecheck && pnpm build)
cargo build --release
cp target/release/pst2md ./pst2md
printf '\nBuilt: %s/pst2md\n' "$PWD"
