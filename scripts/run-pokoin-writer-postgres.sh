#!/usr/bin/env bash
# Prints the commands that recreate the nezopt writer Postgres container from its record,
# deploy/ops/nezopt-user/writer-postgres.expected.json. It runs no docker command itself:
# an operator runs what it prints. Extra flags, including --env-file, go to the printer.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
"${POKOIN_OPS_BIN:-$HOME/.local/bin/pokoin-ops}" writer-run \
  --expected "$repo/deploy/ops/nezopt-user/writer-postgres.expected.json" "$@"
