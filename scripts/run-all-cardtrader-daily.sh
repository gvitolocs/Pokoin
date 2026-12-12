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
# Per-stage MemoryMax, set from measured peaks plus about 25% on 2026-12-02 and revised on
# 2026-12-04. Catalog measured 750.8M in a 3G scope: node sizes its heap at about half the cgroup
# limit, and a 1G cap stopped it at a 510 MB heap on 2026-12-03. Picture-sync peaked at its 256M
# cap on 2026-12-03 and 2026-12-04. Cards stays at 6G, not yet measured on a night that embeds:
# its two measured nights (152.5M and 122.3M) embedded nothing, under 1 s CPU in 8 to 16 minutes.
# Lower it only after a peak from a night that embedded new cards. Prices measured 1.5G. Preflight
# is not yet measured: systemd logged no peak for its scope.
# Every stage runs in its own systemd scope below, which is outside this unit's cgroup, so the
# only thing bounding that stage is its own cap: on 2026-11-28 the listing dump grew to 3.9 GB of
# the unit's 4 GB, the kernel killed the artwork stage and then the dump, and every stage after
# them with them. Each value here is the MemoryMax of that stage's scope and can be overridden
# from the environment; an override set to empty stays empty, and run_stage refuses that stage
# instead of starting it uncapped.
POKOIN_DAILY_SLICE="${POKOIN_DAILY_SLICE:-pokoin-daily.slice}"
POKOIN_DAILY_MEM_PREFLIGHT="${POKOIN_DAILY_MEM_PREFLIGHT-512M}"
POKOIN_DAILY_MEM_CATALOG="${POKOIN_DAILY_MEM_CATALOG-3G}"
POKOIN_DAILY_MEM_DUMP="${POKOIN_DAILY_MEM_DUMP-5G}"
POKOIN_DAILY_MEM_PICTURES="${POKOIN_DAILY_MEM_PICTURES-512M}"
POKOIN_DAILY_MEM_PICTURE_SYNC="${POKOIN_DAILY_MEM_PICTURE_SYNC-384M}"
POKOIN_DAILY_MEM_ARTWORK="${POKOIN_DAILY_MEM_ARTWORK-4800M}"
# The newset nightly stage is off unless POKOIN_NEWSET_STAGE names it on, and its cap is not
# measured yet: the stage has never run on a night of its own, so this is the 6G of the cards
# stage it sits in front of, not a peak plus 25%. Set it from the first measured peak.
POKOIN_DAILY_MEM_NEWSET="${POKOIN_DAILY_MEM_NEWSET-6G}"
# The only stage with a CPU quota, and it is not measured either: the nightly is CPU OCR plus a
# layout pass over the printings of one night, and the quota is what keeps it from taking the box
# from the rest of the run. Set it empty and the stage gets no CPUQuota at all.
POKOIN_DAILY_CPU_NEWSET="${POKOIN_DAILY_CPU_NEWSET-400%}"
# How many cards one night of the newset stage reads: the OCR work list holds about 14,000 cards and
# a night that read them all would run past the morning. 0 means no cut, so a night set to 0 would
# read the whole list. The stage passes it as --limit, and the same command line carries
# --skip-layout, which leaves the artwork-layout script out of the night until it logs in as the
# same database role as the other steps.
POKOIN_NEWSET_LIMIT="${POKOIN_NEWSET_LIMIT:-300}"
POKOIN_DAILY_MEM_CARDS="${POKOIN_DAILY_MEM_CARDS-6G}"
POKOIN_DAILY_MEM_PRICES="${POKOIN_DAILY_MEM_PRICES-2G}"
POKOIN_DAILY_MEM_SOLD="${POKOIN_DAILY_MEM_SOLD-8G}"
# Magic: measured 11.9G on 2026-12-02 in a 14G scope; lower it once the sold tool bounds its memory.
POKOIN_DAILY_MEM_SOLD_MAGIC="${POKOIN_DAILY_MEM_SOLD_MAGIC-14G}"
# Pokémon: not yet measured, same as sold. Its book is the largest of the night, so this stage is
# off until POKOIN_CT_SOLD_POKEMON_FROM names the first night it should write.
POKOIN_DAILY_MEM_SOLD_POKEMON="${POKOIN_DAILY_MEM_SOLD_POKEMON-8G}"
# The first day the nightly Pokémon stage may write, empty by default: Pokémon is written by the
# Oracle job, and this stage only takes over from the night it names. Set, it runs after sold and
# sold-magic with the same guards.
POKOIN_CT_SOLD_POKEMON_FROM="${POKOIN_CT_SOLD_POKEMON_FROM:-}"
# The games the sold graph replays in its own scope; magic is not in this list because it runs
# alone in the stage after it. An override set to empty keeps the list: skipping the sold replay
# is POKOIN_CT_SOLD=off, which skips both stages.
POKOIN_CT_SOLD_GAMES_FIRST="${POKOIN_CT_SOLD_GAMES_FIRST:-palworld,union_arena,cyberpunk,sorcery,vanguard,gundam,star_wars,digimon,dragon_ball_super,flesh_and_blood,lorcana,riftbound,one_piece,yugioh}"
# The newset binary of the nightly stage below, from the install that already carries the dump,
# the price cache and the sold tool. POKOIN_CT_DUMP_HOME names that install (deploy-cardtrader-
# dump.sh); with it unset the stage looks in the services path, and a binary that is not there
# leaves the stage skipped rather than failed.
if [[ -n "${POKOIN_CT_DUMP_HOME:-}" ]]; then
  POKOIN_NEWSET_BIN="${POKOIN_NEWSET_BIN:-$POKOIN_CT_DUMP_HOME/current/pokoin-newset}"
else
  POKOIN_NEWSET_BIN="${POKOIN_NEWSET_BIN:-/home/nez/services/pokoin-cardtrader/current/pokoin-newset}"
fi
run_stamp=$(date -u +%Y%m%dT%H%M%SZ)
# Per-run marker directory: the first action inside a scoped stage writes that stage's marker
# here, which is how the runner knows the scope actually started the command rather than
# systemd-run failing on its own. mktemp gives a name no earlier run can have left behind, so a
# stale marker of another run cannot be read as this one's. The marker decides one thing only:
# whether the stages after this one still run in a scope of their own. Removed only at the
# normal end of the script, once every stage and the dump have been waited for; a run ended by
# a signal leaves it, so a stage that was still running can be read afterwards. Empty when the
# run root is unusable, and then the stages run directly.
scope_dir=$(mktemp -d "$POKOIN_CATALOG_RUN_ROOT/.scopes.XXXXXX" 2>/dev/null) || scope_dir=""
# The stop state is a file, not only a variable, and it is named before the first stage runs:
# the dump is a subshell forked long before any handler can set a variable in its parent, so a
# variable there always reads 0 and the dump scope can still start behind the summary. Without
# a marker directory the run root carries it, under a name no other run shares. A run root
# nothing can be written to leaves the variable for this shell and nothing for the dump's.
if [[ -n "$scope_dir" ]]; then
  stop_file="$scope_dir/stopping"
else
  stop_file="$POKOIN_CATALOG_RUN_ROOT/.stopping.$run_stamp.$$"
fi
# Stages report only once they have finished, so an interrupted run never shows a
# stage that did not run as passed.
stage_args=()
dump_pid=""
# Recorded before the dump is started, and only when the dump is going to run in a scope: a
# signal can arrive in the window between `&` and dump_pid=$!, and a stage that runs directly
# has no unit for anyone to stop.
dump_unit=""
# The same unit name, kept for the sold stages: they ask systemd whether that scope is still
# active before they start. It outlives the wait on the dump, while dump_unit does not, so a
# signal arriving after the dump has been reaped never asks to stop a scope that is already gone.
dump_scope_unit=""
# Set by the wait on the dump's pid: the sold stages refuse to start without it.
dump_waited=0
# The stage that is running right now, so a signal can stop it: a scope is outside the
# unit, so `systemctl stop` of the unit no longer reaches it.
running_stage=""
running_unit=""
running_pid=""
# Decided by the probe before the first stage runs, and only ever downgraded.
daily_scope_mode=""
# This shell's copy of the stop state; the file is the copy the subshells see.
stopping=0
# Whether this shell has already printed the run-wide "no scopes" line, for the case where the
# marker directory itself cannot be written and so cannot carry that notice either.
scope_lost_announced=0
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
# Would the next stage run in a scope of its own? The dump names its unit with this same test,
# so a stage that is going to run directly is never asked of systemd afterwards.
use_scope() { [[ "$daily_scope_mode" == scope && -n "$scope_dir" ]] && ! scope_lost; }

# Is the listing dump still alive? The sold stages replay the books the dump writes, so they
# start only once it has finished — by this question and the wait that records it, never by an
# assumed duration. Two things must hold: this shell has waited for the dump's pid, and, when the
# dump ran in a scope of its own, systemd no longer calls that scope active (--collect retires it
# when the command exits, so a finished scope answers "inactive"). A dump that was refused before
# it started is not running either, and a stage that ran directly has no unit to ask about.
dump_running() {
  (( dump_waited )) || return 0
  [[ -n "$dump_scope_unit" ]] || return 1
  systemctl --user is-active --quiet "$dump_scope_unit" 2>/dev/null && return 0
  return 1
}

# Decide once per run whether scopes can be used at all: without systemd-run, or without a
# marker directory to tell a started stage from a failed scope, the stages run directly,
# bounded only by the unit, and say so once. POKOIN_DAILY_SCOPES=off forces that. Called from
# the main shell only, before the first stage and before the dump's unit name is recorded: the
# probe unit carries this run's stamp, so a second caller would ask for the same unit twice.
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
    echo "run-all-cardtrader-daily: stages run without their own scope (no marker directory, or systemd-run --user --scope unavailable)" >&2
  else
    daily_scope_mode=scope
  fi
  return 0
}

# A scoped stage that left no marker: systemd-run never started the command, or the marker
# could not be written. This run does not start a stage a second time, so the stage keeps the
# status it ended with and the stages after it go without their own scope. The flag directory
# is how a background call tells the main shell, and the stages after it, about that.
no_start_marker() {
  local first=0
  echo "run-all-cardtrader-daily: $1: no start marker (systemd-run status $2); the remaining stages run without their own scope" >&2
  daily_scope_mode=direct
  # The run-wide line belongs to the run, not to the stage that noticed. The flag directory is
  # how a background stage tells the main shell, and where it cannot be written (a full disk)
  # this shell's own record is the only thing left to go by.
  if [[ -n "$scope_dir" ]] && mkdir "$scope_dir/lost" 2>/dev/null; then
    first=1
  elif (( ! scope_lost_announced )); then
    first=1
  fi
  scope_lost_announced=1
  if (( first )); then
    echo "run-all-cardtrader-daily: stages run without their own scope (a stage scope wrote no marker)" >&2
  fi
  return 0
}

# Written as the first thing the stage process does, with its own pid (unchanged by the exec
# that follows), before it becomes the command with its arguments, environment and descriptors
# exactly as they were. The caller tells "the scope started" from "systemd-run failed" by the
# marker's existence; a marker that cannot be written costs only the scopes of the later
# stages, never a second start of this one.
# shellcheck disable=SC2016 # $$ and $1 expand inside the stage, when the wrapper runs, not here
scope_marker_script='printf %s "$$" >"$1" 2>/dev/null; shift; exec "$@"'

# POKOIN_DAILY_CPU_<STAGE> uppercased is how a stage asks for a CPU quota on its scope, and only a
# stage that names one ever gets `-p CPUQuota=`: the arguments of every other stage's systemd-run
# stay exactly what they were. Empty, or no such variable, means no quota.
stage_cpu_quota() {
  local var="POKOIN_DAILY_CPU_${1//-/_}"
  var="${var^^}"
  printf '%s' "${!var-}"
}

# run_stage <stage> <cap> -- <cmd> [args...]: start the stage's command exactly once, inside
# its own memory-capped scope while scope mode is in use, and return the status that command
# ended with, so a stage the kernel kills cannot reach the stages after it. No stage is ever
# started twice, in any mode and for any reason: the catalogue import, the price cache and the
# sold graph are not idempotent, and a second start does that work twice over while the first
# one's failure is still being reported. A scope is not inside the unit's cgroup, so an
# uncapped stage is a programming error: it is refused with status 2 and named.
# shellcheck disable=SC2317 # run_stage is invoked by every stage below.
run_stage() {
  local stage="$1" cap="$2" marker unit status=0 cpu_quota
  shift 2
  [[ "${1:-}" == "--" ]] && shift
  if [[ -z "$cap" ]]; then
    echo "run-all-cardtrader-daily: stage $stage has no memory cap; stage refused" >&2
    return 2
  fi
  if [[ "$$" != "$BASHPID" ]]; then
    # Called with `&` (the background dump): the main shell's handler is the one that stops
    # this stage and sends the summary, so this subshell must never run it a second time.
    trap - TERM INT
  fi
  marker="$(scope_marker_path "$stage")"
  # A stage that names a CPU quota adds it to the scope; an empty array adds nothing at all, so
  # the launch of every other stage is the same command it always was.
  cpu_quota="$(stage_cpu_quota "$stage")"
  local -a cpu_args=()
  [[ -n "$cpu_quota" ]] && cpu_args=(-p "CPUQuota=$cpu_quota")
  if use_scope; then
    unit="$(stage_unit "$stage")"
  else
    unit=""
  fi
  # Read immediately before the launch, and it is a file because a variable cannot reach this
  # subshell: the handler of the parent shell sets it while the dump is already on its way, and
  # a stage started behind the interrupted summary is a stage nobody reports on any more.
  if (( stopping )) || [[ -e "$stop_file" ]]; then
    echo "run-all-cardtrader-daily: $stage: not started, the run was interrupted" >&2
    return 143
  fi
  # Started as a job the script waits on, so a signal can stop it without first waiting for the
  # stage to finish on its own. In direct mode the job is the command itself; in the dump's
  # subshell the subshell becomes it, so the caller's $! is the pid to wait on. Note what a
  # background job of a non-interactive bash is: its stdin is /dev/null and it ignores SIGINT,
  # so a Ctrl-C at the terminal reaches a stage only through this unit's handler and its TERM.
  running_stage="$stage"
  running_unit="$unit"
  if [[ -z "$unit" ]]; then
    if [[ "$$" != "$BASHPID" ]]; then
      exec "$@"
    fi
    "$@" &
  else
    systemd-run --user --scope --quiet --collect --slice="$POKOIN_DAILY_SLICE" \
      --unit="$unit" -p MemoryMax="$cap" -p MemorySwapMax=0 "${cpu_args[@]}" -- \
      bash -c "$scope_marker_script" _ "$marker" "$@" &
  fi
  running_pid=$!
  wait "$running_pid"
  status=$?
  # The marker decides one thing only, and only for the stages that come after this one.
  if [[ -n "$unit" && ! -e "$marker" ]]; then no_start_marker "$stage" "$status"; fi
  # A kernel kill is what a cap looks like from here: name the stage and the MemoryMax it died
  # against, in scope mode. The status is recorded as any other stage's, and the scope itself
  # still ends failed.
  if (( status == 137 )); then
    if [[ -n "$unit" ]]; then
      echo "run-all-cardtrader-daily: $stage: killed (status 137; MemoryMax $cap)" >&2
    else
      echo "run-all-cardtrader-daily: $stage: killed (status 137)" >&2
    fi
  fi
  running_stage=""
  running_unit=""
  running_pid=""
  if [[ "$$" != "$BASHPID" ]]; then
    # Called with `&` (the background dump): this is the subshell bash recorded in $!.
    exit "$status"
  fi
  return "$status"
}

# The direct children of a pid. A stage that is a shell keeps a pending SIGTERM until its own
# child returns, so the children have to be signalled too for the stage to end.
# shellcheck disable=SC2317,SC2329 # reached only through the signal handler below
children_of() {
  local parent="$1" stat line child
  for stat in /proc/[0-9]*/stat; do
    [[ -r "$stat" ]] || continue
    line=$(<"$stat") || continue
    line=${line##*) }
    line=${line#* }
    if [[ "${line%% *}" == "$parent" ]]; then
      child=${stat#/proc/}
      printf '%s\n' "${child%%/*}"
    fi
  done
  return 0
}

# TERM a job, then its children, then what is below them. The parent is signalled before any
# child is, and the children are read twice: before the signal, because a job that has already
# exited has no children left to find (they were moved to init by then), and after it, because a
# stage that traps the signal keeps running and can fork on its way out. Nothing here waits for
# any of them: the handler has to reach the summary, and a stage that ends its own work on
# SIGTERM goes on its own.
# shellcheck disable=SC2317,SC2329 # reached only through the signal handler below
term_tree() {
  local pid="$1" child
  local -a before=() after=()
  mapfile -t before < <(children_of "$pid")
  kill "$pid" 2>/dev/null
  mapfile -t after < <(children_of "$pid")
  for child in "${before[@]}" "${after[@]}"; do term_tree "$child"; done
  return 0
}

# Ask systemd to end a scope, and only systemd can: a scope is outside the unit's cgroup. The
# request is --no-block, because waiting on it can eat the unit's own 90 s stop timeout before
# the interrupted summary goes out. A scope is registered a moment after systemd-run starts it,
# so a request that fails is made again, up to three times half a second apart. If it still
# fails the line says so, and the job kill in the handler is what ends the stage.
# shellcheck disable=SC2317,SC2329 # reached only through the signal handler below
stop_unit() {
  local stage="$1" unit="$2"
  [[ -n "$unit" ]] || return 0
  if systemctl --user stop --no-block "$unit" 2>/dev/null; then return 0; fi
  for _ in 1 2 3; do
    sleep 0.5
    if systemctl --user stop --no-block "$unit" 2>/dev/null; then return 0; fi
  done
  echo "run-all-cardtrader-daily: $stage: stopping scope $unit failed; killing the stage instead" >&2
  return 1
}

# `systemctl stop`, a timeout or a shutdown sends SIGTERM to the whole unit. Still send
# the summary, marked interrupted: the run killed at 06:44 UTC on 2026-10-15 sent nothing.
# Nothing here waits for a stage to end: the jobs are signalled, the scopes are asked, and both
# go on without this shell.
# shellcheck disable=SC2317,SC2329 # invoked by trap
on_signal() {
  local sig="$1" code="$2" pid
  # First, before anything is stopped or said: the stop state is a file, because a variable of
  # this shell cannot reach the dump's subshell, which was forked before any handler could set
  # one. From here on run_stage launches nothing, in any mode; a stage that had already reached
  # its systemd-run is stopped by the kill below, and a scope that outlived both by systemd.
  stopping=1
  { : >"$stop_file"; } 2>/dev/null
  trap - TERM INT
  # The jobs of this shell and their processes go first, scope mode and direct mode alike, so
  # nothing this script started survives it.
  for pid in $(jobs -p); do term_tree "$pid"; done
  # Then the scopes, which only systemd can end. The marker directory stays: this run did not
  # reach its normal end, and a stage that was still running can still be read there.
  stop_unit "$running_stage" "$running_unit"
  stop_unit dump "$dump_unit"
  echo "run-all-cardtrader-daily: stopped by SIG$sig" >&2
  notify "$code" --stage-result "interrupted=$code"
  exit "$code"
}

trap 'on_signal TERM 143' TERM
trap 'on_signal INT 130' INT

# Once, here, before the first stage that can run and before the dump's unit name is computed:
# the answer decides scope mode for every stage, and the probe unit carries this run's stamp, so
# no second caller could ask for it again.
probe_scopes

preflight_result=0
run_stage preflight "$POKOIN_DAILY_MEM_PREFLIGHT" -- bash scripts/cardtrader-daily-preflight.sh || preflight_result=$?
(( preflight_result == 0 )) || result=1
stage_args+=(--stage-result "preflight=$preflight_result")

catalog_result=0
run_stage catalog "$POKOIN_DAILY_MEM_CATALOG" -- node scripts/refresh-all-cardtrader-catalogues.cjs --apply || catalog_result=$?
(( catalog_result == 0 )) || result=1
stage_args+=(--stage-result "catalog=$catalog_result")
# Listing books: the Rust dump (docs/CARDTRADER_DAILY_DUMP.md) once installed,
# else the Python one. Both write listing-dump-status.json for the notifier. The scope unit is
# recorded before the start, because a signal can arrive in the window between `&` and
# dump_pid=$!, and only when the dump is going to run in a scope: a stage that runs directly has
# no unit, and naming one would send four doomed stop requests and print a failure that did not
# happen.
if use_scope; then
  dump_unit="$(stage_unit dump)"
  dump_scope_unit="$dump_unit"
fi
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
# The newset nightly: the printings the picture stages added today get their OCR rows, their
# artist names and their artwork layout here, in one run of `pokoin-newset nightly` with --apply,
# so nothing of this needs a manual step the morning after. The layout script is left out of that
# run by --skip-layout until it logs in as the same database role as the other steps, and its work
# list is still made and counted. Off by default and it says so, because it writes the catalog:
# POKOIN_NEWSET_STAGE=on opts in. The stage is skipped, not failed, when the binary is not
# installed, exactly as the cards stage below it. Its work lists, its OCR jsonl and one log per step
# land under the run root, in newset/.
newset_result=0
if [[ "${POKOIN_NEWSET_STAGE:-off}" != on ]]; then
  echo "run-all-cardtrader-daily: newset: skipped (POKOIN_NEWSET_STAGE=${POKOIN_NEWSET_STAGE:-off})" >&2
elif [[ ! -x "$POKOIN_NEWSET_BIN" ]]; then
  echo "run-all-cardtrader-daily: newset: skipped (not executable: $POKOIN_NEWSET_BIN)" >&2
else
  run_stage newset "$POKOIN_DAILY_MEM_NEWSET" -- "$POKOIN_NEWSET_BIN" nightly --run-root "$POKOIN_CATALOG_RUN_ROOT/newset" --repo "$PWD" --python "$AI_PYTHON" --device cpu --limit "${POKOIN_NEWSET_LIMIT:-300}" --skip-layout --apply || newset_result=$?
fi
(( newset_result == 0 )) || result=1
stage_args+=(--stage-result "newset=$newset_result")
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
# The wait is the guarantee the sold stages rely on; dump_scope_unit stays set so they can ask
# systemd to confirm it, and dump_pid/dump_unit go because nothing may signal a reaped job twice.
dump_waited=1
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
# "Sold graph"). Pokémon has its own Oracle job, which writes the days it owns; this runner joins
# it only when POKOIN_CT_SOLD_POKEMON_FROM names the first day this stage may write, and then it
# writes from that day on, the nights after it still replayed for the confirmations.
# POKOIN_CT_SOLD=off skips every sold stage.
# Magic gets a stage of its own because its replay needs the most memory (12.7M listings a night)
# and must not stop the other games; the Pokémon stage runs after both.
sold_result=0
sold_magic_result=0
# Empty until the stage is asked for: an unasked stage reports no status and changes no result.
sold_pokemon_result=""
if [[ "${POKOIN_CT_SOLD:-on}" != off ]]; then
  if dump_running; then
    # 125 is the status of a start request that was never carried out. Neither sold stage runs:
    # replaying the books while the dump is still writing them is the 2026-11-28 night again, and
    # no stage of this run is worth that to the dump.
    echo "run-all-cardtrader-daily: sold: the dump is still running; sold stages not started" >&2
    sold_result=125
    sold_magic_result=125
    [[ -z "$POKOIN_CT_SOLD_POKEMON_FROM" ]] || sold_pokemon_result=125
  elif [[ -f "$SOLD_BIN" && -x "$SOLD_BIN" ]]; then
    # Two stages, two scopes, two results: whatever the games replay ends with, the magic replay
    # is still started, and nothing runs after it but the notifier.
    run_stage sold "$POKOIN_DAILY_MEM_SOLD" -- "$SOLD_BIN" --game "$POKOIN_CT_SOLD_GAMES_FIRST" || sold_result=$?
    run_stage sold-magic "$POKOIN_DAILY_MEM_SOLD_MAGIC" -- "$SOLD_BIN" --game magic || sold_magic_result=$?
    if [[ -n "$POKOIN_CT_SOLD_POKEMON_FROM" ]]; then
      sold_pokemon_result=0
      # The tool parses its dates before it reads a book, so a bad value fails at once inside its
      # scope. The runner refuses it before it starts one: same answer, no unit, no cgroup, and
      # the line names the variable that was set wrong.
      if [[ ! "$POKOIN_CT_SOLD_POKEMON_FROM" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
        echo "run-all-cardtrader-daily: sold-pokemon: POKOIN_CT_SOLD_POKEMON_FROM is not YYYY-MM-DD: $POKOIN_CT_SOLD_POKEMON_FROM" >&2
        sold_pokemon_result=2
      else
        run_stage sold-pokemon "$POKOIN_DAILY_MEM_SOLD_POKEMON" -- \
          "$SOLD_BIN" --game pokemon --write-from "$POKOIN_CT_SOLD_POKEMON_FROM" || sold_pokemon_result=$?
      fi
    fi
  else
    echo "run-all-cardtrader-daily: sold: not executable: $SOLD_BIN" >&2
    echo "run-all-cardtrader-daily: sold-magic: not executable: $SOLD_BIN" >&2
    sold_result=127
    sold_magic_result=127
    [[ -z "$POKOIN_CT_SOLD_POKEMON_FROM" ]] || sold_pokemon_result=127
  fi
fi
(( sold_result == 0 )) || result=1
(( sold_magic_result == 0 )) || result=1
stage_args+=(--stage-result "sold=$sold_result")
stage_args+=(--stage-result "sold-magic=$sold_magic_result")
if [[ -n "$sold_pokemon_result" ]]; then
  (( sold_pokemon_result == 0 )) || result=1
  stage_args+=(--stage-result "sold-pokemon=$sold_pokemon_result")
fi
# Normal end: every stage and the dump has been waited for, so no marker is of any use now and
# the per-run directory goes. This is the only place they are removed: a run ended by a signal
# leaves them, so a stage that was still running when the unit went down can be read afterwards.
if [[ -n "$scope_dir" ]]; then
  rm -rf "$scope_dir"
else
  rm -f "$stop_file"
fi
notify "$result"
exit "$result"
