#!/usr/bin/env bash
# Tests the stage reporting and the SIGTERM summary of scripts/run-all-cardtrader-daily.sh
# with stub commands. Linux only (setsid). Run: bash scripts/run-all-cardtrader-daily.test.sh
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$tmp/bin" "$tmp/repo/scripts"
cp "$repo/scripts/run-all-cardtrader-daily.sh" "$repo/scripts/cardtrader-daily-paths.sh" "$tmp/repo/scripts/"
log="$tmp/calls.log"
# node: the catalogue stage; sleeps when NODE_SLEEP is set.
cat >"$tmp/bin/node" <<STUB
#!/usr/bin/env bash
echo "node \$*" >>"$log"
[[ -n "\${NODE_SLEEP:-}" ]] && sleep "\$NODE_SLEEP"
exit 0
STUB
# python3: logs the notifier call; other scripts succeed.
cat >"$tmp/bin/python3" <<STUB
#!/usr/bin/env bash
echo "python3 \$*" >>"$log"
exit 0
STUB
cat >"$tmp/bin/gpu-lease" <<'STUB'
#!/usr/bin/env bash
while [[ "$1" != "--" ]]; do shift; done
shift
exec "$@"
STUB
# The generic success stub: it logs that it ran, so a case can count how often a stage that
# uses it was started.
cat >"$tmp/bin/ok" <<STUB
#!/usr/bin/env bash
echo "ok" >>"$log"
exit 0
STUB
cat >"$tmp/bin/dump-fails" <<'STUB'
#!/usr/bin/env bash
exit 4
STUB
chmod +x "$tmp/bin/"*
export PATH="$tmp/bin:$PATH"
export POKOIN_GPU_LEASE="$tmp/bin/gpu-lease" POKOIN_AI_PYTHON="$tmp/bin/ok" POKOIN_CT_PRICE_BIN="$tmp/bin/ok" POKOIN_CT_SOLD_BIN="$tmp/bin/ok"
export POKOIN_CARD_REFRESH_BIN="$tmp/bin/ok"
export POKOIN_CATALOG_RUN_ROOT="$tmp/run"
# Cases 1 and 2 exercise the fallback: the stages run directly, without their own scope.
export POKOIN_DAILY_SCOPES=off

# 1. A full run whose dump fails reports every stage and exits 1.
POKOIN_CT_DUMP_BIN="$tmp/bin/dump-fails" bash "$tmp/repo/scripts/run-all-cardtrader-daily.sh" && fail "dump failure must exit 1"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
for want in "--exit-code 1" "catalog=0" "pictures=0" "picture-sync=0" "artwork=0" "cards=0" "dump=4" "prices=0" "sold=0"; do
  [[ "$notify_line" == *"$want"* ]] || fail "full run: missing $want in: $notify_line"
done
[[ "$notify_line" != *interrupted* ]] || fail "full run marked interrupted"

# 2. SIGTERM to the unit's processes during the catalogue stage: summary marked
#    interrupted, no stage reported as passed, exit 143.
: >"$log"
NODE_SLEEP=30 POKOIN_CT_DUMP_BIN="$tmp/bin/ok" setsid bash "$tmp/repo/scripts/run-all-cardtrader-daily.sh" &
pid=$!
for _ in $(seq 50); do grep -q '^node' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM -- "-$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "SIGTERM exit code $code, want 143"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" ]] || fail "no summary after SIGTERM"
[[ "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] || fail "SIGTERM summary: $notify_line"
[[ "$notify_line" != *"catalog="* ]] || fail "unfinished stage reported: $notify_line"

# --- SP-C001: every stage in its own memory-capped scope ----------------------
# Stub systemd-run logs its arguments and runs the command after `--`, so a test can see the
# unit name and cap each stage was started with; the systemctl stub logs the stop requests.
cat >"$tmp/bin/systemd-run" <<STUB
#!/usr/bin/env bash
echo "systemd-run \$*" >>"$log"
while [[ "\$#" -gt 1 && "\$1" != -- ]]; do shift; done
[[ "\$1" == -- ]] && shift
exec "\$@"
STUB
cat >"$tmp/bin/systemctl" <<STUB
#!/usr/bin/env bash
echo "systemctl \$*" >>"$log"
# The runner asks whether the dump's scope is still active before the sold stages start (with
# --user, like every other request). A scope is started with --collect, so once its command has
# exited the unit is gone: the answer here is "inactive" (non-zero) unless
# POKOIN_TEST_DUMP_ACTIVE says the dump scope is still there.
if [[ " \$* " == *" is-active "* ]]; then
  [[ "\${POKOIN_TEST_DUMP_ACTIVE:-}" == 1 && "\$*" == *pokoin-daily-dump-* ]] && exit 0
  exit 1
fi
exit 0
STUB
# The pictures/artwork interpreter: ARTWORK_EXIT makes the artwork stage die with that status.
cat >"$tmp/bin/ai-python" <<STUB
#!/usr/bin/env bash
echo "ai-python \$*" >>"$log"
[[ " \$* " == *match-refreshed-pokemon-artwork.py* ]] && [[ -n "\${ARTWORK_EXIT:-}" ]] && exit "\$ARTWORK_EXIT"
exit 0
STUB
# The listing dump the kernel kills: it dies on its own, before the runner waits for it.
cat >"$tmp/bin/dump-killed" <<STUB
#!/usr/bin/env bash
echo "dump start" >>"$log"
sleep "\${DUMP_SLEEP:-0.2}"
exit 137
STUB
for stage in cards prices; do
  printf '#!/usr/bin/env bash\necho "%s stage" >>"%s"\nexit 0\n' "$stage" "$log" >"$tmp/bin/say-$stage"
done
# The sold binary serves three stages, so its stub logs which one it was called for: --game magic
# is the magic stage, --game pokemon with a --write-from is the Pokémon stage and any other game
# list is the first one. SOLD_STAGE_EXIT makes only the games replay fail, to show the others still
# run.
cat >"$tmp/bin/say-sold" <<STUB
#!/usr/bin/env bash
if [[ "\$*" == "--game magic" ]]; then
  echo "sold-magic stage" >>"$log"
  exit "\${MAGIC_STAGE_EXIT:-0}"
fi
if [[ "\$*" == "--game pokemon --write-from "* ]]; then
  echo "sold-pokemon stage" >>"$log"
  exit "\${POKEMON_STAGE_EXIT:-0}"
fi
echo "sold stage" >>"$log"
exit "\${SOLD_STAGE_EXIT:-0}"
STUB
# The listing dump of the case that checks the stage order: it logs that it started and that it
# finished, and holds on for a moment in between. A runner that let the sold stages start without
# waiting for this job would have them logged before "dump end", so the order is proved and not
# timed.
cat >"$tmp/bin/say-dump" <<STUB
#!/usr/bin/env bash
echo "dump start" >>"$log"
sleep 0.4
echo "dump end" >>"$log"
exit 0
STUB
chmod +x "$tmp/bin/systemd-run" "$tmp/bin/systemctl" "$tmp/bin/ai-python" \
  "$tmp/bin/dump-killed" "$tmp/bin/say-cards" "$tmp/bin/say-prices" "$tmp/bin/say-sold" \
  "$tmp/bin/say-dump"
printf '#!/usr/bin/env bash\nexit 0\n' >"$tmp/bin/no-exec-price"
# The preflight stage runs scripts/cardtrader-daily-preflight.sh; a stub of it that logs lets a
# case count how often that stage was started.
printf '#!/usr/bin/env bash\necho "preflight ran" >>"%s"\nexit 0\n' "$log" \
  >"$tmp/repo/scripts/cardtrader-daily-preflight.sh"
# mktemp hook: POKOIN_TEST_SCOPES_RO=1 hands the runner a marker directory it cannot write to,
# so a scope runs its command but no marker ever appears there. That is what a full disk or a
# read-only run root looks like to the runner. Every other call is the real mktemp.
real_mktemp="$(command -v mktemp)"
cat >"$tmp/bin/mktemp" <<STUB
#!/usr/bin/env bash
if [[ -n "\${POKOIN_TEST_SCOPES_RO:-}" && "\$*" == *.scopes.XXXXXX ]]; then
  for template in "\$@"; do :; done
  dir="\${template%.XXXXXX}\$\$"
  mkdir -p "\$dir" && chmod 500 "\$dir" && printf '%s\n' "\$dir" && exit 0
  exit 1
fi
exec $real_mktemp "\$@"
STUB
chmod +x "$tmp/bin/mktemp"
# PATH for the "systemd-run is not installed" case: same stubs and host tools, no systemd-run.
mkdir -p "$tmp/bin-nosr"
cp -a "$tmp/bin/." "$tmp/bin-nosr/"
rm -f "$tmp/bin-nosr/systemd-run" "$tmp/bin-nosr/systemctl"
for tool in bash cat date dirname env git grep mkdir rm sed sleep true; do
  src="$(command -v "$tool" || true)"
  [[ -n "$src" ]] && ln -sf "$src" "$tmp/bin-nosr/$tool"
done
# Scope cases: every installed stage logs that it ran, so a case can prove it was reached.
stubs=(POKOIN_AI_PYTHON="$tmp/bin/ai-python" POKOIN_CT_DUMP_BIN="$tmp/bin/ok"
  POKOIN_CARD_REFRESH_BIN="$tmp/bin/say-cards" POKOIN_CT_PRICE_BIN="$tmp/bin/say-prices"
  POKOIN_CT_SOLD_BIN="$tmp/bin/say-sold")
scoped=(POKOIN_DAILY_SCOPES=on "${stubs[@]}")
runner="$tmp/repo/scripts/run-all-cardtrader-daily.sh"
# The games the sold stage replays in its own scope, in one argument, exactly as the script
# defaults them; magic is not in the list because it is the stage after it.
sold_games_first=palworld,union_arena,cyberpunk,sorcery,vanguard,gundam,star_wars,digimon,dragon_ball_super,flesh_and_blood,lorcana,riftbound,one_piece,yugioh
# The measured MemoryMax of each stage, as of 2026-12-04: peak + 25%, and magic at the 14G scope
# its 11.9G measurement was taken in.
stage_caps=("preflight 512M" "catalog 3G" "dump 5G" "pictures 512M" "picture-sync 384M"
  "artwork 4800M" "cards 6G" "prices 2G" "sold 8G" "sold-magic 14G")

# 3. Every stage is started through the helper, in its own capped scope, with the command
#    line (binaries, arguments, environment) it had before: one systemd-run line per stage.
#    The dump is waited for, confirmed finished, and only then may the sold stages start.
: >"$log"
# The earlier cases end on a signal and keep their marker directory: start from a clean run
# root so the assertion below is about this run.
rm -rf "$tmp/run"
code=0
# The dump of this case is the stub that logs its own end line, so the assertion below about the
# sold stages coming after it can be read from the log rather than guessed from a duration.
env "${scoped[@]}" POKOIN_CT_DUMP_BIN="$tmp/bin/say-dump" bash "$runner" >"$tmp/out" 2>"$tmp/err" || code=$?
scope_lines="$(grep -c -- '--unit=pokoin-daily-' "$log" || true)"
[[ "$scope_lines" == 10 ]] || fail "scoped run: want 10 scoped stages, got $scope_lines"
cap_re='-p MemoryMax=[0-9]+[MG] -p MemorySwapMax=0 --'
for pair in \
  "preflight|bash scripts/cardtrader-daily-preflight.sh" \
  "catalog|node scripts/refresh-all-cardtrader-catalogues.cjs --apply" \
  "dump|$tmp/bin/say-dump" \
  "pictures|$tmp/bin/gpu-lease run --mb 4000 --wait 14400 --name catalog-pictures -- $tmp/bin/ai-python scripts/refresh-all-cardtrader-pictures.py" \
  "picture-sync|python3 scripts/sync-catalog-pictures.py" \
  "artwork|$tmp/bin/ai-python scripts/match-refreshed-pokemon-artwork.py" \
  "cards|env DAILY=$tmp/run $tmp/bin/say-cards" \
  "prices|$tmp/bin/say-prices" \
  "sold|$tmp/bin/say-sold --game $sold_games_first" \
  "sold-magic|$tmp/bin/say-sold --game magic"; do
  stage="${pair%%|*}" want="${pair#*|}"
  line="$(grep -- "--unit=pokoin-daily-$stage-[0-9]\{8\}T[0-9]\{6\}Z " "$log" || true)"
  [[ "$(printf '%s\n' "$line" | grep -c .)" == 1 ]] || fail "scoped run: $stage started $line, want one scope"
  [[ "$line" == "systemd-run --user --scope --quiet --collect --slice=pokoin-daily.slice --unit=pokoin-daily-$stage-"* ]] \
    || fail "scoped run: $stage flags, slice or unit: $line"
  [[ "$line" =~ $cap_re ]] \
    || fail "scoped run: $stage has no MemoryMax cap before its command: $line"
  # The scope starts the marker wrapper, which execs into the stage: same binaries, same
  # arguments, same environment. The wrapper writes its own pid, so the runner can tell a
  # stage that began from a systemd-run that never started one.
  # shellcheck disable=SC2016 # the literal wrapper: its $$ and $1 expand inside the stage, not here
  [[ "$line" == *'-- bash -c printf %s "$$" >"$1" 2>/dev/null; shift; exec "$@" _ '* ]] \
    || fail "scoped run: $stage not started through the marker wrapper: $line"
  payload="${line#* -- bash -c }" payload="${payload#* _ }" payload="${payload#* }"
  [[ "$payload" == "$want" ]] || fail "scoped run: $stage command line changed: $line"
done
# Each of the ten stage commands ran exactly once in the whole run: no mode and no failure is
# allowed to start a stage a second time.
for once in "preflight ran" "node scripts/refresh-all-cardtrader-catalogues.cjs --apply" \
  "dump start" "dump end" "ai-python scripts/refresh-all-cardtrader-pictures.py" \
  "python3 scripts/sync-catalog-pictures.py" \
  "ai-python scripts/match-refreshed-pokemon-artwork.py" \
  "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  once_count="$(grep -Fxc "$once" "$log" || true)"
  [[ "$once_count" == 1 ]] || fail "scoped run: '$once' ran $once_count times, want exactly once"
done
# Every scope carries the measured MemoryMax of its own stage.
for pair in "${stage_caps[@]}"; do
  stage="${pair% *}" cap="${pair#* }"
  grep -q -- "--unit=pokoin-daily-$stage-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=$cap -p MemorySwapMax=0 -- " "$log" \
    || fail "caps: $stage not scoped with $cap: $(grep -- "--unit=pokoin-daily-$stage-" "$log")"
done
# The sold stages are the last two, in this order: the games replay, then magic alone.
prices_at="$(grep -n -- '--unit=pokoin-daily-prices-[0-9]' "$log" | head -1 | cut -d: -f1 || true)"
sold_at="$(grep -n -- '--unit=pokoin-daily-sold-[0-9]' "$log" | head -1 | cut -d: -f1 || true)"
magic_at="$(grep -n -- '--unit=pokoin-daily-sold-magic-[0-9]' "$log" | head -1 | cut -d: -f1 || true)"
[[ -n "$prices_at" && -n "$sold_at" && -n "$magic_at" \
  && "$prices_at" -lt "$sold_at" && "$sold_at" -lt "$magic_at" ]] \
  || fail "sold split: want prices, sold, sold-magic in that order (prices=$prices_at sold=$sold_at sold-magic=$magic_at)"
[[ "$(grep -c -- '--unit=pokoin-daily-sold-magic-' "$log")" == 1 ]] \
  || fail "sold split: the magic scope was started more than once"
# The dump is finished before the sold stages start, by the wait and not by a sleep: the stub's own
# end line comes before the first sold scope is started and before the first sold command runs, and
# the runner asked systemd about the dump's unit exactly once and took the answer.
dump_end_at="$(grep -nxF 'dump end' "$log" | head -1 | cut -d: -f1 || true)"
sold_gate_at="$(grep -n -- '--unit=pokoin-daily-sold-[0-9]' "$log" | head -1 | cut -d: -f1 || true)"
sold_ran_at="$(grep -nxF 'sold stage' "$log" | head -1 | cut -d: -f1 || true)"
[[ -n "$dump_end_at" && -n "$sold_gate_at" && -n "$sold_ran_at" \
  && "$dump_end_at" -lt "$sold_gate_at" && "$dump_end_at" -lt "$sold_ran_at" ]] \
  || fail "sold gate: want the dump finished before the first sold stage (dump end=$dump_end_at scope=$sold_gate_at ran=$sold_ran_at)"
grep -q '^systemctl --user is-active --quiet pokoin-daily-dump-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "sold gate: the dump's unit was never asked of systemd: $(grep '^systemctl' "$log")"
[[ "$(grep -c '^systemctl --user is-active' "$log")" == 1 ]] \
  || fail "sold gate: want one question about the dump's unit, got $(grep '^systemctl --user is-active' "$log")"
# Pokémon is the Oracle job's game: the games replay must never name it, or this runner and that job
# would write the same days twice. The nightly Pokémon stage is case 23's separate scope.
grep -q -- '--unit=pokoin-daily-sold-[0-9]' "$log" || fail "sold gate: no games replay to check"
games_line="$(grep -- '--unit=pokoin-daily-sold-[0-9]' "$log" | head -1)"
[[ "$games_line" != *"pokemon"* ]] \
  || fail "sold gate: the games replay names pokemon: $games_line"
[[ "$code" == 0 ]] || fail "scoped run: every stage passed but the runner exited $code"
grep -q 'cardtrader-daily-notify.py' "$log" || fail "scoped run: no summary"
grep -q -- '--exit-code' "$log" || fail "scoped run: summary without an exit code"
grep -q 'without their own scope' "$tmp/err" && fail "scoped run: fallback line printed with scopes in use"
# The probe is started the way a stage is, and the marker directory does not outlive the run.
probe_line="$(grep -- '--unit=pokoin-scope-probe-' "$log" || true)"
[[ "$probe_line" == *"--slice=pokoin-daily.slice"* && "$probe_line" == *"-p MemoryMax="* \
  && "$probe_line" == *"-p MemorySwapMax=0 -- true"* ]] || fail "probe: $probe_line"
[[ -z "$(find "$tmp/run" -maxdepth 1 -name '.scopes.*' 2>/dev/null)" ]] \
  || fail "scoped run: the marker directory survived the run"

# 4. Caps and slice come from the environment, and the gpu branch leases the same command.
: >"$log"
env "${scoped[@]}" POKOIN_DAILY_MEM_SOLD=1G POKOIN_DAILY_MEM_SOLD_MAGIC=2G \
  POKOIN_CT_SOLD_GAMES_FIRST=gundam,one_piece POKOIN_DAILY_SLICE=pokoin-odd.slice \
  POKOIN_ARTWORK_DEVICE=gpu bash "$runner" >/dev/null 2>&1 || true
grep -q -- '--slice=pokoin-odd.slice --unit=pokoin-daily-sold-.*-p MemoryMax=1G ' "$log" \
  || fail "override: sold not capped from POKOIN_DAILY_MEM_SOLD: $(grep -- '--unit=pokoin-daily-sold-' "$log")"
grep -q -- '--unit=pokoin-daily-sold-magic-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=2G ' "$log" \
  || fail "override: sold-magic not capped from POKOIN_DAILY_MEM_SOLD_MAGIC: $(grep -- '--unit=pokoin-daily-sold-magic-' "$log")"
grep -q -- '--unit=pokoin-daily-sold-[0-9]\{8\}.*--game gundam,one_piece$' "$log" \
  || fail "override: sold not replaying the games from POKOIN_CT_SOLD_GAMES_FIRST: $(grep -- '--unit=pokoin-daily-sold-' "$log")"
grep -q -- '--unit=pokoin-daily-sold-magic-[0-9]\{8\}.*--game magic$' "$log" \
  || fail "override: magic is still its own call: $(grep -- '--unit=pokoin-daily-sold-magic-' "$log")"
grep -q -- '--unit=pokoin-daily-artwork-.*--name catalog-artwork -- '"$tmp"'/bin/ai-python scripts/match-refreshed-pokemon-artwork.py' "$log" \
  || fail "gpu artwork: leased command not scoped as before: $(grep -- '--unit=pokoin-daily-artwork-' "$log")"

# 5. The artwork stage killed (137): the stages after it still run, the summary names it.
: >"$log"
code=0
env ARTWORK_EXIT=137 "${scoped[@]}" bash "$runner" >/dev/null 2>&1 || code=$?
(( code != 0 )) || fail "artwork 137: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"artwork=137"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "artwork 137: summary $notify_line"
[[ "$notify_line" == *"dump=0"* ]] || fail "artwork 137: the dump was not waited on: $notify_line"
for want in "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  grep -q "^$want$" "$log" || fail "artwork 137: stage after it never ran ($want)"
done

# 6. The background dump killed before the wait: its status is reported, the rest runs.
: >"$log"
code=0
env DUMP_SLEEP=0.2 "${scoped[@]}" POKOIN_CT_DUMP_BIN="$tmp/bin/dump-killed" \
  bash "$runner" >/dev/null 2>&1 || code=$?
(( code != 0 )) || fail "dump 137: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"dump=137"* ]] || fail "dump 137: summary $notify_line"
for want in "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  grep -q "^$want$" "$log" || fail "dump 137: stage after the wait never ran ($want)"
done

# 7. A missing or non-executable prices/sold binary fails its stage with 127; an unusable
#    SOLD_BIN fails both sold stages with it; the POKOIN_CT_SOLD=off switch still skips both
#    with 0.
for pair in "prices:POKOIN_CT_PRICE_BIN" "sold:POKOIN_CT_SOLD_BIN"; do
  stage="${pair%%:*}" var="${pair#*:}"
  : >"$log"
  for missing in "$tmp/bin/nope" "$tmp/bin/no-exec-price"; do
    code=0
    env "${scoped[@]}" "$var=$missing" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
    (( code != 0 )) || fail "$stage $missing: runner exited 0"
    notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
    [[ "$notify_line" == *"$stage=127"* ]] || fail "$stage $missing: summary $notify_line"
    [[ "$var" != POKOIN_CT_SOLD_BIN || "$notify_line" == *"sold-magic=127"* ]] \
      || fail "sold $missing: the magic half was not refused with 127 as well: $notify_line"
    grep -q "not executable: $missing" "$tmp/err" || fail "$stage $missing: nothing named the path"
    : >"$log"
  done
done
: >"$log"
env "${scoped[@]}" POKOIN_CT_SOLD_BIN="$tmp/bin/nope" POKOIN_CT_SOLD=off bash "$runner" >/dev/null 2>&1 || true
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=0"* && "$notify_line" == *"sold-magic=0"* ]] \
  || fail "POKOIN_CT_SOLD=off: summary $notify_line"
grep -q -- '--unit=pokoin-daily-sold-' "$log" && fail "POKOIN_CT_SOLD=off: sold was started anyway"

# 8. An empty cap is a programming error: the stage is refused with 2 and named, and the
#    stages after it still run.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_DAILY_MEM_CARDS= bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "empty cap: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"cards=2"* ]] || fail "empty cap: summary $notify_line"
grep -q 'stage cards has no memory cap' "$tmp/err" || fail "empty cap: cards not named on stderr"
grep -q -- '--unit=pokoin-daily-cards-' "$log" && fail "empty cap: cards was started uncapped"
for want in "prices stage" "sold stage" "sold-magic stage"; do
  grep -q "^$want$" "$log" || fail "empty cap: stage after cards never ran ($want)"
done

# 9. No systemd-run on PATH and no POKOIN_DAILY_SCOPES: one fallback line, stages run.
: >"$log"
env -u POKOIN_DAILY_SCOPES PATH="$tmp/bin-nosr" "${stubs[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || true
[[ "$(grep -c 'stages run without their own scope' "$tmp/err")" == 1 ]] \
  || fail "fallback: want one line on stderr, got $(grep -c 'stages run without their own scope' "$tmp/err")"
for want in "node scripts/refresh-all-cardtrader-catalogues.cjs --apply" "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  grep -qF "$want" "$log" || fail "fallback: stage never ran ($want)"
done
grep -q -- '--unit=' "$log" && fail "fallback: a scope was started without systemd-run"

# 10. SIGTERM while a scope is running: the handler asks systemd to stop that scope, then
#     sends the summary marked interrupted (the unit's stop no longer reaches the scope).
: >"$log"
NODE_SLEEP=30 setsid env "${scoped[@]}" bash "$runner" >/dev/null 2>&1 &
pid=$!
for _ in $(seq 50); do grep -q -- '--unit=pokoin-daily-catalog-' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM -- "-$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "scoped SIGTERM exit code $code, want 143"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "scoped SIGTERM summary: $notify_line"
[[ "$notify_line" != *"catalog="* ]] || fail "scoped SIGTERM: unfinished stage reported: $notify_line"
grep -q '^systemctl --user stop --no-block pokoin-daily-catalog-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "scoped SIGTERM: the running scope was not asked to stop without blocking: $(grep '^systemctl' "$log")"

# 11. systemd-run starts the probe but refuses a stage without running it: the stage is not
#     started again in another mode (nothing that imports, prices or replays runs twice), it is
#     recorded with the status systemd-run returned, and every later stage goes directly.
mkdir -p "$tmp/bin-sr-fail"
cat >"$tmp/bin-sr-fail/systemd-run" <<STUB
#!/usr/bin/env bash
if [[ "\$*" == *--unit=pokoin-scope-probe-* ]]; then
  while [[ "\$#" -gt 1 && "\$1" != -- ]]; do shift; done
  shift
  exec "\$@"
fi
echo "systemd-run refused \$*" >>"$log"
exit 9
STUB
cp -a "$tmp/bin/systemctl" "$tmp/bin-sr-fail/systemctl"
chmod +x "$tmp/bin-sr-fail/systemd-run"
: >"$log"
code=0
PATH="$tmp/bin-sr-fail:$PATH" env "${scoped[@]}" bash "$runner" >"$tmp/out" 2>"$tmp/err" || code=$?
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"preflight=9"* ]] \
  || fail "scope refused: the stage is not recorded with systemd-run's status: $notify_line"
(( code != 0 )) || fail "scope refused: runner exited 0 with a failed stage"
grep -q '^run-all-cardtrader-daily: preflight: no start marker (systemd-run status 9); the remaining stages run without their own scope$' "$tmp/err" \
  || fail "scope refused: the stage and the systemd-run status are not named: $(cat "$tmp/err")"
[[ "$(grep -c 'no start marker' "$tmp/err")" == 1 ]] \
  || fail "scope refused: want one stage line, got $(grep -c 'no start marker' "$tmp/err")"
[[ "$(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")" == 1 ]] \
  || fail "scope refused: want one run-wide line, got $(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")"
[[ "$(grep -c '^preflight ran$' "$log")" == 0 ]] \
  || fail "scope refused: the stage was started a second time, directly"
for want in "node scripts/refresh-all-cardtrader-catalogues.cjs --apply" "ok" \
  "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  [[ "$(grep -cxF "$want" "$log")" == 1 ]] || fail "scope refused: a later stage did not run exactly once ($want)"
done
[[ "$notify_line" == *"sold=0"* ]] || fail "scope refused: later stages not reported: $notify_line"
grep -q '^systemd-run --user' "$log" && fail "scope refused: a stage was scoped after the refusal"
[[ "$(grep -c '^systemd-run refused' "$log")" == 1 ]] \
  || fail "scope refused: a scope was attempted after the refusal: $(grep '^systemd-run' "$log")"

# 12. systemctl refuses the stop on every try: the failed stop is named, and the job the runner
#     started is signalled anyway. Only the runner is signalled, so this kill is the one thing
#     that can end the stage.
cat >"$tmp/bin/slow-cards" <<STUB
#!/usr/bin/env bash
echo "cards start" >>"$log"
trap 'echo "cards killed" >>"$log"; kill \$sleep_pid 2>/dev/null; exit 143' TERM
sleep 30 & sleep_pid=\$!
wait
STUB
mkdir -p "$tmp/bin-stop-fail"
printf '#!/usr/bin/env bash\necho "systemctl \$*" >>"%s"\nexit 1\n' "$log" >"$tmp/bin-stop-fail/systemctl"
chmod +x "$tmp/bin/slow-cards" "$tmp/bin-stop-fail/systemctl"
: >"$log"
setsid env PATH="$tmp/bin-stop-fail:$PATH" "${scoped[@]}" POKOIN_CARD_REFRESH_BIN="$tmp/bin/slow-cards" \
  bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 100); do grep -q '^cards start$' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "stop failure: runner exit $code, want 143"
grep -q '^run-all-cardtrader-daily: cards: stopping scope pokoin-daily-cards-[0-9]\{8\}T[0-9]\{6\}Z failed; killing the stage instead$' "$tmp/err" \
  || fail "stop failure: the failed systemctl stop is not reported: $(cat "$tmp/err")"
grep -q '^cards killed$' "$log" || fail "stop failure: the stage never saw the fallback SIGTERM"
grep -q 'ignored SIGTERM' "$tmp/err" && fail "stop failure: a stage that died on SIGTERM was reported as stubborn"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "stop failure: summary $notify_line"
[[ "$notify_line" != *"cards="* ]] || fail "stop failure: the unfinished stage was reported: $notify_line"

# 12b. A stage that swallows SIGTERM itself: the handler signals the job and its child processes,
#      so the child's death is what ends the stage. Nothing the script started survives it, and
#      the interrupted summary still goes out. The child is forked before the trap is installed:
#      a child of a shell that ignores a signal inherits that ignore and cannot be stopped.
cat >"$tmp/bin/stubborn-cards" <<STUB
#!/usr/bin/env bash
echo "stubborn start" >>"$log"
sleep 30 &
kid=\$!
echo "stubborn kid" >>"$log"
trap 'echo "stubborn swallowed a SIGTERM" >>"$log"' TERM
wait
echo "stubborn child gone: \$kid" >>"$log"
STUB
chmod +x "$tmp/bin/stubborn-cards"
: >"$log"
setsid env PATH="$tmp/bin-stop-fail:$PATH" "${scoped[@]}" POKOIN_CARD_REFRESH_BIN="$tmp/bin/stubborn-cards" \
  bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 100); do grep -q '^stubborn kid$' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "stubborn stage: runner exit $code, want 143"
grep -q '^stubborn swallowed a SIGTERM$' "$log" \
  || fail "stubborn stage: the stage was never signalled at all: $(cat "$log")"
# The child's death is what let the stage end: it never acted on the SIGTERM itself, and the
# handler waits for nothing and escalates to nothing.
for _ in $(seq 40); do grep -q '^stubborn child gone: ' "$log" 2>/dev/null && break; sleep 0.1; done
kid="$(sed -n 's/^stubborn child gone: //p' "$log" | head -1)"
[[ -n "$kid" ]] || fail "stubborn stage: the stage child was never signalled: $(cat "$log")"
kill -0 "$kid" 2>/dev/null && fail "stubborn stage: the stage child $kid outlived the runner"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"interrupted=143"* ]] || fail "stubborn stage: summary $notify_line"

# 13. SIGTERM while the background dump and a foreground stage both run: the handler stops
#     both scopes without waiting for either, and still sends the interrupted summary.
cat >"$tmp/bin/slow-ai" <<STUB
#!/usr/bin/env bash
echo "ai start \$*" >>"$log"
sleep 30
STUB
chmod +x "$tmp/bin/slow-ai"
: >"$log"
setsid env "${scoped[@]}" POKOIN_CT_DUMP_BIN="$tmp/bin/slow-ai" POKOIN_AI_PYTHON="$tmp/bin/slow-ai" \
  bash "$runner" >/dev/null 2>&1 &
pid=$!
for _ in $(seq 100); do grep -q -- '--unit=pokoin-daily-pictures-' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM -- "-$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "dump interrupted: runner exit $code, want 143"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "dump interrupted: summary $notify_line"
[[ "$notify_line" != *"dump="* ]] || fail "dump interrupted: the unfinished dump was reported: $notify_line"
grep -q '^systemctl --user stop --no-block pokoin-daily-dump-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "dump interrupted: the running dump scope was not stopped by its unit name: $(grep '^systemctl' "$log")"
grep -q '^systemctl --user stop --no-block pokoin-daily-pictures-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "dump interrupted: the running stage scope was not stopped: $(grep '^systemctl' "$log")"

# 14. A directory is not an executable stage binary: prices and sold fail with 127 and name
#     the path (the -x test alone is true for a directory), and a directory SOLD_BIN fails the
#     sold stage and the sold-magic stage alike.
for pair in "prices:POKOIN_CT_PRICE_BIN" "sold:POKOIN_CT_SOLD_BIN"; do
  stage="${pair%%:*}" var="${pair#*:}"
  : >"$log"
  code=0
  env "${scoped[@]}" "$var=$tmp/bin" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
  (( code != 0 )) || fail "$stage directory: runner exited 0"
  notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
  [[ "$notify_line" == *"$stage=127"* ]] || fail "$stage directory: summary $notify_line"
  [[ "$var" != POKOIN_CT_SOLD_BIN || "$notify_line" == *"sold-magic=127"* ]] \
    || fail "sold directory: the magic half was not refused with 127 as well: $notify_line"
  grep -q "not executable: $tmp/bin" "$tmp/err" || fail "$stage directory: nothing named the path: $(cat "$tmp/err")"
  grep -q -- "--unit=pokoin-daily-$stage-" "$log" && fail "$stage directory: a scope was started for it"
done

# 15. Scenario: SIGTERM arrives while only the background dump is still running (every stage up
#     to the dump wait has finished and the script is waiting on the dump alone). The handler
#     stops the dump's scope, signals the job, sends the interrupted summary and exits. The dump
#     command is started once in the whole log, and it is still started once after the script is
#     gone: a subshell that finds no marker must not start the stage again directly. The marker
#     directory, unlike a normal run, is left behind.
cat >"$tmp/bin/slow-dump" <<STUB
#!/usr/bin/env bash
echo "dump start" >>"$log"
sleep "\${DUMP_SLEEP:-30}"
echo "dump end" >>"$log"
STUB
chmod +x "$tmp/bin/slow-dump"
: >"$log"
setsid env "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run15" \
  POKOIN_CT_DUMP_BIN="$tmp/bin/slow-dump" bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 200); do grep -q '^cards stage$' "$log" 2>/dev/null && break; sleep 0.1; done
grep -q '^dump start$' "$log" || fail "dump only: the dump never started: $(cat "$log")"
grep -q '^cards stage$' "$log" || fail "dump only: the stages before the wait never finished: $(cat "$log")"
[[ "$(grep -c '^dump start$' "$log")" == 1 ]] || fail "dump only: the dump was started more than once already"
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "dump only: runner exit $code, want 143"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "dump only: summary $notify_line"
[[ "$notify_line" != *"dump="* ]] || fail "dump only: the unfinished dump was reported: $notify_line"
grep -q '^systemctl --user stop --no-block pokoin-daily-dump-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "dump only: the dump scope was not stopped without blocking: $(grep '^systemctl' "$log")"
sleep 2
dump_starts="$(grep -c '^dump start$' "$log")"
[[ "$dump_starts" == 1 ]] || fail "dump only: the dump command ran $dump_starts times, want exactly once"
grep -q '^dump end$' "$log" && fail "dump only: the dump outlived the interrupted run"
[[ -n "$(find "$tmp/run15" -maxdepth 1 -name '.scopes.*' 2>/dev/null)" ]] \
  || fail "dump only: the marker directory did not survive the interrupted run"

# 16. Scenario: a scope starts its command but writes no marker, because the marker directory
#     cannot be written (a full disk looks the same). Every stage command still runs exactly
#     once, the first scoped stage says so once with the status it returned, and the remaining
#     stages run without their own scope.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run16" POKOIN_TEST_SCOPES_RO=1 \
  bash "$runner" >"$tmp/out" 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "no marker: runner exited $code with every stage passing: $(cat "$tmp/err")"
grep -q '^run-all-cardtrader-daily: preflight: no start marker (systemd-run status 0); the remaining stages run without their own scope$' "$tmp/err" \
  || fail "no marker: the first scoped stage is not named with its status: $(cat "$tmp/err")"
[[ "$(grep -c 'no start marker' "$tmp/err")" == 1 ]] \
  || fail "no marker: want one stage line, got $(grep -c 'no start marker' "$tmp/err")"
[[ "$(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")" == 1 ]] \
  || fail "no marker: want one run-wide line, got $(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")"
[[ "$(grep -c -- '--unit=pokoin-daily-' "$log")" == 1 ]] \
  || fail "no marker: a later stage was still scoped: $(grep -- '--unit=pokoin-daily-' "$log")"
for once in "preflight ran" "node scripts/refresh-all-cardtrader-catalogues.cjs --apply" \
  "ok" "ai-python scripts/refresh-all-cardtrader-pictures.py" \
  "python3 scripts/sync-catalog-pictures.py" \
  "ai-python scripts/match-refreshed-pokemon-artwork.py" \
  "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  once_count="$(grep -Fxc "$once" "$log" || true)"
  [[ "$once_count" == 1 ]] || fail "no marker: '$once' ran $once_count times, want exactly once"
done
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"preflight=0"* && "$notify_line" == *"sold=0"* ]] \
  || fail "no marker: summary $notify_line"

# 17. The same stop without scopes: SIGTERM reaches only the runner, and the handler signals
#     every job of the shell with its own processes. A stage that ignores SIGTERM ends when its
#     child is signalled, so nothing started by the script survives the interrupted run.
: >"$log"
setsid env "${scoped[@]}" POKOIN_DAILY_SCOPES=off POKOIN_CARD_REFRESH_BIN="$tmp/bin/stubborn-cards" \
  bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 100); do grep -q '^stubborn kid$' "$log" 2>/dev/null && break; sleep 0.1; done
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "direct stop: runner exit $code, want 143"
for _ in $(seq 40); do grep -q '^stubborn child gone: ' "$log" 2>/dev/null && break; sleep 0.1; done
kid="$(sed -n 's/^stubborn child gone: //p' "$log" | head -1)"
[[ -n "$kid" ]] || fail "direct stop: the stage child was never signalled: $(cat "$log")"
kill -0 "$kid" 2>/dev/null && fail "direct stop: the stage child $kid outlived the runner"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "direct stop: summary $notify_line"
grep -q -- '--unit=' "$log" && fail "direct stop: a scope was started with POKOIN_DAILY_SCOPES=off"

# 18. Scenario: SIGTERM arrives in the window in which the dump's scope is being started. The
#     systemd-run below sleeps a second before it becomes the command, so the dump process does
#     not exist yet when the run is interrupted: the handler signals the job that is starting it
#     and the process that would become it, and the dump command never runs at all, not even
#     seconds later. The stop state is the first thing the handler writes, and it goes in the
#     marker directory so that a subshell forked before the handler could ever set a variable in
#     its parent can read it.
mkdir -p "$tmp/bin-sr-slow"
cat >"$tmp/bin-sr-slow/systemd-run" <<STUB
#!/usr/bin/env bash
echo "systemd-run \$*" >>"$log"
while [[ "\$#" -gt 1 && "\$1" != -- ]]; do shift; done
[[ "\$1" == -- ]] && shift
sleep "\${SR_SLEEP:-1}"
exec "\$@"
STUB
cp -a "$tmp/bin/systemctl" "$tmp/bin-sr-slow/systemctl"
chmod +x "$tmp/bin-sr-slow/systemd-run"
: >"$log"
rm -rf "$tmp/run18"
setsid env PATH="$tmp/bin-sr-slow:$PATH" "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run18" \
  POKOIN_CT_DUMP_BIN="$tmp/bin/slow-dump" bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 100); do grep -q -- '--unit=pokoin-daily-dump-' "$log" 2>/dev/null && break; sleep 0.05; done
grep -q -- '--unit=pokoin-daily-dump-' "$log" || fail "dump window: the dump scope was never requested: $(cat "$log")"
[[ "$(grep -c '^dump start$' "$log")" == 0 ]] || fail "dump window: the dump command ran before its scope had started"
sleep 0.2
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "dump window: runner exit $code, want 143"
sleep 3
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "dump window: summary $notify_line"
[[ "$(grep -c '^dump start$' "$log")" == 0 ]] \
  || fail "dump window: the dump command ran after the run was interrupted: $(cat "$log")"
grep -q '^dump end$' "$log" && fail "dump window: the dump outlived the interrupted run"
[[ "$(grep -c -- '--unit=pokoin-daily-dump-' "$log")" == 1 ]] \
  || fail "dump window: the dump scope was started more than once: $(grep -- '--unit=pokoin-daily-dump-' "$log")"
[[ "$notify_line" != *"dump="* ]] || fail "dump window: the dump was reported although it never ran: $notify_line"
[[ "$notify_line" != *"pictures="* ]] || fail "dump window: the stage running at the signal was reported: $notify_line"
mdir="$(find "$tmp/run18" -maxdepth 1 -type d -name '.scopes.*' 2>/dev/null | head -1)"
[[ -n "$mdir" && -e "$mdir/stopping" ]] \
  || fail "dump window: no marker directory carrying the stop file the subshells read (marker: ${mdir:-none})"

# 19. Scenario: the stages before the dump have no cap and are refused before anything was
#     probed. The probe runs once, in the main shell, before the first stage and before the
#     dump's unit name is computed, so the dump still gets its own scope and SIGTERM still stops
#     it by that name, and the probe unit of this run is asked for exactly once.
: >"$log"
rm -rf "$tmp/run19"
setsid env "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run19" POKOIN_CT_DUMP_BIN="$tmp/bin/slow-dump" \
  POKOIN_DAILY_MEM_PREFLIGHT= POKOIN_DAILY_MEM_CATALOG= bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 200); do grep -q '^dump start$' "$log" 2>/dev/null && break; sleep 0.1; done
grep -q '^dump start$' "$log" || fail "refused caps: the dump never ran: $(cat "$log")"
grep -q '^systemd-run --user.*--unit=pokoin-daily-dump-' "$log" \
  || fail "refused caps: the dump ran without its own scope: $(grep '^systemd-run' "$log")"
[[ "$(grep -c -- '--unit=pokoin-scope-probe-' "$log")" == 1 ]] \
  || fail "refused caps: the probe unit was asked for more than once: $(grep -c -- '--unit=pokoin-scope-probe-' "$log")"
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "refused caps: runner exit $code, want 143"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "refused caps: summary $notify_line"
[[ "$notify_line" == *"preflight=2"* && "$notify_line" == *"catalog=2"* ]] \
  || fail "refused caps: the uncapped stages are not both reported as refused: $notify_line"
[[ "$notify_line" != *"dump="* ]] || fail "refused caps: the unfinished dump was reported: $notify_line"
grep -q '^systemctl --user stop --no-block pokoin-daily-dump-[0-9]\{8\}T[0-9]\{6\}Z$' "$log" \
  || fail "refused caps: the dump scope was not stopped by its unit name: $(grep '^systemctl' "$log")"
# The refused stages were never started, so nothing that imports a catalogue ran.
grep -q '^preflight ran$' "$log" && fail "refused caps: preflight ran without a cap"
grep -q 'refresh-all-cardtrader-catalogues.cjs' "$log" && fail "refused caps: the catalogue import ran without a cap"
# The dump's unit is only named when the dump is going to run in a scope.
[[ "$(grep -c '^systemctl --user stop --no-block pokoin-daily-dump-' "$log")" == 1 ]] \
  || fail "refused caps: want one stop request for the dump: $(grep '^systemctl' "$log")"

# 20. Scenario: mktemp fails, so there is no marker directory. The run says once that the stages
#     go without their own scope, no stage is scoped, every stage command runs exactly once and
#     the run ends normally with no stop file left behind. A signal in the same situation writes
#     its stop file under the run root, under a name no other run shares.
mkdir -p "$tmp/bin-nomk"
printf '#!/usr/bin/env bash\necho "mktemp \$*" >>"%s"\nexit 1\n' "$log" >"$tmp/bin-nomk/mktemp"
chmod +x "$tmp/bin-nomk/mktemp"
: >"$log"
rm -rf "$tmp/run20" "$tmp/run20b"
code=0
PATH="$tmp/bin-nomk:$PATH" env "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run20" \
  bash "$runner" >"$tmp/out" 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "no marker dir: runner exited $code with every stage passing: $(cat "$tmp/err")"
grep -q '^mktemp ' "$log" || fail "no marker dir: mktemp was never asked"
[[ "$(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")" == 1 ]] \
  || fail "no marker dir: want one run-wide line, got $(grep -c '^run-all-cardtrader-daily: stages run without their own scope' "$tmp/err")"
grep -q 'no start marker' "$tmp/err" && fail "no marker dir: a marker was looked for although there is none"
grep -q -- '--unit=' "$log" && fail "no marker dir: a stage was scoped without a marker directory"
for once in "preflight ran" "node scripts/refresh-all-cardtrader-catalogues.cjs --apply" \
  "ok" "ai-python scripts/refresh-all-cardtrader-pictures.py" \
  "python3 scripts/sync-catalog-pictures.py" \
  "ai-python scripts/match-refreshed-pokemon-artwork.py" \
  "cards stage" "prices stage" "sold stage" "sold-magic stage"; do
  once_count="$(grep -Fxc "$once" "$log" || true)"
  [[ "$once_count" == 1 ]] || fail "no marker dir: '$once' ran $once_count times, want exactly once"
done
[[ -z "$(find "$tmp/run20" -maxdepth 1 -name '.stopping.*' 2>/dev/null)" ]] \
  || fail "no marker dir: the stop file survived a run that ended normally"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"preflight=0"* && "$notify_line" == *"sold=0"* ]] || fail "no marker dir: summary $notify_line"
# The same run interrupted while its dump runs directly: the stop file goes under the run root.
: >"$log"
setsid env PATH="$tmp/bin-nomk:$PATH" "${scoped[@]}" POKOIN_CATALOG_RUN_ROOT="$tmp/run20b" \
  POKOIN_CT_DUMP_BIN="$tmp/bin/slow-dump" bash "$runner" >/dev/null 2>"$tmp/err" &
pid=$!
for _ in $(seq 200); do grep -q '^dump start$' "$log" 2>/dev/null && break; sleep 0.1; done
grep -q '^dump start$' "$log" || fail "no marker dir, stop: the dump never ran: $(cat "$log")"
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[[ "$code" == 143 ]] || fail "no marker dir, stop: runner exit $code, want 143"
sleep 1
[[ "$(grep -c '^dump start$' "$log")" == 1 ]] \
  || fail "no marker dir, stop: the dump ran $(grep -c '^dump start$' "$log") times, want exactly once"
grep -q '^dump end$' "$log" && fail "no marker dir, stop: the dump outlived the interrupted run"
sfile="$(find "$tmp/run20b" -maxdepth 1 -name '.stopping.*' 2>/dev/null | head -1)"
[[ -n "$sfile" ]] || fail "no marker dir, stop: no stop file under the run root for the subshells to read"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log" || true)"
[[ -n "$notify_line" && "$notify_line" == *"--exit-code 143"* && "$notify_line" == *"interrupted=143"* ]] \
  || fail "no marker dir, stop: summary $notify_line"

# 21. The games replay killed by its cap: the line names the stage and the MemoryMax it died
#     against, the magic replay still runs in its own scope, the run is not a success and the
#     summary carries both stages. Magic killed the other way round leaves the games result
#     alone. Without a scope of its own the same line names no cap, because the stage had none.
: >"$log"
code=0
env SOLD_STAGE_EXIT=137 "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "sold 137: runner exited 0"
grep -q '^run-all-cardtrader-daily: sold: killed (status 137; MemoryMax 8G)$' "$tmp/err" \
  || fail "sold 137: the kill does not name the stage and its cap: $(cat "$tmp/err")"
grep -q '^sold-magic stage$' "$log" || fail "sold 137: the magic replay never ran: $(cat "$log")"
[[ "$(grep -cxF "sold stage" "$log")" == 1 ]] || fail "sold 137: the games replay ran more than once"
grep -q -- '--unit=pokoin-daily-sold-magic-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=14G ' "$log" \
  || fail "sold 137: the magic replay ran without its own scope: $(grep -- '--unit=pokoin-daily-sold-magic-' "$log")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=137"* && "$notify_line" == *"sold-magic=0"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "sold 137: summary $notify_line"
: >"$log"
code=0
env MAGIC_STAGE_EXIT=137 "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "sold-magic 137: runner exited 0"
grep -q '^run-all-cardtrader-daily: sold-magic: killed (status 137; MemoryMax 14G)$' "$tmp/err" \
  || fail "sold-magic 137: the kill does not name the stage and its cap: $(cat "$tmp/err")"
grep -q '^sold stage$' "$log" || fail "sold-magic 137: the games replay never ran"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=0"* && "$notify_line" == *"sold-magic=137"* ]] \
  || fail "sold-magic 137: summary $notify_line"
: >"$log"
code=0
env "${stubs[@]}" POKOIN_DAILY_SCOPES=off SOLD_STAGE_EXIT=137 bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "sold 137 direct: runner exited 0"
grep -q '^run-all-cardtrader-daily: sold: killed (status 137)$' "$tmp/err" \
  || fail "sold 137 direct: the line does not name the stage without a cap: $(cat "$tmp/err")"
grep -q 'MemoryMax' "$tmp/err" && fail "sold 137 direct: a cap was named for a stage that had none"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=137"* && "$notify_line" == *"sold-magic=0"* ]] \
  || fail "sold 137 direct: summary $notify_line"

# 22. The dump still alive when the sold stages would start: systemd calls the dump's scope active,
#     so neither sold command runs, both are refused with 125, the run says so once on stderr and
#     ends failed. Everything before the gate is untouched and the notifier still reports the run.
#     Without scopes there is no unit to ask about, so the sold stages start, and POKOIN_CT_SOLD=off
#     still skips both with 0 instead of refusing them.
: >"$log"
code=0
env POKOIN_TEST_DUMP_ACTIVE=1 "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "dump active: runner exited 0 with the dump still running"
[[ "$(grep -cxF 'run-all-cardtrader-daily: sold: the dump is still running; sold stages not started' "$tmp/err")" == 1 ]] \
  || fail "dump active: the line is not printed exactly once: $(cat "$tmp/err")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=125"* && "$notify_line" == *"sold-magic=125"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "dump active: summary $notify_line"
[[ "$(grep -c -- '--unit=pokoin-daily-sold' "$log")" == 0 ]] \
  || fail "dump active: a sold scope was started anyway: $(grep -- '--unit=pokoin-daily-sold' "$log")"
for no in "sold stage" "sold-magic stage"; do
  if grep -qxF "$no" "$log"; then fail "dump active: $no ran while the dump was still writing"; fi
done
grep -qxF 'prices stage' "$log" || fail "dump active: a stage before the sold ones did not run"
: >"$log"
env "${stubs[@]}" POKOIN_DAILY_SCOPES=off POKOIN_TEST_DUMP_ACTIVE=1 bash "$runner" >/dev/null 2>"$tmp/err" || true
if grep -q '^systemctl' "$log"; then
  fail "dump active direct: systemd was asked about a unit this run never made: $(grep '^systemctl' "$log")"
fi
for want in "sold stage" "sold-magic stage"; do
  grep -qxF "$want" "$log" || fail "dump active direct: $want never ran: $(cat "$log")"
done
if grep -q 'the dump is still running' "$tmp/err"; then
  fail "dump active direct: the gate refused a run whose dump had no scope"
fi
: >"$log"
env POKOIN_TEST_DUMP_ACTIVE=1 POKOIN_CT_SOLD=off "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || true
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=0"* && "$notify_line" == *"sold-magic=0"* ]] \
  || fail "dump active, sold off: the switch does not skip both stages: $notify_line"
if grep -q 'the dump is still running' "$tmp/err"; then
  fail "dump active, sold off: a skipped stage was refused as well: $(cat "$tmp/err")"
fi

# 23. POKOIN_CT_SOLD_POKEMON_FROM: empty by default, and then the run is exactly the one of case 3
#     (ten scopes, no sold-pokemon status). Set to a day, an eleventh scope runs the tool on Pokémon
#     with --write-from that day, after sold and sold-magic, and the summary carries its status.
: >"$log"
code=0
env "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "pokemon off by default: runner exited $code: $(cat "$tmp/err")"
[[ "$(grep -c -- '--unit=pokoin-daily-' "$log")" == 10 ]] \
  || fail "pokemon off by default: want 10 scoped stages, got $(grep -c -- '--unit=pokoin-daily-' "$log")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" != *"sold-pokemon"* ]] \
  || fail "pokemon off by default: the summary names a stage that never ran: $notify_line"
grep -q 'sold-pokemon' "$tmp/err" && fail "pokemon off by default: the run talks about a stage it was not asked for"
: >"$log"
code=0
env "${scoped[@]}" POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "pokemon stage: runner exited $code with every stage passing: $(cat "$tmp/err")"
[[ "$(grep -c -- '--unit=pokoin-daily-' "$log")" == 11 ]] \
  || fail "pokemon stage: want 11 scoped stages, got $(grep -c -- '--unit=pokoin-daily-' "$log")"
pokemon_line="$(grep -- '--unit=pokoin-daily-sold-pokemon-[0-9]\{8\}T[0-9]\{6\}Z ' "$log" || true)"
[[ "$(printf '%s\n' "$pokemon_line" | grep -c .)" == 1 ]] \
  || fail "pokemon stage: started $pokemon_line, want one scope"
[[ "$pokemon_line" == *"-p MemoryMax=8G -p MemorySwapMax=0 -- "* ]] \
  || fail "pokemon stage: not capped with the default 8G: $pokemon_line"
pokemon_payload="${pokemon_line#* -- bash -c }" pokemon_payload="${pokemon_payload#* _ }"
pokemon_payload="${pokemon_payload#* }"
[[ "$pokemon_payload" == "$tmp/bin/say-sold --game pokemon --write-from 2026-10-20" ]] \
  || fail "pokemon stage: command line: $pokemon_line"
[[ "$(grep -cxF "sold-pokemon stage" "$log")" == 1 ]] \
  || fail "pokemon stage: the replay ran $(grep -cxF "sold-pokemon stage" "$log") times, want exactly once"
# It is the last of the three: the games replay, then magic alone, then Pokémon from the day named.
games_at="$(grep -n -- '--unit=pokoin-daily-sold-[0-9]' "$log" | head -1 | cut -d: -f1)"
magic_at="$(grep -n -- '--unit=pokoin-daily-sold-magic-[0-9]' "$log" | head -1 | cut -d: -f1)"
pokemon_at="$(grep -n -- '--unit=pokoin-daily-sold-pokemon-[0-9]' "$log" | head -1 | cut -d: -f1)"
[[ -n "$games_at" && -n "$magic_at" && -n "$pokemon_at" \
  && "$games_at" -lt "$magic_at" && "$magic_at" -lt "$pokemon_at" ]] \
  || fail "pokemon stage: want sold, sold-magic, sold-pokemon in that order (sold=$games_at magic=$magic_at pokemon=$pokemon_at)"
for once in "sold stage" "sold-magic stage"; do
  [[ "$(grep -cxF "$once" "$log")" == 1 ]] \
    || fail "pokemon stage: '$once' ran $(grep -cxF "$once" "$log") times, want exactly once"
done
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold-pokemon=0"* && "$notify_line" == *"--exit-code 0"* ]] \
  || fail "pokemon stage: summary $notify_line"
# The cap comes from the environment like every other stage's.
: >"$log"
env "${scoped[@]}" POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 POKOIN_DAILY_MEM_SOLD_POKEMON=1G \
  bash "$runner" >/dev/null 2>&1 || true
grep -q -- '--unit=pokoin-daily-sold-pokemon-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=1G ' "$log" \
  || fail "pokemon cap: not capped from POKOIN_DAILY_MEM_SOLD_POKEMON: $(grep -- '--unit=pokoin-daily-sold-pokemon-' "$log")"

# 24. The ways the Pokémon stage can fail, and the two switches that keep it out of the run. An
#     empty cap is the programming error it is for every stage (2, named, nothing started); a value
#     that is not a day is refused before the binary starts and names the variable; the sold switch
#     and a live dump skip or refuse it with the other two; a kill of its own makes the run partial
#     exactly as the games replay does, and leaves the summary carrying it.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 POKOIN_DAILY_MEM_SOLD_POKEMON= \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "pokemon empty cap: runner exited 0"
grep -q 'stage sold-pokemon has no memory cap' "$tmp/err" \
  || fail "pokemon empty cap: the stage is not named on stderr: $(cat "$tmp/err")"
grep -q -- '--unit=pokoin-daily-sold-pokemon-' "$log" \
  && fail "pokemon empty cap: the stage was started uncapped"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold-pokemon=2"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "pokemon empty cap: summary $notify_line"
for once in "sold stage" "sold-magic stage"; do
  [[ "$(grep -cxF "$once" "$log")" == 1 ]] \
    || fail "pokemon empty cap: '$once' ran $(grep -cxF "$once" "$log") times, want exactly once"
done
for bad in yesterday 2026-10-2 20260102 "2026/10/20"; do
  : >"$log"
  code=0
  env "${scoped[@]}" POKOIN_CT_SOLD_POKEMON_FROM="$bad" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
  (( code != 0 )) || fail "pokemon bad day $bad: runner exited 0"
  [[ "$(grep -c "POKOIN_CT_SOLD_POKEMON_FROM is not YYYY-MM-DD: $bad" "$tmp/err")" == 1 ]] \
    || fail "pokemon bad day $bad: want one line naming the variable, got $(cat "$tmp/err")"
  grep -q -- '--unit=pokoin-daily-sold-pokemon-' "$log" \
    && fail "pokemon bad day $bad: the binary was started in a scope although the day is unusable"
  [[ "$(grep -cxF "sold-pokemon stage" "$log")" == 0 ]] \
    || fail "pokemon bad day $bad: the tool ran"
  notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
  [[ "$notify_line" == *"sold-pokemon=2"* && "$notify_line" == *"--exit-code 1"* ]] \
    || fail "pokemon bad day $bad: summary $notify_line"
  for once in "sold stage" "sold-magic stage"; do
    [[ "$(grep -cxF "$once" "$log")" == 1 ]] \
      || fail "pokemon bad day $bad: '$once' ran $(grep -cxF "$once" "$log") times, want exactly once"
  done
done
# POKOIN_CT_SOLD=off skips the whole sold family, and says nothing about a stage it was not run.
: >"$log"
env "${scoped[@]}" POKOIN_CT_SOLD=off POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 bash "$runner" >/dev/null 2>&1 || true
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=0"* && "$notify_line" != *"sold-pokemon"* ]] \
  || fail "pokemon with sold off: summary $notify_line"
grep -q -- '--unit=pokoin-daily-sold-' "$log" && fail "pokemon with sold off: a sold scope was started anyway"
# The dump gate and a missing binary cover it exactly as they cover the other two stages.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_TEST_DUMP_ACTIVE=1 POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 \
  bash "$runner" >/dev/null 2>&1 || code=$?
(( code != 0 )) || fail "pokemon, dump active: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold-pokemon=125"* ]] || fail "pokemon, dump active: summary $notify_line"
grep -q -- '--unit=pokoin-daily-sold-pokemon-' "$log" \
  && fail "pokemon, dump active: the stage ran while the dump was writing its books"
: >"$log"
code=0
env "${scoped[@]}" POKOIN_CT_SOLD_BIN="$tmp/bin/nope" POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 \
  bash "$runner" >/dev/null 2>&1 || code=$?
(( code != 0 )) || fail "pokemon, no binary: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold-pokemon=127"* && "$notify_line" == *"sold=127"* ]] \
  || fail "pokemon, no binary: summary $notify_line"
# Its own failure is the run's failure, and the cap it died against is named.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 POKEMON_STAGE_EXIT=137 \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "pokemon 137: runner exited 0"
grep -q '^run-all-cardtrader-daily: sold-pokemon: killed (status 137; MemoryMax 8G)$' "$tmp/err" \
  || fail "pokemon 137: the kill does not name the stage and its cap: $(cat "$tmp/err")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold=0"* && "$notify_line" == *"sold-magic=0"* && "$notify_line" == *"sold-pokemon=137"* \
  && "$notify_line" == *"--exit-code 1"* ]] || fail "pokemon 137: summary $notify_line"
# Without a scope of its own the same line names no cap, as for the other two stages.
: >"$log"
code=0
env "${stubs[@]}" POKOIN_DAILY_SCOPES=off POKOIN_CT_SOLD_POKEMON_FROM=2026-10-20 POKEMON_STAGE_EXIT=137 \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "pokemon 137 direct: runner exited 0"
grep -q '^run-all-cardtrader-daily: sold-pokemon: killed (status 137)$' "$tmp/err" \
  || fail "pokemon 137 direct: the line does not name the stage without a cap: $(cat "$tmp/err")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"sold-pokemon=137"* ]] || fail "pokemon 137 direct: summary $notify_line"
grep -q 'MemoryMax' "$tmp/err" && fail "pokemon 137 direct: a cap was named for a stage that had none"

# 25. SP-R011: the newset nightly stage. Off by default, and then the run is the run of case 3
#     (ten scopes, nothing started for newset) with the skip named on stderr. POKOIN_NEWSET_STAGE=on
#     and an installed binary start it once, in its own scope, with its memory cap and its CPU
#     quota, after the artwork stage and before the cards stage.
cat >"$tmp/bin/say-newset" <<STUB
#!/usr/bin/env bash
echo "newset nightly" >>"$log"
exit "\${NEWSET_STAGE_EXIT:-0}"
STUB
chmod +x "$tmp/bin/say-newset"
newset_env=(POKOIN_NEWSET_BIN="$tmp/bin/say-newset")
# 25a. Off: not started, the skip named, and the summary still carrying the stage as passed.
: >"$log"
code=0
env "${scoped[@]}" bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "newset off by default: runner exited $code: $(cat "$tmp/err")"
[[ "$(grep -c -- '--unit=pokoin-daily-' "$log")" == 10 ]] \
  || fail "newset off by default: want 10 scoped stages, got $(grep -c -- '--unit=pokoin-daily-' "$log")"
grep -q -- '--unit=pokoin-daily-newset-' "$log" && fail "newset off by default: a scope was started"
grep -qxF 'newset nightly' "$log" && fail "newset off by default: the binary ran"
grep -q '^run-all-cardtrader-daily: newset: skipped (POKOIN_NEWSET_STAGE=off)$' "$tmp/err" \
  || fail "newset off by default: the skip is not named: $(cat "$tmp/err")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"newset=0"* ]] || fail "newset off by default: summary $notify_line"
# 25b. On with a stub binary: one scope, capped and quota'd, between artwork and cards.
: >"$log"
code=0
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "newset on: runner exited $code with every stage passing: $(cat "$tmp/err")"
newset_line="$(grep -- '--unit=pokoin-daily-newset-[0-9]\{8\}T[0-9]\{6\}Z ' "$log" || true)"
[[ "$(printf '%s\n' "$newset_line" | grep -c .)" == 1 ]] \
  || fail "newset on: started $newset_line, want one scope"
[[ "$(grep -cxF 'newset nightly' "$log")" == 1 ]] \
  || fail "newset on: the binary ran $(grep -cxF 'newset nightly' "$log") times, want exactly once"
if grep -q 'newset: skipped' "$tmp/err"; then
  fail "newset on: an opted-in stage reported itself skipped: $(cat "$tmp/err")"
fi
# 25c. The flags of its scope: the default 6G cap, the default 400% quota, and nothing else new.
[[ "$newset_line" == "systemd-run --user --scope --quiet --collect --slice=pokoin-daily.slice --unit=pokoin-daily-newset-"* ]] \
  || fail "newset on: flags, slice or unit: $newset_line"
[[ "$newset_line" == *"-p MemoryMax=6G -p MemorySwapMax=0 -p CPUQuota=400% -- "* ]] \
  || fail "newset on: not capped at 6G with a 400% quota: $newset_line"
# shellcheck disable=SC2016 # the literal wrapper: its $$ and $1 expand inside the stage, not here
[[ "$newset_line" == *'-- bash -c printf %s "$$" >"$1" 2>/dev/null; shift; exec "$@" _ '* ]] \
  || fail "newset on: not started through the marker wrapper: $newset_line"
newset_payload="${newset_line#* -- bash -c }" newset_payload="${newset_payload#* _ }"
newset_payload="${newset_payload#* }"
[[ "$newset_payload" == "$tmp/bin/say-newset nightly --run-root $tmp/run/newset --repo $tmp/repo --python $tmp/bin/ai-python --device cpu --limit 300 --skip-layout --apply" ]] \
  || fail "newset on: command line: $newset_line"
# 25d. It sits after the artwork scope and before the cards scope, and the summary names it
#      between those two stages.
artwork_at="$(grep -n -- '--unit=pokoin-daily-artwork-[0-9]' "$log" | head -1 | cut -d: -f1)"
newset_at="$(grep -n -- '--unit=pokoin-daily-newset-[0-9]' "$log" | head -1 | cut -d: -f1)"
cards_at="$(grep -n -- '--unit=pokoin-daily-cards-[0-9]' "$log" | head -1 | cut -d: -f1)"
[[ -n "$artwork_at" && -n "$newset_at" && -n "$cards_at" \
  && "$artwork_at" -lt "$newset_at" && "$newset_at" -lt "$cards_at" ]] \
  || fail "newset on: want artwork, newset, cards in that order (artwork=$artwork_at newset=$newset_at cards=$cards_at)"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"--stage-result artwork=0 --stage-result newset=0 --stage-result cards=0"* ]] \
  || fail "newset on: the summary does not name it between artwork and cards: $notify_line"
# 25e. Both marks come from the environment like every other stage's, and a stage that names no
#      quota is launched with no CPUQuota at all.
: >"$log"
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on POKOIN_DAILY_MEM_NEWSET=1G \
  POKOIN_DAILY_CPU_NEWSET=200% bash "$runner" >/dev/null 2>&1 || true
grep -q -- '--unit=pokoin-daily-newset-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=1G -p MemorySwapMax=0 -p CPUQuota=200% -- ' "$log" \
  || fail "newset marks: not capped and quotted from the environment: $(grep -- '--unit=pokoin-daily-newset-' "$log")"
: >"$log"
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on POKOIN_DAILY_CPU_NEWSET= \
  bash "$runner" >/dev/null 2>&1 || true
grep -q -- '--unit=pokoin-daily-newset-[0-9]\{8\}T[0-9]\{6\}Z -p MemoryMax=6G -p MemorySwapMax=0 -- ' "$log" \
  || fail "newset no quota: an empty quota still reached the scope: $(grep -- '--unit=pokoin-daily-newset-' "$log")"
# 25f. An empty cap is the programming error it is for every stage: refused with 2 and named,
#      and the binary never started.
: >"$log"
code=0
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on POKOIN_DAILY_MEM_NEWSET= \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "newset empty cap: runner exited 0"
grep -q 'stage newset has no memory cap' "$tmp/err" \
  || fail "newset empty cap: the stage is not named on stderr: $(cat "$tmp/err")"
grep -q -- '--unit=pokoin-daily-newset-' "$log" && fail "newset empty cap: the stage was started uncapped"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"newset=2"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "newset empty cap: summary $notify_line"
# 25g. A binary that is not there skips the stage instead of failing the run, and names the path.
: >"$log"
code=0
env "${scoped[@]}" POKOIN_NEWSET_STAGE=on POKOIN_NEWSET_BIN="$tmp/bin/nope" \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
[[ "$code" == 0 ]] || fail "newset no binary: runner exited $code: $(cat "$tmp/err")"
grep -q -- '--unit=pokoin-daily-newset-' "$log" && fail "newset no binary: a scope was started"
grep -q "newset: skipped (not executable: $tmp/bin/nope)" "$tmp/err" \
  || fail "newset no binary: the path is not named: $(cat "$tmp/err")"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"newset=0"* ]] || fail "newset no binary: summary $notify_line"
# 25h. Its own failure is the run's failure, and a kill names the cap it died against.
: >"$log"
code=0
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on NEWSET_STAGE_EXIT=3 \
  bash "$runner" >/dev/null 2>&1 || code=$?
(( code != 0 )) || fail "newset fails: runner exited 0"
notify_line="$(grep 'cardtrader-daily-notify.py' "$log")"
[[ "$notify_line" == *"newset=3"* && "$notify_line" == *"--exit-code 1"* ]] \
  || fail "newset fails: summary $notify_line"
: >"$log"
code=0
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on NEWSET_STAGE_EXIT=137 \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "newset 137: runner exited 0"
grep -q '^run-all-cardtrader-daily: newset: killed (status 137; MemoryMax 6G)$' "$tmp/err" \
  || fail "newset 137: the kill does not name the stage and its cap: $(cat "$tmp/err")"
# In direct mode the same stage runs without a scope and the same line names no cap.
: >"$log"
code=0
env "${stubs[@]}" "${newset_env[@]}" POKOIN_DAILY_SCOPES=off POKOIN_NEWSET_STAGE=on NEWSET_STAGE_EXIT=137 \
  bash "$runner" >/dev/null 2>"$tmp/err" || code=$?
(( code != 0 )) || fail "newset 137 direct: runner exited 0"
grep -q '^run-all-cardtrader-daily: newset: killed (status 137)$' "$tmp/err" \
  || fail "newset 137 direct: the line does not name the stage without a cap: $(cat "$tmp/err")"
# 25i. No other stage gained a quota: every scope of a run that was not asked for one is started
#      with the memory cap and the swap rule and nothing between them and the command.
: >"$log"
env "${scoped[@]}" bash "$runner" >/dev/null 2>&1 || true
[[ "$(grep -- '--unit=pokoin-daily-' "$log" | grep -c -- '-p MemorySwapMax=0 -- ')" == 10 ]] \
  || fail "cpu quota: a stage other than newset carries one: $(grep -- '--unit=pokoin-daily-' "$log" | grep -c -- '-p MemorySwapMax=0 -- ') of 10"
grep -q 'CPUQuota' "$log" && fail "cpu quota: CPUQuota reached a run that never opted in"
# 25j. The night's card cut comes from the environment like every other mark of the stage:
#      POKOIN_NEWSET_LIMIT=5 reaches the command line between --device and --skip-layout, and the
#      layout script is left out just the same.
: >"$log"
env "${scoped[@]}" "${newset_env[@]}" POKOIN_NEWSET_STAGE=on POKOIN_NEWSET_LIMIT=5 \
  bash "$runner" >/dev/null 2>&1 || true
newset_line="$(grep -- '--unit=pokoin-daily-newset-[0-9]\{8\}T[0-9]\{6\}Z ' "$log" || true)"
[[ "$newset_line" == *"--device cpu --limit 5 --skip-layout --apply"* ]] \
  || fail "newset limit: the cut does not reach the command line: $newset_line"

echo "run-all-cardtrader-daily: ok"
