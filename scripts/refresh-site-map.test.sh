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
blank_file="$t/checks-blank"
wording_file="$t/checks-wording"
answers="$t/answers.log"
merge_sha=a1b2c3d4e5f60718293a4b5c6d7e8f9012345678
export FAKE_GH_LOG="$calls" FAKE_PS_LOG="$calls" FAKE_PS_BUSY_FILE="$busy_file"
export FAKE_GH_CHECKS_BLANK_FILE="$blank_file" FAKE_GH_CHECKS_WORDING_FILE="$wording_file"
export FAKE_GH_ANSWER_LOG="$answers"

cat > "$t/bin/gh" <<'FAKEGH'
#!/usr/bin/env bash
printf 'gh %s\n' "$*" >> "${FAKE_GH_LOG:?}"
case "$1 $2" in
  "pr create") printf '%s\n' "${FAKE_GH_CREATE_OUT-https://github.com/gvitolocs/pokoin/pull/${FAKE_GH_PR:-731}}" ;;
  "pr checks")
    left=0
    [ -n "${FAKE_GH_CHECKS_BLANK_FILE:-}" ] && left="$(cat "$FAKE_GH_CHECKS_BLANK_FILE" 2>/dev/null || echo 0)"
    if [ "$left" -gt 0 ]; then
      printf '%s\n' $((left - 1)) > "$FAKE_GH_CHECKS_BLANK_FILE"
      # gh words the empty answer by its flags; the case can force either, and
      # caps says it in capitals to prove the match ignores case.
      wording="$(cat "${FAKE_GH_CHECKS_WORDING_FILE:-/dev/null}" 2>/dev/null || echo required)"
      case "$wording" in
        plain) answer="no checks reported on the 'site-map-refresh/20261205T010203Z' branch" ;;
        caps) answer="No Required Checks Reported on the 'site-map-refresh/20261205T010203Z' branch" ;;
        *) answer="no required checks reported on the 'site-map-refresh/20261205T010203Z' branch" ;;
      esac
      printf '%s\n' "$answer" | tee -a "${FAKE_GH_ANSWER_LOG:-/dev/null}"
      exit 1
    fi
    case " $* " in
      *" --watch "*) sleep "${FAKE_GH_CHECKS_SLEEP:-0}" ;;
    esac
    printf 'required-check  pass  https://github.com/gvitolocs/pokoin/actions\n'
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

# fresh NAME=value ...: an empty call log, no deploy running, no blanking and
# exactly the knobs the case names, so one case can never leak into the next.
fresh() {
  local kv
  : > "$calls"
  : > "$answers"
  rm -f "$busy_file" "$blank_file" "$wording_file"
  unset FAKE_GH_CREATE_OUT FAKE_GH_CHECKS_RC FAKE_GH_CHECKS_SLEEP FAKE_PS_BUSY_ONCE
  unset POKOIN_SITE_MAP_CHECKS_TIMEOUT_S POKOIN_SITE_MAP_CHECKS_APPEAR_S
  unset POKOIN_SITE_MAP_CHECKS_POLL_S POKOIN_SITE_MAP_BUSY_WAIT_S POKOIN_SITE_MAP_BUSY_POLL_S
  export FAKE_GH_MERGE_SHA="$merge_sha"
  for kv in "$@"; do export "${kv?}"; done
}

# blank N [required|plain|caps]: the next N `gh pr checks` calls report nothing
# yet, the way GitHub answers for the first seconds of a freshly opened pull
# request. --required, which is how the job asks, words it "no required checks
# reported"; without it the sentence has no "required" in it.
blank() {
  printf '%s\n' "$1" > "$blank_file"
  printf '%s\n' "${2-required}" > "$wording_file"
}

# no_admin: nothing this case recorded asked gh to override the branch rules.
no_admin() {
  if grep -qE '(^|[[:space:]])--admin([[:space:]]|$)' "$calls"; then
    fail "gh was asked to bypass the branch rules: $(cat "$calls")"
  fi
}

# no_merge: the case that stopped early must have stopped before any merge.
no_merge() {
  if grep -q '^gh pr merge' "$calls"; then
    fail "gh pr merge ran although the gate said no: $(cat "$calls")"
  fi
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
no_admin

# output without a number falls back to a lookup by branch head.
fresh FAKE_GH_CREATE_OUT='pull request queued'
n="$(open_pull_request "site-map-refresh/x" "beef")"
[ "$n" = "731" ] || fail "open_pull_request fallback returned $n"
grep -qF -- 'gh pr view site-map-refresh/x --repo gvitolocs/pokoin --json number' "$calls" \
  || fail "open_pull_request fallback lookup: $(cat "$calls")"
no_admin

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
  || fail "gh pr checks watch args: $(cat "$calls")"
grep -qF -- 'gh pr merge 731 --repo gvitolocs/pokoin --squash --delete-branch' "$calls" \
  || fail "gh pr merge args: $(cat "$calls")"
grep -qF -- 'gh pr view 731 --repo gvitolocs/pokoin --json mergeCommit --jq .mergeCommit.oid' "$calls" \
  || fail "gh pr view args: $(cat "$calls")"
grep -q '^ps -eo args$' "$calls" || fail "the busy probe never ran: $(cat "$calls")"
[ "$(tail -1 "$calls")" = "marker merged $merge_sha" ] || fail "the merge commit never reached the caller: $(cat "$calls")"
no_admin

# Checks that have not been registered yet are waited out, not treated as a
# failing check: two blank answers, then the table, then the bounded watch. All
# three empty sentences gh uses — the --required wording, the plain one and the
# same words in capitals — have to read as "not yet".
for wording in required plain caps; do
  fresh POKOIN_SITE_MAP_CHECKS_POLL_S=0
  blank 2 "$wording"
  out="$(merge_pull_request 731 2> "$t/progress.log")" && rc=0 || rc=$?
  [ "$rc" -eq 0 ] || fail "checks blanked with the $wording wording stopped the flow: $out"
  [ "$out" = "$merge_sha" ] || fail "the $wording merge printed $out"
  case "$(head -1 "$answers")" in
    "no required checks reported on the "*) said=required ;;
    "no checks reported on the "*) said=plain ;;
    "No Required Checks Reported on the "*) said=caps ;;
    *) said="nothing: $(head -1 "$answers")" ;;
  esac
  [ "$said" = "$wording" ] || fail "the $wording case did not get the $wording empty answer: $said"
  polls="$(grep -c '^gh pr checks 731 --repo gvitolocs/pokoin --required$' "$calls")"
  [ "$polls" = "3" ] || fail "the $wording checks appeared after $polls looks, not after the two blank ones: $(cat "$calls")"
  awk '/^gh pr checks/ && !seen {seen = 1; if ($0 ~ /--watch/) bad = 1} END {exit bad}' "$calls" \
    || fail "the bounded watch ran before the $wording checks were reported: $(cat "$calls")"
  grep -qF -- 'gh pr checks 731 --repo gvitolocs/pokoin --required --watch --fail-fast' "$calls" \
    || fail "the bounded watch never ran ($wording): $(cat "$calls")"
  no_admin
done

# Checks that never appear stop before the watch and before any merge, and the
# pull request is named so the alert says which one to look at.
fresh POKOIN_SITE_MAP_CHECKS_APPEAR_S=0 POKOIN_SITE_MAP_CHECKS_POLL_S=0
blank 99 required
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "checks that never appeared did not stop the flow"
case "$out" in *"never appeared"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;; *) fail "the missing checks were not reported: $out" ;; esac
polls="$(grep -c '^gh pr checks 731 --repo gvitolocs/pokoin --required$' "$calls")"
[ "$polls" = "1" ] || fail "the appear wait ran $polls times past a 0s limit: $(cat "$calls")"
if grep -q -- '--watch' "$calls"; then
  fail "the watch ran although no check was ever reported: $(cat "$calls")"
fi
no_merge
no_admin

# A required check that is not green stops before the merge and names the pull
# request; the pull request stays open for a person.
fresh FAKE_GH_CHECKS_RC=1
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a failing required check did not stop the flow"
case "$out" in *"https://github.com/gvitolocs/pokoin/pull/731"*) ;; *) fail "the check failure did not name the pull request: $out" ;; esac
no_merge
no_admin

# The checks wait is bounded by timeout: 124 out of a killed gh, no merge.
fresh FAKE_GH_CHECKS_SLEEP=2 POKOIN_SITE_MAP_CHECKS_TIMEOUT_S=1
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an over-long checks wait did not stop the flow"
case "$out" in *"did not finish within 1s"*) ;; *) fail "the checks timeout was not reported: $out" ;; esac
no_merge
no_admin

# A deploy or publish holding past the busy limit stops before the merge.
fresh POKOIN_SITE_MAP_BUSY_WAIT_S=0
: > "$busy_file"
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a deploy busy past its limit did not stop the flow"
case "$out" in *"https://github.com/gvitolocs/pokoin/pull/731"*) ;; *) fail "the busy failure did not name the pull request: $out" ;; esac
no_merge
no_admin

# The probe clearing inside the limit lets the merge through, and stdout stays
# the merge commit alone.
fresh FAKE_PS_BUSY_ONCE=1 POKOIN_SITE_MAP_BUSY_WAIT_S=600 POKOIN_SITE_MAP_BUSY_POLL_S=0
: > "$busy_file"
out="$(merge_pull_request 731 2> "$t/progress.log")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the flow did not resume once the deploy cleared: $out"
[ "$out" = "$merge_sha" ] || fail "merge_pull_request printed $out"
probes="$(grep -c '^ps -eo args$' "$calls")"
[ "$probes" = "2" ] || fail "the busy probe ran $probes times: $(cat "$calls")"
no_admin

# A merge whose commit cannot be read is never published.
fresh FAKE_GH_MERGE_SHA=
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an empty merge commit sha did not stop the flow"
case "$out" in *"could not read the merge commit"*) ;; *) fail "the empty merge commit was not reported: $out" ;; esac
no_admin

# Nothing left in the script pushes at main or asks gh to override the rules.
if grep -nE 'HEAD:main|--admin' "$here/refresh-site-map.sh"; then
  fail "refresh-site-map.sh still pushes at main or overrides the branch rules"
fi

echo "refresh-site-map: ok"
