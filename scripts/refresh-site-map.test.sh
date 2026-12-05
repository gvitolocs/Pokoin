#!/usr/bin/env bash
# Run: bash scripts/refresh-site-map.test.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
t="$(mktemp -d "${TMPDIR:-/tmp}/refresh-site-map-test.XXXXXX")"
trap 'rm -rf "$t"' EXIT
export POKOIN_CF_ENV_FILE="$t/no-such-cloudflare.env"
# The pull-request cases below put a fake gh on PATH, so gh must not be pinned
# to a binary here.
unset GH
# shellcheck source=/dev/null
source "$here/refresh-site-map.sh"

fail() { echo "FAIL: $*" >&2; exit 1; }

sample_upload='Worker Version ID: 0b5a2c1e-1111-4222-8333-944455556666
Uploaded pokoin-web (12.34 sec)
Version Preview URL: https://0b5a2c1e-pokoin-web.giuseppe.workers.dev'

id="$(parse_version_id "$sample_upload")"
[ "$id" = "0b5a2c1e-1111-4222-8333-944455556666" ] || fail "parse_version_id got $id"

url="$(parse_preview_url "$sample_upload")"
[ "$url" = "https://0b5a2c1e-pokoin-web.giuseppe.workers.dev" ] || fail "parse_preview_url got $url"

classic='Version ID: aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee
https://preview.example.workers.dev/extra'
id2="$(parse_version_id "$classic")"
[ "$id2" = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" ] || fail "parse_version_id classic got $id2"

# Real `wrangler deployments list` layout: oldest first, the live version last.
sample_deploy='Created:     2026-10-15T13:23:49.827Z
Version(s):  (100%) e9488275-e4fd-4fdd-a440-eb673397e928
                 Created:  2026-10-15T13:13:09.273Z
                 Message:  main a19ce13fe88e

Created:     2026-10-16T07:10:32.425Z
Version(s):  (100%) 7593dc2d-0e08-4723-8638-cdaec722a164
                 Created:  2026-10-16T07:07:06.143Z
                 Message:  main f1ca2ac79efe'
prev="$(parse_production_version "$sample_deploy")"
[ "$prev" = "7593dc2d-0e08-4723-8638-cdaec722a164" ] || fail "parse_production_version got $prev"

# ---------------------------------------------------------------- pull request flow
# Everything below runs against a fake gh and a fake ps in $t/bin: no network,
# no git remote, no GitHub. Both fakes append their arguments to $calls and the
# flow driver below appends a marker between the two helpers, so one log shows
# the order the pull request is opened, waited on, merged and read back.

mkdir -p "$t/bin"
calls="$t/calls.log"
busy_file="$t/deploy-running"
merge_sha=a1b2c3d4e5f60718293a4b5c6d7e8f9012345678
export FAKE_GH_LOG="$calls" FAKE_PS_LOG="$calls" FAKE_PS_BUSY_FILE="$busy_file"

cat > "$t/bin/gh" <<'FAKEGH'
#!/usr/bin/env bash
printf 'gh %s\n' "$*" >> "${FAKE_GH_LOG:?}"
case "$1 $2" in
  "pr create") printf '%s\n' "${FAKE_GH_CREATE_OUT-https://github.com/gvitolocs/pokoin/pull/${FAKE_GH_PR:-731}}" ;;
  "pr checks") printf 'required-check  pass  https://github.com/gvitolocs/pokoin/actions\n'
    sleep "${FAKE_GH_CHECKS_SLEEP:-0}"
    exit "${FAKE_GH_CHECKS_RC:-0}" ;;
  "pr merge") printf 'Merge performed successfully\n' ;;
  "pr view")
    case " $* " in
      *" mergeCommit "*) printf '%s\n' "${FAKE_GH_MERGE_SHA-}" ;;
      *) printf '%s\n' "${FAKE_GH_PR:-731}" ;;
    esac ;;
esac
FAKEGH

cat > "$t/bin/ps" <<'FAKEPS'
#!/usr/bin/env bash
printf 'ps %s\n' "$*" >> "${FAKE_PS_LOG:?}"
if [ -n "${FAKE_PS_BUSY_FILE:-}" ] && [ -f "$FAKE_PS_BUSY_FILE" ]; then
  printf '%s\n' 'bash scripts/publish-web.sh --promote 0b5a2c1e-1111-4222-8333-944455556666'
  [ -z "${FAKE_PS_BUSY_ONCE:-}" ] || rm -f "$FAKE_PS_BUSY_FILE"
fi
FAKEPS
chmod +x "$t/bin/gh" "$t/bin/ps"
export PATH="$t/bin:$PATH"

# fresh NAME=value ...: an empty call log, no deploy running and exactly the
# knobs the case names, so one case can never leak into the next.
fresh() {
  local kv
  : > "$calls"
  rm -f "$busy_file"
  unset FAKE_GH_CREATE_OUT FAKE_GH_CHECKS_RC FAKE_GH_CHECKS_SLEEP FAKE_PS_BUSY_ONCE
  unset POKOIN_SITE_MAP_CHECKS_TIMEOUT_S POKOIN_SITE_MAP_BUSY_WAIT_S POKOIN_SITE_MAP_BUSY_POLL_S
  export FAKE_GH_MERGE_SHA="$merge_sha"
  for kv in "$@"; do export "${kv?}"; done
}

# parse_pr_number reads the number out of the URL gh prints and out of a bare
# number, and gives nothing for output that has none.
[ "$(parse_pr_number 'https://github.com/gvitolocs/pokoin/pull/731')" = "731" ] || fail "parse_pr_number url"
[ "$(parse_pr_number '731')" = "731" ] || fail "parse_pr_number bare"
[ -z "$(parse_pr_number 'no number in this output')" ] || fail "parse_pr_number junk"
[ "$(pr_url 731)" = "https://github.com/gvitolocs/pokoin/pull/731" ] || fail "pr_url"

# open_pull_request asks for a pull request of the pushed branch against main.
fresh
n="$(open_pull_request "site-map-refresh/20261205T010203Z" "0123456789abcdef0123456789abcdef01234567")"
[ "$n" = "731" ] || fail "open_pull_request returned $n"
grep -qF -- 'gh pr create --repo gvitolocs/pokoin --base main --head site-map-refresh/20261205T010203Z' "$calls" \
  || fail "open_pull_request gh pr create: $(cat "$calls")"
grep -qF -- '--title chore(market): weekly site map refresh' "$calls" \
  || fail "open_pull_request title: $(cat "$calls")"
grep -qF -- 'Base 0123456789abcdef0123456789abcdef01234567.' "$calls" \
  || fail "open_pull_request body names the base: $(cat "$calls")"

# output without a number falls back to a lookup by branch head.
fresh FAKE_GH_CREATE_OUT='pull request queued'
n="$(open_pull_request "site-map-refresh/x" "beef")"
[ "$n" = "731" ] || fail "open_pull_request fallback returned $n"
grep -qF -- 'gh pr view site-map-refresh/x --repo gvitolocs/pokoin --json number' "$calls" \
  || fail "open_pull_request fallback lookup: $(cat "$calls")"

flow() {
  local pr sha
  pr="$(open_pull_request "site-map-refresh/20261205T010203Z" "cafe0123456789abcdef0123456789abcdef")" || return 1
  printf 'marker created %s\n' "$pr" >> "$calls"
  sha="$(merge_pull_request "$pr")" || return 1
  printf 'marker merged %s\n' "$sha" >> "$calls"
}

# The whole gate, idle queue: create, checks wait, busy probe, squash merge,
# then the merge commit is what publish() would be handed.
fresh
flow 2> "$t/progress.log" || fail "the pull request flow did not complete"
order="$(awk '/^gh pr (create|checks|merge|view) /{print $3}' "$calls" | awk '!seen[$0]++' | tr '\n' ' ')"
[ "$order" = "create checks merge view " ] || fail "gh calls out of order: $order"
grep -qF -- 'gh pr checks 731 --repo gvitolocs/pokoin --required --watch --fail-fast' "$calls" \
  || fail "gh pr checks args: $(cat "$calls")"
grep -qF -- 'gh pr merge 731 --repo gvitolocs/pokoin --squash --delete-branch' "$calls" \
  || fail "gh pr merge args: $(cat "$calls")"
grep -qF -- 'gh pr view 731 --repo gvitolocs/pokoin --json mergeCommit --jq .mergeCommit.oid' "$calls" \
  || fail "gh pr view args: $(cat "$calls")"
grep -q '^ps -eo args$' "$calls" || fail "the busy probe never ran: $(cat "$calls")"
[ "$(tail -1 "$calls")" = "marker merged $merge_sha" ] || fail "the merge commit never reached the caller: $(cat "$calls")"

# A required check that is not green stops before the merge and names the pull
# request; the pull request stays open for a person.
fresh FAKE_GH_CHECKS_RC=1
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a failing required check did not stop the flow"
case "$out" in *"https://github.com/gvitolocs/pokoin/pull/731"*) ;; *) fail "the check failure did not name the pull request: $out" ;; esac
if grep -q '^gh pr merge' "$calls"; then
  fail "gh pr merge ran although the checks failed: $(cat "$calls")"
fi

# The checks wait is bounded by timeout: 124 out of a killed gh, no merge.
fresh FAKE_GH_CHECKS_SLEEP=2 POKOIN_SITE_MAP_CHECKS_TIMEOUT_S=1
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an over-long checks wait did not stop the flow"
case "$out" in *"did not finish within 1s"*) ;; *) fail "the checks timeout was not reported: $out" ;; esac
if grep -q '^gh pr merge' "$calls"; then
  fail "gh pr merge ran after the checks wait timed out: $(cat "$calls")"
fi

# A deploy or publish holding past the busy limit stops before the merge.
fresh POKOIN_SITE_MAP_BUSY_WAIT_S=0
: > "$busy_file"
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a deploy busy past its limit did not stop the flow"
case "$out" in *"https://github.com/gvitolocs/pokoin/pull/731"*) ;; *) fail "the busy failure did not name the pull request: $out" ;; esac
if grep -q '^gh pr merge' "$calls"; then
  fail "gh pr merge ran while a deploy was busy: $(cat "$calls")"
fi

# The probe clearing inside the limit lets the merge through, and stdout stays
# the merge commit alone.
fresh FAKE_PS_BUSY_ONCE=1 POKOIN_SITE_MAP_BUSY_WAIT_S=1800 POKOIN_SITE_MAP_BUSY_POLL_S=0
: > "$busy_file"
out="$(merge_pull_request 731 2> "$t/progress.log")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the flow did not resume once the deploy cleared: $out"
[ "$out" = "$merge_sha" ] || fail "merge_pull_request printed $out"
probes="$(grep -c '^ps -eo args$' "$calls")"
[ "$probes" = "2" ] || fail "the busy probe ran $probes times: $(cat "$calls")"

# A merge whose commit cannot be read is never published.
fresh FAKE_GH_MERGE_SHA=
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an empty merge commit sha did not stop the flow"
case "$out" in *"could not read the merge commit"*) ;; *) fail "the empty merge commit was not reported: $out" ;; esac

# Nothing left in the script pushes at main or asks gh to override the rules.
if grep -nE 'HEAD:main|--admin' "$here/refresh-site-map.sh"; then
  fail "refresh-site-map.sh still pushes at main or overrides the branch rules"
fi

echo "refresh-site-map: ok"
