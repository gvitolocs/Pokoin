#!/usr/bin/env bash
# Installs pokoin-ops pieces on nezopt as user units (no sudo). Each step is a host
# change that needs Giuseppe's OK first (docs/BACKUPS_AND_ALERTS.md).
#
#   scripts/backup/install-ops-nezopt.sh alerts          # notify@, OnFailure for all services, dead-man drop-ins, sentinel
#   scripts/backup/install-ops-nezopt.sh slot-cap        # writer max_slot_wal_keep_size = 50GB (reload only)
#   scripts/backup/install-ops-nezopt.sh backups         # nightly pg_dump, wal-g mirror, monthly restore tests
#   scripts/backup/install-ops-nezopt.sh pi-follow       # Pi offline = skip; pi-health; Pi notify hook; Pi CDN tunnel
#   scripts/backup/install-ops-nezopt.sh pi-hooks-live   # after the Pi hooks run: sync/video timers become hourly backstops
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
ops="$repo/deploy/ops/nezopt-user"
bin="${POKOIN_OPS_DIST:-$HOME/pokoin-deploy/pokoin-ops}/x86_64/pokoin-ops"
units="$HOME/.config/systemd/user"
cfg="$HOME/.config/pokoin"
die() { echo "install-ops-nezopt: $*" >&2; exit 1; }
say() { echo "== $*"; }

# shellcheck source=scripts/backup/install-ops-lib.sh
source "$repo/scripts/backup/install-ops-lib.sh"

# Every installed file goes through a private staging directory (mktemp -d, mode 0700, under $HOME, removed
# when the script ends): its sha256 is taken from the source, the copy is verified against it, and install
# runs only on the verified copy. Staged files are never executed.
stage=""
stage_n=0
stage_close() { [[ -z "$stage" ]] || rm -rf -- "$stage"; }
stage_open() {
  stage="$(mktemp -d "$HOME/.pokoin-stage.XXXXXXXX")"
  trap stage_close EXIT
}
vinstall() { # the arguments of install(1): [-D] -m MODE SOURCE... DEST
  local -a opts=() files=() staged=()
  local dest d f want
  while [[ $# -gt 1 ]]; do
    case "$1" in
      -D) opts+=("$1"); shift ;;
      -m) opts+=("$1" "$2"); shift 2 ;;
      *) files+=("$1"); shift ;;
    esac
  done
  dest="$1"
  [[ -n "$stage" ]] || stage_open
  stage_n=$((stage_n + 1))
  d="$stage/$stage_n"
  mkdir -p "$d"
  for f in "${files[@]}"; do
    want="$(sha256sum "$f" | cut -d' ' -f1)"
    cp "$f" "$d/$(basename "$f")"
    verify_staged "$d" "$(basename "$f")=$want" || die "install refused (see above); $(basename "$f") was not installed"
    staged+=("$d/$(basename "$f")")
  done
  install "${opts[@]}" "${staged[@]}" "$dest"
}

install_bin() {
  [[ -x "$bin" ]] || die "build first: scripts/backup/build-pokoin-ops.sh"
  # The host must have a mail sender and recipient configured (shell test of the key names; no value is printed).
  mail_keys_check || die "install refused: the mail config is incomplete (see above); nothing was installed"
  vinstall -D -m 755 "$bin" "$HOME/.local/bin/pokoin-ops"
  "$HOME/.local/bin/pokoin-ops" --version
}

dropin() { # unit
  vinstall -D -m 644 "$ops/$1.d-alerts.conf" "$units/$1.d/alerts.conf"
}

# Makes POKOIN_SENTINEL_IMMEDIATE in the host's alerts.env match writer-run keys, so a writer that differs from its
# record is mailed at once. The line is found the way tools/pokoin-ops/src/env.rs reads it (first one wins, optional
# "export ", optional matching quotes). Unset, or an empty value (an empty regex matches every key), already mails every
# critical finding at once. Prints one line naming the case; never the file, a line of it, or a value.
writer_run_immediate() {
  local f="$cfg/alerts.env" bak="$cfg/alerts.env.before-writer-run" add='|^writer-run\.'
  local re='^([[:space:]]*(export[[:space:]]+)?POKOIN_SENTINEL_IMMEDIATE[[:space:]]*=)(.*)$'
  local line n=0 hit=0 v lead trail q inner tmp mode
  [[ -f "$f" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    n=$((n + 1))
    if [[ $line =~ $re ]]; then hit=$n; v="${BASH_REMATCH[3]}"; break; fi
  done <"$f"
  if ((!hit)); then
    say "alerts.env: POKOIN_SENTINEL_IMMEDIATE is not set, so every critical finding is already mailed at once; unchanged"
    return 0
  fi
  lead="${v%%[![:space:]]*}"
  trail="${v##*[![:space:]]}"
  v="${v#"$lead"}"
  v="${v%"$trail"}"
  if [[ -z "$v" ]]; then
    say "alerts.env: POKOIN_SENTINEL_IMMEDIATE is empty, so every critical finding is already mailed at once; unchanged"
    return 0
  fi
  if [[ "$v" == *writer-run* ]]; then
    say "alerts.env: POKOIN_SENTINEL_IMMEDIATE already names writer-run; unchanged"
    return 0
  fi
  q=""
  inner="$v"
  if [[ ${#v} -ge 2 && ( ( "${v:0:1}" == '"' && "${v: -1}" == '"' ) || ( "${v:0:1}" == "'" && "${v: -1}" == "'" ) ) ]]; then
    q="${v:0:1}"
    inner="${v:1:${#v}-2}"
  fi
  tmp="$(mktemp "$cfg/.alerts.env.XXXXXXXX")"
  mode="$(stat -c %a "$f")"
  n=0
  while IFS= read -r line || [[ -n "$line" ]]; do
    n=$((n + 1))
    if ((n == hit)); then
      line="${line%"$v$trail"}${q}${inner}${add}${q}${trail}"
    fi
    printf '%s\n' "$line"
  done <"$f" >"$tmp"
  # A file that did not end in a newline keeps no extra one.
  if [[ -n "$(tail -c1 "$f")" ]]; then truncate -s -1 "$tmp"; fi
  chmod "$mode" "$tmp"
  if [[ ! -e "$bak" ]]; then
    ( umask 077; cat "$f" >"$bak" )
    chmod 600 "$bak"
  fi
  mv -f "$tmp" "$f"
  say "alerts.env: POKOIN_SENTINEL_IMMEDIATE now also matches writer-run keys; the old file is $bak"
}

alerts() {
  install_bin
  mkdir -p "$cfg"
  if [[ ! -f "$cfg/alerts.env" ]]; then
    ( umask 077; printf 'POKOIN_HC_PING_KEY=\nPOKOIN_HC_SLUG_PREFIX=nezopt-\n' >"$cfg/alerts.env" )
    say "wrote $cfg/alerts.env; add the healthchecks ping key when the project exists"
  fi
  vinstall -m 644 "$ops/pokoin-notify@.service" "$ops/pokoin-sentinel.service" "$ops/pokoin-sentinel.timer" "$ops/pokoin-digest.service" "$ops/pokoin-digest.timer" "$units/"
  # OnFailure for every user service, the notifier's recursion guard, and the uptime-mail opt-out.
  vinstall -D -m 644 "$ops/service.d-90-alert.conf" "$units/service.d/90-alert.conf"
  vinstall -D -m 644 "$ops/pokoin-notify@.service.d-90-alert.conf" "$units/pokoin-notify@.service.d/90-alert.conf"
  vinstall -D -m 644 "$ops/pokoin-uptime-mail.service.d-90-alert.conf" "$units/pokoin-uptime-mail.service.d/90-alert.conf"
  vinstall -D -m 644 "$ops/pokoin-digest.service.d-90-alert.conf" "$units/pokoin-digest.service.d/90-alert.conf"
  if [[ ! -f "$cfg/expected-active.txt" ]]; then
    vinstall -m 644 "$ops/expected-active.txt.example" "$cfg/expected-active.txt"
    say "wrote $cfg/expected-active.txt (units/containers the sentinel expects to be running)"
  fi
  # The writer record is the repo's file, so a host copy is always replaced, never kept.
  vinstall -m 644 "$ops/writer-postgres.expected.json" "$cfg/writer-postgres.expected.json"
  say "wrote $cfg/writer-postgres.expected.json (the recorded docker run of the writer container)"
  writer_run_immediate
  for u in pokoin-all-cardtrader-daily.service pokoin-site-map-refresh.service pokoin-overflow-sync.service \
           pokoin-shipping-rates-sync.service pokoin-uptime-mail.service; do
    dropin "$u"
  done
  systemctl --user daemon-reload
  "$HOME/.local/bin/pokoin-ops" sentinel --role nezopt --dry-run
  systemctl --user enable --now pokoin-sentinel.timer pokoin-digest.timer
  systemctl --user list-timers pokoin-sentinel.timer pokoin-digest.timer --no-pager
}

slot_cap() {
  local c=pokoin-marketplace-postgres-15t
  q() { docker exec "$c" psql -X -q -At -U pokoin_marketplace -d pokoin_marketplace -c "$1"; }
  [[ "$(q 'select pg_is_in_recovery()')" == f ]] || die "$c is not the writer"
  q "alter system set max_slot_wal_keep_size = '50GB'"
  q "select pg_reload_conf()" >/dev/null
  sleep 1
  echo "max_slot_wal_keep_size = $(q 'show max_slot_wal_keep_size')"
  q "select slot_name, active, wal_status, safe_wal_size from pg_replication_slots"
}

backups() {
  install_bin
  [[ -f "$cfg/backup.env" ]] || die "create $cfg/backup.env first (deploy/ops/nezopt-user/backup.env.example)"
  chmod 600 "$cfg/backup.env"
  set -a; . "$cfg/backup.env"; set +a
  mountpoint -q "${POKOIN_BACKUP_REQUIRE_MOUNT:-/home/nez/mnt/mybook}" || die "mybook is not mounted"
  [[ -f "$cfg/backup-age.key" ]] || "$HOME/.local/bin/pokoin-ops" backup keygen
  mkdir -p "$POKOIN_BACKUP_DIR/dumps"
  ssh -o BatchMode=yes pi-home true || die "nezopt cannot ssh to pi-home"
  for f in pokoin-pgdump.service pokoin-pgdump.timer pokoin-backup-mirror.service pokoin-backup-mirror.timer \
           pokoin-restore-test.service pokoin-restore-test.timer \
           pokoin-restore-verify.service pokoin-restore-verify.timer; do
    vinstall -m 644 "$ops/$f" "$units/"
  done
  systemctl --user daemon-reload
  systemctl --user enable --now pokoin-pgdump.timer
  if [[ -x "${POKOIN_WALG:-$HOME/.local/bin/wal-g}" && -f "${POKOIN_WALG_MIRROR_ENV:-$cfg/walg-mirror.env}" ]]; then
    # restore-test runs backup verify too, so the verify-only timer stays off: one restore test a week.
    systemctl --user enable --now pokoin-backup-mirror.timer pokoin-restore-test.timer
  else
    say "wal-g mirror not configured yet: pokoin-backup-mirror and pokoin-restore-test stay disabled"
    systemctl --user enable --now pokoin-restore-verify.timer
  fi
  systemctl --user list-timers 'pokoin-pgdump*' 'pokoin-backup-mirror*' 'pokoin-restore-test*' 'pokoin-restore-verify*' --no-pager
}

# Units that need the Pi: they skip while it is offline (ExecCondition), and pokoin-pi-health
# (POKOIN_PI_UNITS / POKOIN_PI_CATCHUP_UNITS in pi.rs) starts them again when it is back.
# Their restarts back off to 5 min (70-backoff.conf).
PI_UNITS=(pokoin-overflow-sync.service poko-video-mirror.service pokoin-scan-pi-tunnel.service
          pokoin-honcho-pi-tunnel.service tcgprices-pi-reader-tunnel.service pokoin-pi-cdn-tunnel.service)

pi_follow() {
  install_bin
  vinstall -m 755 "$ops/pokoin-pi-up" "$ops/pokoin-pi-hook" "$HOME/.local/bin/"
  vinstall -m 644 "$ops/pokoin-pi-health.service" "$ops/pokoin-pi-health.timer" "$ops/pokoin-pi-cdn-tunnel.service" \
    "$ops/poko-video-mirror.service" "$ops/poko-video-mirror.timer" "$units/"
  for u in "${PI_UNITS[@]}"; do
    vinstall -D -m 644 "$ops/pi-dependent.d-60-pi-up.conf" "$units/$u.d/60-pi-up.conf"
    vinstall -D -m 644 "$ops/pi-dependent.d-70-backoff.conf" "$units/$u.d/70-backoff.conf"
  done
  # The sync script and manifest copies the units run (also rewrites the sync unit and timer).
  "$repo/scripts/nezopt-k3s.sh" install
  systemctl --user daemon-reload
  "$HOME/.local/bin/pokoin-ops" pi-health
  systemctl --user enable --now pokoin-pi-health.timer pokoin-pi-cdn-tunnel.service
  systemctl --user restart poko-video-mirror.timer
  say "next: the Pi side (scripts/install-pi-overflow-notify.sh, owner OK), then: $0 pi-hooks-live"
}

pi_hooks_live() {
  local t
  for t in pokoin-overflow-sync.timer poko-video-mirror.timer; do
    vinstall -D -m 644 "$ops/pi-hooks-live.timer.d-50-backstop.conf" "$units/$t.d/50-backstop.conf"
  done
  systemctl --user daemon-reload
  systemctl --user restart pokoin-overflow-sync.timer poko-video-mirror.timer
  systemctl --user list-timers pokoin-overflow-sync.timer poko-video-mirror.timer --no-pager
}

case "${1:-}" in
  alerts) alerts ;;
  slot-cap) slot_cap ;;
  backups) backups ;;
  pi-follow) pi_follow ;;
  pi-hooks-live) pi_hooks_live ;;
  *) sed -n '2,10p' "$0"; exit 2 ;;
esac
