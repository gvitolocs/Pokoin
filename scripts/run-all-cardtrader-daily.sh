#!/usr/bin/env bash
# Runs all supported catalogues, JPEG backfill and raw listing books on nezopt.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
# shellcheck source=scripts/cardtrader-daily-paths.sh
source scripts/cardtrader-daily-paths.sh
export POKOIN_CATALOG_RUN_ROOT="${POKOIN_CATALOG_RUN_ROOT:-/home/nez/data/pokoin-catalog-refresh/daily/$(date -u +%F)}"
mkdir -p "$POKOIN_CATALOG_RUN_ROOT"
run_started_at=$(date -u +%FT%TZ)
result=0
# Per-stage memory caps. Every stage runs in its own systemd scope below, which is outside
# this unit's cgroup, so these values are the only thing bounding it: on 2026-11-28 the
# unit-wide MemoryMax let the listing dump grow to 3.9 GB and the kernel killed the artwork
# stage and then the dump, and every later stage with them. THE LEAD REPLACES THESE DEFAULTS
# WITH MEASURED VALUES BEFORE THE MERGE. Each is overridable from the environment; an override
# set to empty stays empty, and run_stage refuses that stage instead of starting it uncapped.
POKOIN_DAILY_SLICE="${POKOIN_DAILY_SLICE:-pokoin-daily.slice}"
POKOIN_DAILY_MEM_PREFLIGHT="${POKOIN_DAILY_MEM_PREFLIGHT-512M}"
POKOIN_DAILY_MEM_CATALOG="${POKOIN_DAILY_MEM_CATALOG-2G}"
POKOIN_DAILY_MEM_DUMP="${POKOIN_DAILY_MEM_DUMP-6G}"
POKOIN_DAILY_MEM_PICTURES="${POKOIN_DAILY_MEM_PICTURES-4G}"
POKOIN_DAILY_MEM_PICTURE_SYNC="${POKOIN_DAILY_MEM_PICTURE_SYNC-1G}"
POKOIN_DAILY_MEM_ARTWORK="${POKOIN_DAILY_MEM_ARTWORK-4G}"
POKOIN_DAILY_MEM_CARDS="${POKOIN_DAILY_MEM_CARDS-6G}"
POKOIN_DAILY_MEM_PRICES="${POKOIN_DAILY_MEM_PRICES-4G}"
POKOIN_DAILY_MEM_SOLD="${POKOIN_DAILY_MEM_SOLD-4G}"
run_stamp=$(date -u +%Y%m%dT%H%M%SZ)
# Stages report only once they have finished, so an interrupted run never shows a
# stage that did not run as passed.
stage_args=()
dump_pid=""
# The stage that is running right now, so a signal can stop it: a scope is outside the
# unit, so `systemctl stop` of the unit no longer reaches it.
running_stage=""
running_unit=""
running_pid=""
daily_scope_mode=""
# The unit runs the clean checkout ~/pokoin-deploy/cardtrader-daily, moved to origin/main
# by scripts/deploy-cardtrader-daily-checkout.sh. The summary names its commit and how
# many newer commits to the job's own files are waiting there (shared refs, no fetch).
job_paths=(scripts/cardtrader-daily-preflight.sh scripts/cardtrader-daily-paths.sh
  scripts/run-all-cardtrader-daily.sh scripts/refresh-all-cardtrader-catalogues.cjs
  scripts/cardtrader-fetch-bridge.py scripts/refresh-all-cardtrader-pictures.py
  scripts/satellite-scan-ingest.py scripts/ingest-missing-product-images.py
  scripts/cardtrader-scan-fetch.py scripts/sync-catalog-pictures.py
  scripts/match-refreshed-pokemon-artwork.py scripts/cardtrader-daily-notify.py
  scripts/dump-all-cardtrader-listings.py deploy/systemd/pokoin-all-cardtrader-daily.service
  deploy/systemd/pokoin-all-cardtrader-daily.timer)
code_commit=$(git rev-parse --short=12 HEAD 2>/dev/null) || code_commit=""
code_undeployed=$(git rev-list --count HEAD..origin/main -- "${job_paths[@]}" 2>/dev/null) || code_undeployed=""

notify() {
  # Delivery is best effort; the notifier queues failures for later retry.
  python3 scripts/cardtrader-daily-notify.py \
    --run-root "$POKOIN_CATALOG_RUN_ROOT" --started-at "$run_started_at" \
    --code-commit "$code_commit" --code-undeployed "$code_undeployed" \
    --exit-code "$1" "${stage_args[@]}" "${@:2}" \
    || echo "CardTrader notification pending; import result is unchanged." >&2
}

# A scope is outside this unit's cgroup, so it needs its own cap and its own stop path.
stage_unit() { printf 'pokoin-daily-%s-%s' "$1" "$run_stamp"; }

# Decide once per run whether scopes can be used at all: without systemd-run the stages run
# directly, bounded only by the unit, and say so once. POKOIN_DAILY_SCOPES=off forces that.
probe_scopes() {
  [[ -n "$daily_scope_mode" ]] && return 0
  if [[ "${POKOIN_DAILY_SCOPES:-on}" == off ]]; then
    daily_scope_mode=direct
    echo "run-all-cardtrader-daily: stages run without their own scope (POKOIN_DAILY_SCOPES=off)" >&2
  elif ! command -v systemd-run >/dev/null 2>&1 ||
    ! systemd-run --user --scope --quiet --collect -- true >/dev/null 2>&1; then
    daily_scope_mode=direct
    echo "run-all-cardtrader-daily: stages run without their own scope (systemd-run --user --scope unavailable)" >&2
  else
    daily_scope_mode=scope
  fi
  return 0
}

# run_stage <stage> <cap> -- <cmd> [args...]: start one stage inside its own memory-capped
# scope and return the command's status, so a stage the kernel kills cannot reach the stages
# after it. A scope is not inside the unit's cgroup, so an uncapped stage is a programming
# error: it is refused with status 2 and named rather than started uncapped.
# shellcheck disable=SC2317 # run_stage is invoked by every stage below.
run_stage() {
  local stage="$1" cap="$2" status=0
  shift 2
  [[ "${1:-}" == "--" ]] && shift
  if [[ -z "$cap" ]]; then
    echo "run-all-cardtrader-daily: stage $stage has no memory cap; stage refused" >&2
    return 2
  fi
  probe_scopes
  running_unit=""
  if [[ "$daily_scope_mode" == scope ]]; then
    running_unit="$(stage_unit "$stage")"
    set -- systemd-run --user --scope --quiet --collect --slice="$POKOIN_DAILY_SLICE" \
      --unit="$running_unit" -p MemoryMax="$cap" -p MemorySwapMax=0 -- "$@"
  fi
  if [[ "$$" != "$BASHPID" ]]; then
    # Called with `&` (the background dump): this subshell becomes the command, so the
    # caller's $! is the pid to wait on and wait reports the command's own status.
    exec "$@"
  fi
  running_stage="$stage"
  "$@" &
  running_pid=$!
  wait "$running_pid"
  status=$?
  running_stage=""
  running_unit=""
  running_pid=""
  return "$status"
}

# Stop what is still running after a signal: the scope's transient unit when scopes are in
# use (the unit's own processes do not contain it), otherwise the pid we started.
stop_stage() {
  local stage="$1" pid="$2"
  if [[ "$daily_scope_mode" == scope ]]; then
    systemctl --user stop "$(stage_unit "$stage")" 2>/dev/null
  elif [[ -n "$pid" ]]; then
    kill "$pid" 2>/dev/null
  fi
  return 0
}

# `systemctl stop`, a timeout or a shutdown sends SIGTERM to the whole unit. Still send
# the summary, marked interrupted: the run killed at 06:44 UTC on 2026-10-15 sent nothing.
# shellcheck disable=SC2317,SC2329 # invoked by trap
on_signal() {
  local sig="$1" code="$2"
  trap - TERM INT
  [[ -n "$running_stage" ]] && stop_stage "$running_stage" "$running_pid"
  [[ -n "$dump_pid" ]] && stop_stage dump "$dump_pid"
  echo "run-all-cardtrader-daily: stopped by SIG$sig" >&2
  notify "$code" --stage-result "interrupted=$code"
  exit "$code"
}
trap 'on_signal TERM 143' TERM
trap 'on_signal INT 130' INT

preflight_result=0
run_stage preflight "$POKOIN_DAILY_MEM_PREFLIGHT" -- bash scripts/cardtrader-daily-preflight.sh || preflight_result=$?
(( preflight_result == 0 )) || result=1
stage_args+=(--stage-result "preflight=$preflight_result")

catalog_result=0
run_stage catalog "$POKOIN_DAILY_MEM_CATALOG" -- node scripts/refresh-all-cardtrader-catalogues.cjs --apply || catalog_result=$?
(( catalog_result == 0 )) || result=1
stage_args+=(--stage-result "catalog=$catalog_result")
# Listing books: the Rust dump (docs/CARDTRADER_DAILY_DUMP.md) once installed,
# else the Python one. Both write listing-dump-status.json for the notifier.
if [[ -x "$DUMP_BIN" ]]; then
  run_stage dump "$POKOIN_DAILY_MEM_DUMP" -- "$DUMP_BIN" &
else
  run_stage dump "$POKOIN_DAILY_MEM_DUMP" -- python3 scripts/dump-all-cardtrader-listings.py &
fi
dump_pid=$!
# GPU stages hold a VRAM lease (/home/nez/bin/gpu-lease): an unguarded GPU job
# racing a Qwen load panicked amdgpu on 2026-10-06. They queue (up to 4 h) and
# llama-server-qwen-watch yields Qwen while they wait.
GPU_LEASE=("$GPU_LEASE_BIN" run --mb "${CATALOG_GPU_MB:-4000}" --wait 14400)
pictures_result=0
run_stage pictures "$POKOIN_DAILY_MEM_PICTURES" -- "${GPU_LEASE[@]}" --name catalog-pictures -- "$AI_PYTHON" scripts/refresh-all-cardtrader-pictures.py || pictures_result=$?
(( pictures_result == 0 )) || result=1
stage_args+=(--stage-result "pictures=$pictures_result")
picture_sync_result=0
run_stage picture-sync "$POKOIN_DAILY_MEM_PICTURE_SYNC" -- python3 scripts/sync-catalog-pictures.py || picture_sync_result=$?
(( picture_sync_result == 0 )) || result=1
stage_args+=(--stage-result "picture-sync=$picture_sync_result")
artwork_result=0
# The artwork stage runs CLIP on the CPU by default (POKOIN_ARTWORK_DEVICE=gpu opts in):
# on the GPU it segfaulted in libamdhip64 every night from 2026-11-08, with Qwen holding the card.
if [[ "${POKOIN_ARTWORK_DEVICE:-cpu}" == gpu ]]; then
  run_stage artwork "$POKOIN_DAILY_MEM_ARTWORK" -- "${GPU_LEASE[@]}" --name catalog-artwork -- "$AI_PYTHON" scripts/match-refreshed-pokemon-artwork.py || artwork_result=$?
else
  run_stage artwork "$POKOIN_DAILY_MEM_ARTWORK" -- "$AI_PYTHON" scripts/match-refreshed-pokemon-artwork.py || artwork_result=$?
fi
(( artwork_result == 0 )) || result=1
stage_args+=(--stage-result "artwork=$artwork_result")
# Card pictures (BattleScan server-rs `scripts/daily-card-refresh.sh`, installed by its
# install-card-refresh.sh): CDN faces that are a placeholder get the real picture from the
# first source that has it, new and recovered cards are embedded into the scan index (swapped
# after a health check) and an app catalog revision is staged. Skipped when not installed;
# POKOIN_CARD_REFRESH=off skips it.
cards_result=0
if [[ -x "$CARD_REFRESH_BIN" && "${POKOIN_CARD_REFRESH:-on}" != off ]]; then
  run_stage cards "$POKOIN_DAILY_MEM_CARDS" -- env "DAILY=$POKOIN_CATALOG_RUN_ROOT" "$CARD_REFRESH_BIN" || cards_result=$?
fi
(( cards_result == 0 )) || result=1
stage_args+=(--stage-result "cards=$cards_result")
# Search stage removed 2026-10-06: it fed Meilisearch on pi-home, retired on
# 2026-10-03 (_pipeline_health.js retired: ['meili', 'valkey']); every run since
# failed with ConnectionRefused. sync-refreshed-catalogue-search.cjs is unused.
dump_result=0
wait "$dump_pid" || dump_result=$?
dump_pid=""
(( dump_result == 0 )) || result=1
stage_args+=(--stage-result "dump=$dump_result")
# Price the books this run actually stored. A dump that stopped at its deadline
# still has a price cache: only fetched expansions are in scope. Not installed is a
# failure of the stage, not a silent pass: the nightly summary must say so.
prices_result=0
if [[ -x "$PRICE_BIN" ]]; then
  run_stage prices "$POKOIN_DAILY_MEM_PRICES" -- "$PRICE_BIN" || prices_result=$?
else
  echo "run-all-cardtrader-daily: prices: not executable: $PRICE_BIN" >&2
  prices_result=127
fi
(( prices_result == 0 )) || result=1
stage_args+=(--stage-result "prices=$prices_result")
# Sold graph of the other games, replayed from the stored books (docs/CARDTRADER_DAILY_DUMP.md
# "Sold graph"). Pokémon's comes from the Oracle job. POKOIN_CT_SOLD=off skips it.
sold_result=0
if [[ "${POKOIN_CT_SOLD:-on}" != off ]]; then
  if [[ -x "$SOLD_BIN" ]]; then
    run_stage sold "$POKOIN_DAILY_MEM_SOLD" -- "$SOLD_BIN" || sold_result=$?
  else
    echo "run-all-cardtrader-daily: sold: not executable: $SOLD_BIN" >&2
    sold_result=127
  fi
fi
(( sold_result == 0 )) || result=1
stage_args+=(--stage-result "sold=$sold_result")
notify "$result"
exit "$result"
