#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if [[ ! -x "./pst2md" ]]; then
  echo "pst2md binary not found. Build it first:" >&2
  echo "  cd frontend && pnpm install && pnpm build" >&2
  echo "  cd .. && cargo build --release && cp target/release/pst2md ." >&2
  exit 1
fi

exec ./pst2md "$@"
