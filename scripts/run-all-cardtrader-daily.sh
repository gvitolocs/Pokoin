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
# this unit's cgroup, so the only thing bounding that stage is its own cap: on 2026-11-28 the
# listing dump grew to 3.9 GB of the unit's 4 GB, the kernel killed the artwork stage and then
# the dump, and every stage after them with them. Each value here is the MemoryMax of that
# stage's scope and can be overridden from the environment; an override set to empty stays
# empty, and run_stage refuses that stage instead of starting it uncapped.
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
# Per-run marker directory: run_stage has the first action inside the scope write a stage's
# marker there, which is how it knows the scope actually started the command rather than
# systemd-run failing on its own. Removed at exit. Empty when the run root is unusable, and
# then the stages run directly.
scope_dir="$POKOIN_CATALOG_RUN_ROOT/.scopes-$$"
mkdir -p "$scope_dir" 2>/dev/null || scope_dir=""
# Stages report only once they have finished, so an interrupted run never shows a
# stage that did not run as passed.
stage_args=()
dump_pid=""
# Recorded before the dump is started: a signal can arrive in the window between `&` and
# dump_pid=$!, and by then the unit name and the marker path are already known.
dump_unit=""
# The stage that is running right now, so a signal can stop it: a scope is outside the
# unit, so `systemctl stop` of the unit no longer reaches it.
running_stage=""
running_unit=""
running_pid=""
daily_scope_mode=""
cleanup() {
  local dir="$1"
  [[ -n "$dir" ]] && (cd / && rm -rf "$dir")
  return 0
}
trap 'cleanup "$scope_dir"' EXIT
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
scope_marker_path() { [[ -n "$scope_dir" && -n "$1" ]] && printf '%s/%s' "$scope_dir" "$1"; }
scope_lost() { [[ -n "$scope_dir" && -e "$scope_dir/lost" ]]; }

# Decide once per run whether scopes can be used at all: without systemd-run, or without a
# marker directory to tell a started stage from a failed scope, the stages run directly,
# bounded only by the unit, and say so once. POKOIN_DAILY_SCOPES=off forces that.
probe_scopes() {
  [[ -n "$daily_scope_mode" ]] && return 0
  if [[ "${POKOIN_DAILY_SCOPES:-on}" == off ]]; then
    daily_scope_mode=direct
    echo "run-all-cardtrader-daily: stages run without their own scope (POKOIN_DAILY_SCOPES=off)" >&2
  elif [[ -z "$scope_dir" ]] || ! command -v systemd-run >/dev/null 2>&1 ||
    # The probe is started like a stage, so that its success means a stage scope can start:
    # the same slice, a transient unit name and the same memory properties. It is not one of
    # the stages, hence a unit name the stage summary never mentions.
    ! systemd-run --user --scope --quiet --collect --slice="$POKOIN_DAILY_SLICE" \
      --unit="pokoin-scope-probe-$run_stamp" -p MemoryMax=64M -p MemorySwapMax=0 -- true \
      >/dev/null 2>&1; then
    daily_scope_mode=direct
    echo "run-all-cardtrader-daily: stages run without their own scope (systemd-run --user --scope unavailable)" >&2
  else
    daily_scope_mode=scope
  fi
  return 0
}

# Scopes are out for the rest of this run: say once that the stages go directly, and leave a
# flag in the marker directory so the other stages see it, including from a background call.
scope_fell_back() {
  echo "run-all-cardtrader-daily: $1: scope start failed (systemd-run status $2); running without its own scope" >&2
  daily_scope_mode=direct
  if [[ -n "$scope_dir" ]] && mkdir "$scope_dir/lost" 2>/dev/null; then
    echo "run-all-cardtrader-daily: stages run without their own scope (systemd-run --user --scope unavailable)" >&2
  fi
}

# Written as the first thing the stage process does, with its own pid (unchanged by the exec
# that follows), before it becomes the command with its arguments, environment and descriptors
# exactly as they were. The caller tells "the scope started" from "systemd-run failed" by the
# marker's existence; an unwritable marker is silently skipped, the command still runs.
scope_marker_script='printf %s "$$" >"$1" 2>/dev/null; shift; exec "$@"'

# run_stage <stage> <cap> -- <cmd> [args...]: start one stage inside its own memory-capped
# scope and return the command's status, so a stage the kernel kills cannot reach the stages
# after it. A scope is not inside the unit's cgroup, so an uncapped stage is a programming
# error: it is refused with status 2 and named rather than started uncapped. When the scope
# itself never started the command, the stage runs once directly instead: a systemd-run
# failure is not the stage's own exit status and must not be reported as one.
# shellcheck disable=SC2317 # run_stage is invoked by every stage below.
run_stage() {
  local stage="$1" cap="$2" marker unit status=0 scoped=0 argv=()
  shift 2
  [[ "${1:-}" == "--" ]] && shift
  if [[ -z "$cap" ]]; then
    echo "run-all-cardtrader-daily: stage $stage has no memory cap; stage refused" >&2
    return 2
  fi
  probe_scopes
  marker="$(scope_marker_path "$stage")"
  if [[ "$daily_scope_mode" == scope && -n "$marker" ]] && ! scope_lost; then
    unit="$(stage_unit "$stage")"
    scoped=1
    rm -f "$marker"
  else
    unit=""
  fi
  running_stage="$stage"
  if [[ "$$" != "$BASHPID" && -z "$marker" ]]; then
    # Called with `&` (the background dump) and no marker directory to record the pid in:
    # this subshell becomes the command, so the caller's $! is the pid to wait on and to kill.
    exec "$@"
  fi
  # Foreground stages, and the dump when there is a marker: started as jobs the script waits
  # on, so a signal can stop them without first waiting for the stage to finish on its own.
  while :; do
    if (( scoped )); then
      argv=(systemd-run --user --scope --quiet --collect --slice="$POKOIN_DAILY_SLICE"
        --unit="$unit" -p MemoryMax="$cap" -p MemorySwapMax=0 --
        bash -c "$scope_marker_script" _ "$marker")
    else
      argv=(bash -c "$scope_marker_script" _ "$marker")
    fi
    argv+=("$@")
    running_unit="$unit"
    "${argv[@]}" &
    running_pid=$!
    wait "$running_pid"
    status=$?
    (( scoped )) || break
    [[ -e "$marker" ]] && break
    # systemd-run failed on its own: the command never started, so its status is not the
    # stage's status. Run the stage directly, once, and keep it that way for this run.
    scope_fell_back "$stage" "$status"
    unit=""
    scoped=0
  done
  running_stage=""
  running_unit=""
  running_pid=""
  [[ -n "$marker" ]] && rm -f "$marker"
  if [[ "$$" != "$BASHPID" ]]; then
    # Called with `&` (the background dump): this is the subshell bash recorded in $!.
    exit "$status"
  fi
  return "$status"
}

# Is that pid still something a signal can end? A stage that died while this handler runs is
# a zombie until the shell reaps it, and a zombie answers `kill -0` without being alive.
# Every status here is returned explicitly: an implicit one inside a trap handler that
# interrupted a `wait` is the wait's own 143, not the test's.
stage_alive() {
  local pid="$1" state
  [[ -n "$pid" ]] || return 1
  if [[ -r "/proc/$pid/stat" ]]; then
    state=$(sed -e 's/.*) //' -e 's/ .*//' "/proc/$pid/stat" 2>/dev/null)
    if [[ -n "$state" ]]; then
      [[ "$state" == Z ]] && return 1
      return 0
    fi
  fi
  kill -0 "$pid" 2>/dev/null || return 1
  return 0
}

# Stop what is still running after a signal. Only systemd can end a scope, and with
# --no-block: waiting on each stop can eat the unit's own 90 s stop timeout before the
# interrupted summary goes out. When that request fails (unit not registered yet, user bus
# gone) the stage is killed by the pid it recorded in its marker, else by the pid we started;
# a failed stop is never silent. A shell stage keeps a pending SIGTERM until its own child
# returns, so a stage still alive a second later is killed outright rather than left running
# after the unit is gone.
stop_stage() {
  local stage="$1" unit="$2" pid="$3" marker from_marker spin
  marker="$(scope_marker_path "$stage")"
  if [[ -n "$unit" ]]; then
    if systemctl --user stop --no-block "$unit" 2>/dev/null; then return 0; fi
    echo "run-all-cardtrader-daily: $stage: stopping scope $unit failed; killing the stage instead" >&2
  fi
  if [[ -n "$marker" && -e "$marker" ]]; then
    from_marker="$(cat "$marker" 2>/dev/null)"
    [[ -n "$from_marker" ]] && pid="$from_marker"
  fi
  [[ -n "$pid" ]] || return 0
  kill "$pid" 2>/dev/null || return 0
  for spin in 1 2 3 4 5 6 7 8 9 10; do
    stage_alive "$pid" || return 0
    sleep 0.1
  done
  stage_alive "$pid" || return 0
  kill -KILL "$pid" 2>/dev/null \
    && echo "run-all-cardtrader-daily: $stage: the stage ignored SIGTERM; killed it with SIGKILL" >&2
  return 0
}

# `systemctl stop`, a timeout or a shutdown sends SIGTERM to the whole unit. Still send
# the summary, marked interrupted: the run killed at 06:44 UTC on 2026-10-15 sent nothing.
# shellcheck disable=SC2317,SC2329 # invoked by trap
on_signal() {
  local sig="$1" code="$2" pid
  trap - TERM INT
  stop_stage "$running_stage" "$running_unit" "$running_pid"
  stop_stage dump "$dump_unit" "$dump_pid"
  # A stage started in the window before its pid was recorded: in direct mode it is still a
  # job of this shell. With scopes the unit name above is the one that reaches it.
  if [[ "$daily_scope_mode" != scope ]]; then
    for pid in $(jobs -p); do kill "$pid" 2>/dev/null; done
  fi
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
# else the Python one. Both write listing-dump-status.json for the notifier. Its scope unit
# is recorded before the start: a signal between `&` and dump_pid=$! still has to stop it.
if [[ "$daily_scope_mode" == scope ]]; then dump_unit="$(stage_unit dump)"; fi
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
dump_unit=""
(( dump_result == 0 )) || result=1
stage_args+=(--stage-result "dump=$dump_result")
# Price the books this run actually stored. A dump that stopped at its deadline
# still has a price cache: only fetched expansions are in scope. Not a regular executable
# file is a failure of the stage, not a silent pass: the nightly summary must say so, and
# -x alone is true for a directory, so the file type is checked as well.
prices_result=0
if [[ -f "$PRICE_BIN" && -x "$PRICE_BIN" ]]; then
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
  if [[ -f "$SOLD_BIN" && -x "$SOLD_BIN" ]]; then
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
