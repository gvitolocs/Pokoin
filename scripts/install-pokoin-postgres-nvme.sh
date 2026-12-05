#!/usr/bin/env bash
# History: this script moved the marketplace writer's PGDATA from the HDD onto NVMe on
# 2026-09-14 and created the container with the `docker run` it embedded. That run had
# already drifted from the container that actually runs (it published port 25432, asked
# for 16 GiB and 5 GiB of shm, and set no max_connections), so the commands are gone and
# the record replaced them: deploy/ops/nezopt-user/writer-postgres.expected.json, printed
# by scripts/run-pokoin-writer-postgres.sh and checked by `pokoin-ops writer-check`.
# Image changes follow docs/POSTGRES_VERSION.md. Nothing here recreates anything.
set -euo pipefail
echo "install-pokoin-postgres-nvme.sh recreates nothing: the recorded run is
deploy/ops/nezopt-user/writer-postgres.expected.json, and
scripts/run-pokoin-writer-postgres.sh prints the commands for it." >&2
exit 2
