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
# git hands its own directory to the hooks it runs; the throwaway repository below
# has to start without one.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX GIT_EXEC_PATH GIT_CONFIG_PARAMETERS
# The publish cases below ask wrangler, curl and publish-web.sh through fakes of
# their own, so the real binaries must never be reached: WRANGLER names the fake
# before the job script is sourced, because it picks its command at that moment.
export WRANGLER="$t/bin/wrangler"
# The version log has to stand before the `source` below as well: the job script
# reads it once, when it is sourced, so exporting it afterwards would leave every
# case reading the log of whoever runs the test.
versions_log="$t/versions.tsv"
export POKOIN_WEB_VERSIONS_LOG="$versions_log"

mkdir -p "$t/bin"

# ------------------------------------------------------------------ the fakes
# A fake gh. `pr checks` answers the way the real one does: with --jq it prints
# one "name<TAB>bucket" line per check, without it the one-line JSON array whose
# keys come in the other order. Any other --jq text is refused, so a query the
# job script changes makes this test fail instead of quietly answering.
cat > "$t/bin/gh" <<'FAKEGH'
#!/usr/bin/env bash
printf 'gh %s\n' "$*" >> "${FAKE_GH_LOG:?}"
jq_text=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--jq" ]; then jq_text="$a"; fi
  prev="$a"
done
case "$1 $2" in
  "pr create") printf '%s\n' "${FAKE_GH_CREATE_OUT-https://github.com/gvitolocs/pokoin/pull/${FAKE_GH_PR:-731}}" ;;
  "pr checks")
    # The rows of $FAKE_GH_CHECKS_FILE, one "name<TAB>bucket" per line: a required
    # name with no row is a check GitHub has not created yet. The first
    # FAKE_GH_CHECKS_BAD_N looks answer in a way that cannot be read
    # (FAKE_GH_CHECKS_BAD_MODE: err, junk or empty), and from look number
    # FAKE_GH_CHECKS_LATE_N the answer is $FAKE_GH_CHECKS_LATE_FILE instead, which
    # is how a check that turns up later is modelled.
    looks=0
    if [ -n "${FAKE_GH_CHECKS_LOOKS_FILE:-}" ]; then
      looks="$(cat "$FAKE_GH_CHECKS_LOOKS_FILE" 2> /dev/null || echo 0)"
      printf '%s\n' "$((looks + 1))" > "$FAKE_GH_CHECKS_LOOKS_FILE"
    fi
    if [ -n "${FAKE_GH_CHECKS_BAD_N:-}" ] && [ "$looks" -lt "${FAKE_GH_CHECKS_BAD_N}" ]; then
      case "${FAKE_GH_CHECKS_BAD_MODE:-err}" in
        junk) printf '%s\n' 'this is not a JSON answer' ;;
        empty) : ;;
        *) printf '%s\n' 'gh: HTTP 502 Bad Gateway' >&2; exit 1 ;;
      esac
      exit 0
    fi
    state="${FAKE_GH_CHECKS_FILE:-/dev/null}"
    if [ -n "${FAKE_GH_CHECKS_LATE_N:-}" ] && [ "$looks" -ge "${FAKE_GH_CHECKS_LATE_N}" ] \
      && [ -n "${FAKE_GH_CHECKS_LATE_FILE:-}" ]; then
      state="$FAKE_GH_CHECKS_LATE_FILE"
    fi
    if [ -n "$jq_text" ]; then
      if [ "$jq_text" != '.[] | [.name, .bucket] | @tsv' ]; then
        printf '%s\n' "fake gh: this test refuses the query --jq '$jq_text'" >&2
        exit 3
      fi
      if [ -f "$state" ]; then
        while IFS=$'\t' read -r c_name c_bucket; do
          if [ -z "$c_name" ]; then continue; fi
          printf '%s\t%s\n' "$c_name" "$c_bucket"
        done < "$state"
      fi
      exit 0
    fi
    # FAKE_GH_CHECKS_RAW names a file whose text is the answer verbatim: a case
    # keeps GitHub's own answer and asks the fake for it as it is.
    if [ -n "${FAKE_GH_CHECKS_RAW:-}" ] && [ -f "${FAKE_GH_CHECKS_RAW}" ]; then
      cat "${FAKE_GH_CHECKS_RAW}"
      exit 0
    fi
    printf '['
    first=1
    if [ -f "$state" ]; then
      while IFS=$'\t' read -r c_name c_bucket; do
        if [ -z "$c_name" ]; then continue; fi
        if [ "$first" = 1 ]; then first=0; else printf ','; fi
        printf '{"bucket":"%s","name":"%s"}' "$c_bucket" "$c_name"
      done < "$state"
    fi
    printf ']\n' ;;
  "pr merge")
    # FAKE_GH_MERGE_FAIL_N refusals first, each counted in FAKE_GH_MERGE_LOG_FILE.
    tries="$(cat "${FAKE_GH_MERGE_LOG_FILE:-/dev/null}" 2> /dev/null || echo 0)"
    if [ -n "${FAKE_GH_MERGE_LOG_FILE:-}" ]; then
      printf '%s\n' "$((tries + 1))" > "$FAKE_GH_MERGE_LOG_FILE"
    fi
    if [ -n "${FAKE_GH_MERGE_FAIL_N:-}" ] && [ "$tries" -lt "${FAKE_GH_MERGE_FAIL_N}" ]; then
      printf '%s\n' 'gh: the merge was refused' >&2
      exit 1
    fi
    printf 'Merge performed successfully\n' ;;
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
  # FAKE_PS_BUSY_ONCE clears the queue at the first probe. FAKE_PS_BUSY_AFTER_N
  # counts the probes already logged and clears the queue at that number, which is
  # how a queue waited out for a while is modelled.
  if [ -n "${FAKE_PS_BUSY_ONCE:-}" ]; then
    rm -f "$FAKE_PS_BUSY_FILE"
  elif [ -n "${FAKE_PS_BUSY_AFTER_N:-}" ]; then
    probes="$(grep -c '^ps -eo args$' "${FAKE_PS_LOG}" || true)"
    if [ "$probes" -ge "${FAKE_PS_BUSY_AFTER_N}" ]; then rm -f "$FAKE_PS_BUSY_FILE"; fi
  fi
fi
FAKEPS

cat > "$t/bin/sleep" <<'FAKESLEEP'
#!/usr/bin/env bash
printf 'sleep %s\n' "$*" >> "${FAKE_SLEEP_LOG:?}"
# The pause is answered at once by default, so a case can ask for a long one and
# stay fast. FAKE_SLEEP_REAL_S makes it real, which the deadline case needs: a
# deadline is counted by the clock, and only a real pause can spend one. The real
# binary is named below before this fake goes on PATH, so it cannot call itself.
if [ -n "${FAKE_SLEEP_REAL_S:-}" ]; then
  "$REAL_SLEEP" "$FAKE_SLEEP_REAL_S"
fi
FAKESLEEP

# A fake wrangler: only `deployments list` is asked, and it answers from a file so
# a case can say which version has traffic. From look number
# FAKE_WRANGLER_LATE_AFTER_N the answer is FAKE_WRANGLER_DEPLOYMENTS_LATE instead,
# which is how a version taking over between two looks is modelled.
cat > "$t/bin/wrangler" <<'FAKEWRANGLER'
#!/usr/bin/env bash
printf 'wrangler %s\n' "$*" >> "${FAKE_WRANGLER_LOG:?}"
if [ -n "${FAKE_WRANGLER_RC:-}" ]; then
  printf '%s\n' 'WRANGLER_EXECUTION_ERROR' >&2
  exit "${FAKE_WRANGLER_RC}"
fi
case "$1 $2" in
  "deployments list")
    looks=0
    if [ -n "${FAKE_WRANGLER_LOOKS_FILE:-}" ]; then
      looks="$(cat "$FAKE_WRANGLER_LOOKS_FILE" 2> /dev/null || echo 0)"
      printf '%s\n' "$((looks + 1))" > "${FAKE_WRANGLER_LOOKS_FILE}"
    fi
    if [ -n "${FAKE_WRANGLER_LATE_AFTER_N:-}" ] && [ "$looks" -ge "${FAKE_WRANGLER_LATE_AFTER_N}" ] \
      && [ -n "${FAKE_WRANGLER_DEPLOYMENTS_LATE:-}" ]; then
      cat "${FAKE_WRANGLER_DEPLOYMENTS_LATE}"
      exit 0
    fi
    cat "${FAKE_WRANGLER_DEPLOYMENTS_FILE:-/dev/null}" ;;
  *)
    printf '%s\n' "fake wrangler: $* is not faked" >&2
    exit 1 ;;
esac
FAKEWRANGLER

# A fake curl: the version preview answers, the live site answers from
# FAKE_CURL_BODY_FILE (what /market/data/site-map.json is) or not at all
# (FAKE_CURL_LIVE_RC), and every look is counted so a case can say how many were
# taken. Nothing here reaches the network.
cat > "$t/bin/curl" <<'FAKECURL'
#!/usr/bin/env bash
printf 'curl %s\n' "$*" >> "${FAKE_CURL_LOG:?}"
out=""
url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    --max-time) shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
[ -n "$url" ] || { printf '%s\n' 'fake curl: no url in the arguments' >&2; exit 2; }
count_looks() {
  local file="$1" n=0
  if [ -n "$file" ]; then
    n="$(cat "$file" 2> /dev/null || echo 0)"
    printf '%s\n' "$((n + 1))" > "$file"
  fi
  printf '%s' "$n"
}
case "$url" in
  *workers.dev*)
    n="$(count_looks "${FAKE_CURL_PREVIEW_LOOKS_FILE:-}")"
    if [ -n "${FAKE_CURL_PREVIEW_FAIL_N:-}" ] && [ "$n" -lt "${FAKE_CURL_PREVIEW_FAIL_N}" ]; then
      exit 22
    fi
    exit 0 ;;
esac
n="$(count_looks "${FAKE_CURL_LIVE_LOOKS_FILE:-}")"
if [ -n "${FAKE_CURL_LIVE_FAIL_N:-}" ] && [ "$n" -lt "${FAKE_CURL_LIVE_FAIL_N}" ]; then
  exit 22
fi
if [ -n "${FAKE_CURL_LIVE_RC:-}" ]; then
  exit "${FAKE_CURL_LIVE_RC}"
fi
body="${FAKE_CURL_BODY_FILE:-/dev/null}"
if [ -n "$out" ]; then
  cat "$body" > "$out"
else
  cat "$body"
fi
FAKECURL

# The real sleep, named before the fakes go on PATH: the fake sleep can make its
# pause real, and it must not call itself.
REAL_SLEEP="$(command -v sleep)"
export REAL_SLEEP

chmod +x "$t/bin/gh" "$t/bin/ps" "$t/bin/sleep" "$t/bin/wrangler" "$t/bin/curl"
export PATH="$t/bin:$PATH"

# shellcheck source=/dev/null
source "$here/refresh-site-map.sh"

fail() { echo "FAIL: $*" >&2; exit 1; }

# --------------------------------------------------------------- the job's knobs
calls="$t/calls.log"
sleeps="$t/sleeps.log"
busy_file="$t/deploy-running"
checks_state="$t/checks-rows"
checks_looks="$t/checks-looks"
late_state="$t/checks-late-rows"
merge_tries="$t/merge-tries"
merge_sha=a1b2c3d4e5f60718293a4b5c6d7e8f9012345678
wrangler_looks="$t/wrangler-looks"
deployments_file="$t/deployments-live"
deployments_late="$t/deployments-other"
publish_calls="$t/publish-calls.log"
promote_count="$t/promote-count"
curl_log="$t/curl.log"
preview_looks="$t/preview-looks"
live_looks="$t/live-looks"
live_body="$t/live-body.json"
live_url=https://live.example.invalid
# The version that has traffic in the fixtures.
live_version_id=e9488275-e4fd-4fdd-a440-eb673397e928
export FAKE_GH_LOG="$calls" FAKE_PS_LOG="$calls" FAKE_PS_BUSY_FILE="$busy_file" FAKE_SLEEP_LOG="$sleeps"
export FAKE_WRANGLER_LOG="$t/wrangler.log" FAKE_CURL_LOG="$curl_log"

sample_upload='Worker Version ID: 0b5a2c1e-1111-4222-8333-944455556666
Uploaded pokoin-web (12.34 sec)
Version Preview URL: https://0b5a2c1e-pokoin-web.example.workers.dev'

id="$(parse_version_id "$sample_upload")"
[ "$id" = "0b5a2c1e-1111-4222-8333-944455556666" ] || fail "parse_version_id got $id"

url="$(parse_preview_url "$sample_upload")"
[ "$url" = "https://0b5a2c1e-pokoin-web.example.workers.dev" ] || fail "parse_preview_url got $url"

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
# Everything below runs against the fakes in $t/bin — gh, ps and sleep here, and
# wrangler, curl and publish-web.sh further down: no network, no GitHub, no real
# publisher. gh, ps and sleep append their arguments to $calls and the flow driver
# below appends a marker between the helpers, so one log shows the order the pull
# request is opened, waited on, merged and read back. The fake sleep answers at
# once, so a case can ask for a long pause and stay fast.

rows_file() {
  local file="$1" pair
  shift
  : > "$file"
  for pair in "$@"; do
    printf '%s\t%s\n' "${pair%%=*}" "${pair#*=}" >> "$file"
  done
}

# all_green: the four required checks each reporting the pass bucket.
all_green() {
  rows_file "$checks_state" rust-gate=pass repo-gate=pass secret-gate=pass js-gate=pass
}

# fresh NAME=value ...: an empty call log, no deploy running, no checks looked at
# yet, the four required ones green, the live version of the fixtures and exactly
# the knobs the case names, so one case can never leak into the next.
fresh() {
  local kv
  : > "$calls"
  : > "$sleeps"
  : > "$wrangler_looks"
  : > "$publish_calls"
  : > "$curl_log"
  : > "$preview_looks"
  : > "$live_looks"
  : > "$promote_count"
  rm -f "$busy_file" "$checks_state" "$checks_looks" "$late_state" "$merge_tries"
  unset FAKE_GH_CREATE_OUT FAKE_GH_CHECKS_BAD_N FAKE_GH_CHECKS_BAD_MODE
  unset FAKE_GH_CHECKS_LATE_N FAKE_GH_CHECKS_RAW FAKE_GH_MERGE_FAIL_N
  unset FAKE_PS_BUSY_ONCE FAKE_PS_BUSY_AFTER_N FAKE_SLEEP_REAL_S
  unset POKOIN_SITE_MAP_CHECKS_TIMEOUT_S POKOIN_SITE_MAP_CHECKS_POLL_S
  unset POKOIN_SITE_MAP_BUSY_WAIT_S POKOIN_SITE_MAP_BUSY_POLL_S
  unset POKOIN_SITE_MAP_MERGE_BY_S POKOIN_SITE_MAP_PUBLISH_BY_S
  unset POKOIN_SITE_MAP_LIVE_URL POKOIN_CI_WAIT_S POKOIN_SITE_MAP_LOG_DIR
  unset FAKE_GH_MERGE_SHA FAKE_GH_CHECKS_FILE FAKE_GH_CHECKS_LOOKS_FILE
  unset FAKE_GH_CHECKS_LATE_FILE FAKE_GH_MERGE_LOG_FILE
  unset FAKE_WRANGLER_RC FAKE_WRANGLER_LOOKS_FILE FAKE_WRANGLER_LATE_AFTER_N
  unset FAKE_WRANGLER_DEPLOYMENTS_FILE FAKE_WRANGLER_DEPLOYMENTS_LATE
  unset FAKE_CURL_LOG FAKE_CURL_PREVIEW_LOOKS_FILE FAKE_CURL_PREVIEW_FAIL_N
  unset FAKE_CURL_LIVE_LOOKS_FILE FAKE_CURL_LIVE_FAIL_N FAKE_CURL_LIVE_RC
  unset FAKE_CURL_BODY_FILE REPO_MIDDLE REPO_MOVE
  unset FAKE_PUBLISH_MOVE_ON_UPLOAD FAKE_PUBLISH_PROMOTE_FAIL_FROM
  export FAKE_CURL_LOG="$curl_log"
  export FAKE_GH_MERGE_SHA="$merge_sha"
  export FAKE_GH_CHECKS_FILE="$checks_state" FAKE_GH_CHECKS_LOOKS_FILE="$checks_looks"
  export FAKE_GH_CHECKS_LATE_FILE="$late_state" FAKE_GH_MERGE_LOG_FILE="$merge_tries"
  export FAKE_WRANGLER_LOOKS_FILE="$wrangler_looks"
  export FAKE_WRANGLER_DEPLOYMENTS_FILE="$deployments_file"
  export FAKE_WRANGLER_DEPLOYMENTS_LATE="$deployments_late"
  export FAKE_PUBLISH_LOG="$publish_calls"
  export FAKE_PUBLISH_PROMOTES_FILE="$promote_count"
  export FAKE_CURL_PREVIEW_LOOKS_FILE="$preview_looks"
  export FAKE_CURL_LIVE_LOOKS_FILE="$live_looks"
  export FAKE_CURL_BODY_FILE="$live_body"
  all_green
  for kv in "$@"; do export "${kv?}"; done
}

# no_admin: nothing this case recorded asked gh to override the branch rules,
# whether by --admin or by --auto.
no_admin() {
  if grep -qE '(^|[[:space:]])--(admin|auto)([[:space:]]|$)' "$calls"; then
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

# gh is asked for the rows itself, and answers them with the query this test
# insists on: any other text is refused, so a changed query fails here.
[ "$CHECK_ROWS_JQ" = '.[] | [.name, .bucket] | @tsv' ] || fail "CHECK_ROWS_JQ is $CHECK_ROWS_JQ"
if "$t/bin/gh" pr checks 731 --repo gvitolocs/pokoin --json name,bucket --jq '.[] | .name' \
  > /dev/null 2> "$t/gh-jq.err"; then
  fail "the fake gh answered a query this test does not allow: $(cat "$t/gh-jq.err")"
else
  grep -q "refuses the query" "$t/gh-jq.err" || fail "the fake gh did not say why it refused: $(cat "$t/gh-jq.err")"
fi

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

# The whole gate, idle queue: create, the four checks asked for by name and with
# the rows query, busy probe, squash merge, then the merge commit is what publish()
# would be handed.
fresh
flow 2> "$t/progress.log" || fail "the pull request flow did not complete"
order="$(awk '/^gh pr (create|checks|merge|view) /{print $3}' "$calls" | awk '!seen[$0]++' | tr '\n' ' ')"
[ "$order" = "create checks merge view " ] || fail "gh calls out of order: $order"
grep -qF -- 'gh pr checks 731 --repo gvitolocs/pokoin --json name,bucket --jq .[] | [.name, .bucket] | @tsv' "$calls" \
  || fail "gh pr checks args: $(cat "$calls")"
grep -qF -- 'gh pr merge 731 --repo gvitolocs/pokoin --squash --delete-branch' "$calls" \
  || fail "gh pr merge args: $(cat "$calls")"
grep -qF -- 'gh pr view 731 --repo gvitolocs/pokoin --json mergeCommit --jq .mergeCommit.oid' "$calls" \
  || fail "gh pr view args: $(cat "$calls")"
grep -q '^ps -eo args$' "$calls" || fail "the busy probe never ran: $(cat "$calls")"
[ "$(tail -1 "$calls")" = "marker merged $merge_sha" ] || fail "the merge commit never reached the caller: $(cat "$calls")"
no_admin

# Without --jq gh answers the one-line JSON array whose keys come the other way
# round; the job asks for the rows, so that shape is never what it reads.
fresh
out="$(check_rows 731)"
[ "$out" = "$(printf 'rust-gate\tpass\nrepo-gate\tpass\nsecret-gate\tpass\njs-gate\tpass')" ] \
  || fail "check_rows answered: $out"
fresh
rows_file "$checks_state" rust-gate=pass js-gate=cancel
out="$("$t/bin/gh" pr checks 731 --repo gvitolocs/pokoin --json name,bucket)"
case "$out" in
  '[{"bucket":"pass","name":"rust-gate"},{"bucket":"cancel","name":"js-gate"}]') ;;
  *) fail "the fake gh does not answer the way the real one does: $out" ;;
esac

# GitHub's own answer to `gh pr checks 736 --repo gvitolocs/pokoin --json name,bucket`,
# unchanged and as one line. The fake gh answers it verbatim when a case asks
# without --jq, and the real jq turns it into the rows the job reads with its own
# query: all four required checks are there as pass, and the three that were
# skipped are not among them, so the job waits for nothing and merges without a
# single pause. jq is installed on the runners and on nezopt; without it this case
# fails rather than quietly skipping.
github_checks_answer='[{"bucket":"pass","name":"js-gate"},{"bucket":"pass","name":"repo-gate"},{"bucket":"pass","name":"rust-gate"},{"bucket":"skipping","name":"test"},{"bucket":"skipping","name":"changed"},{"bucket":"skipping","name":"flow-db"},{"bucket":"pass","name":"solid"},{"bucket":"pass","name":"secret-gate"},{"bucket":"pass","name":"market-sweep"},{"bucket":"pass","name":"workers"},{"bucket":"pass","name":"changes"},{"bucket":"pass","name":"news"},{"bucket":"pass","name":"scripts"},{"bucket":"pass","name":"gate-tests"},{"bucket":"pass","name":"market"},{"bucket":"pass","name":"js-inventory"},{"bucket":"pass","name":"bench"}]'
command -v jq > /dev/null 2>&1 \
  || fail "jq is not installed: this case reads GitHub's answer with the real one"
printf '%s\n' "$github_checks_answer" > "$t/github-checks.json"
fresh FAKE_GH_CHECKS_RAW="$t/github-checks.json"
out="$("$t/bin/gh" pr checks 736 --repo gvitolocs/pokoin --json name,bucket)"
[ "$out" = "$github_checks_answer" ] || fail "the fake gh did not answer GitHub's own text: $out"
rows="$(printf '%s\n' "$out" | jq -r "$CHECK_ROWS_JQ")"
if [ "$(printf '%s\n' "$rows" | wc -l)" != 17 ]; then
  fail "GitHub's answer became $(printf '%s\n' "$rows" | wc -l) rows, not 17"
fi
for name in "${REQUIRED_CHECKS[@]}"; do
  bucket="$(printf '%s\n' "$rows" | awk -F'\t' -v n="$name" '$1 == n { print $2; exit }')"
  [ "$bucket" = pass ] || fail "GitHub's answer does not report $name as pass: ${bucket:-no row}"
done
# The rows the real jq made are the rows the job reads, so it waits for nothing.
printf '%s\n' "$rows" > "$checks_state"
# This case's own ask above is in the call log; the count below is the job's alone.
: > "$calls"
out="$(merge_pull_request 736 2> "$t/progress.log")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "GitHub's real answer stopped the job: $out"
[ "$out" = "$merge_sha" ] || fail "the merge printed $out"
if [ "$(grep -c '^gh pr checks 736' "$calls")" != 1 ]; then
  fail "the job looked at the checks $(grep -c '^gh pr checks 736' "$calls") times: $(cat "$calls")"
fi
if [ -s "$sleeps" ]; then
  fail "the job paused although every required check was green: $(cat "$sleeps")"
fi
no_admin

# Two of the four are green and GitHub has not created the other two yet, because
# they wait for jobs of their own: the job waits, names what is missing, and
# merges only once all four are listed and green, after the configured pause.
fresh POKOIN_SITE_MAP_CHECKS_POLL_S=7 POKOIN_SITE_MAP_CHECKS_TIMEOUT_S=600 FAKE_GH_CHECKS_LATE_N=1
rows_file "$checks_state" rust-gate=pass js-gate=pass
rows_file "$late_state" rust-gate=pass repo-gate=pass secret-gate=pass js-gate=pass
out="$(merge_pull_request 731 2> "$t/progress.log")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the flow stopped while the last two checks were on their way: $out"
[ "$out" = "$merge_sha" ] || fail "the merge printed $out"
looks="$(awk '/^gh pr checks/{c++} /^gh pr merge/{print c; exit}' "$calls")"
[ "$looks" = 2 ] || fail "the merge ran after $looks looks, not after all four were green: $(cat "$calls")"
grep -q 'still waiting for repo-gate secret-gate' "$t/progress.log" \
  || fail "the missing checks were not named: $(cat "$t/progress.log")"
grep -q '^sleep 7$' "$sleeps" || fail "the two looks were not 7s apart: $(cat "$sleeps")"
no_admin

# Two green and the other two never appear: the wait runs to its limit — a 0s
# limit is the shortest one, so the first look already ends it — names the checks
# that are still missing and the pull request, and merges nothing.
fresh POKOIN_SITE_MAP_CHECKS_POLL_S=7 POKOIN_SITE_MAP_CHECKS_TIMEOUT_S=0
rows_file "$checks_state" rust-gate=pass js-gate=pass
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "checks that never appeared did not stop the flow"
case "$out" in
  *"did not finish within 0s"*"repo-gate"*"secret-gate"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;;
  *) fail "the limit did not name what is still missing: $out" ;;
esac
if [ "$(grep -c '^gh pr checks' "$calls")" != 1 ]; then
  fail "the wait ran past its limit: $(cat "$calls")"
fi
if [ -s "$sleeps" ]; then
  fail "the job paused although the limit was already spent: $(cat "$sleeps")"
fi
no_merge
no_admin

# One of the four failed: the job stops at once, names the check and the pull
# request, and leaves it open.
fresh
rows_file "$checks_state" rust-gate=fail repo-gate=pending secret-gate=pending js-gate=pending
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a failing required check did not stop the flow"
case "$out" in
  *"rust-gate"*"failed or was cancelled"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;;
  *) fail "the failing check was not named: $out" ;;
esac
if [ "$(grep -c '^gh pr checks' "$calls")" != 1 ]; then
  fail "the job kept looking after a failing check: $(cat "$calls")"
fi
if [ -s "$sleeps" ]; then
  fail "the job paused although a check had failed: $(cat "$sleeps")"
fi
no_merge
no_admin

# gh has a bucket of its own for a cancelled run: it stops the job like a failure
# does, and names the check.
fresh
rows_file "$checks_state" rust-gate=pass repo-gate=pass secret-gate=pass js-gate=cancel
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a cancelled required check did not stop the flow"
case "$out" in
  *"js-gate"*"failed or was cancelled"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;;
  *) fail "the cancelled check was not named: $out" ;;
esac
no_merge
no_admin

# A bucket nobody knows is not a success and not a failure: the job keeps waiting
# for it and ends at its limit, naming the check that is still missing.
fresh POKOIN_SITE_MAP_CHECKS_TIMEOUT_S=0
rows_file "$checks_state" rust-gate=pass repo-gate=pass secret-gate=pass js-gate=mystery
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an unknown bucket did not keep the job waiting"
case "$out" in
  *"did not finish within 0s"*"js-gate"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;;
  *) fail "the unknown bucket was not reported as still missing: $out" ;;
esac
no_merge
no_admin

# A required check that was skipped is not a success: the job says so and stops.
fresh
rows_file "$checks_state" rust-gate=pass repo-gate=skipping secret-gate=pass js-gate=pass
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a skipped required check did not stop the flow"
case "$out" in
  *"repo-gate"*"was skipped"*"https://github.com/gvitolocs/pokoin/pull/731"*) ;;
  *) fail "the skipped check was not named: $out" ;;
esac
no_merge
no_admin

# An answer of gh that cannot be read — it fails, it answers empty, it answers
# something that is not JSON — is looked at again, never read as a success, and
# once the four are listed the pull request is merged exactly once.
for mode in err junk empty; do
  fresh POKOIN_SITE_MAP_CHECKS_POLL_S=3 FAKE_GH_CHECKS_BAD_N=1 FAKE_GH_CHECKS_BAD_MODE="$mode"
  out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
  [ "$rc" -eq 0 ] || fail "the $mode answer stopped the flow: $out"
  [ "$(grep -c '^gh pr checks' "$calls")" = 2 ] || fail "the $mode answer was not looked at again: $(cat "$calls")"
  [ "$(grep -c '^gh pr merge' "$calls")" = 1 ] || fail "the $mode answer merged more than once: $(cat "$calls")"
  no_admin
done

# GitHub refuses the merge although the four are green: the job tries again after
# the same pause and gets its one merge commit.
fresh POKOIN_SITE_MAP_CHECKS_POLL_S=5 FAKE_GH_MERGE_FAIL_N=1
out="$(merge_pull_request 731 2> "$t/progress.log")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "a refused merge stopped the flow: $out"
[ "$out" = "$merge_sha" ] || fail "the retry printed $out"
[ "$(grep -c '^gh pr merge' "$calls")" = 2 ] || fail "the merge ran $(grep -c '^gh pr merge' "$calls") times: $(cat "$calls")"
grep -q '^sleep 5$' "$sleeps" || fail "the retry did not wait the configured pause: $(cat "$sleeps")"
no_admin

# GitHub refuses it every time: the job stops after the last try and the pull
# request stays open.
fresh POKOIN_SITE_MAP_CHECKS_POLL_S=5 FAKE_GH_MERGE_FAIL_N=99
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a merge refused every time did not stop the flow"
case "$out" in
  *"could not merge https://github.com/gvitolocs/pokoin/pull/731"*"left open"*) ;;
  *) fail "the refused merge was not reported: $out" ;;
esac
[ "$(grep -c '^gh pr merge' "$calls")" = 4 ] \
  || fail "the merge ran $(grep -c '^gh pr merge' "$calls") times, not the first try plus three retries: $(cat "$calls")"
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
probes="$(grep -c '^ps -eo args$' "$calls" || true)"
[ "$probes" = "2" ] || fail "the busy probe ran $probes times: $(cat "$calls")"
no_admin

# A merge whose commit cannot be read is never published.
fresh FAKE_GH_MERGE_SHA=
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "an empty merge commit sha did not stop the flow"
case "$out" in *"could not read the merge commit"*) ;; *) fail "the empty merge commit was not reported: $out" ;; esac
no_admin

# ------------------------------------------------------------------- the run's limits
# The merge may not start once the run is past its own deadline: the pull request
# stays open, nothing is merged and no log of a merge is left.
fresh POKOIN_SITE_MAP_MERGE_BY_S=0
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "the merge deadline did not stop the flow"
case "$out" in
  *"reached its merge deadline"*"the pull request is left open and nothing was published"*) ;;
  *) fail "the merge deadline was not reported: $out" ;;
esac
no_merge
no_admin

# The merge deadline is looked at before every attempt, the retries included, and
# the two waits before the merge carry limits of their own: a run that waits the
# queue out past MERGE_BY_S stops at the merge and never asks gh for it. The queue
# is waited out for real here, because a deadline is counted by the clock and the
# fake sleep answers at once by default: four seconds of the deadline are left when
# the gate opens, the queue is busy for three pauses of two seconds, and the merge
# is then refused for having run out of time.
fresh POKOIN_SITE_MAP_MERGE_BY_S=8 POKOIN_SITE_MAP_BUSY_WAIT_S=600 \
  POKOIN_SITE_MAP_BUSY_POLL_S=2 FAKE_PS_BUSY_AFTER_N=3 FAKE_SLEEP_REAL_S=2
: > "$busy_file"
saved_started="$RUN_STARTED"
RUN_STARTED=$(( $(date +%s) - 4 ))
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
RUN_STARTED="$saved_started"
[ "$rc" -ne 0 ] || fail "a merge deadline spent while the queue was waited out did not stop the flow"
case "$out" in
  *"reached its merge deadline"*"the pull request is left open and nothing was published"*) ;;
  *) fail "the spent merge deadline was not reported: $out" ;;
esac
if [ "$(grep -c '^ps -eo args$' "$calls")" != 4 ]; then
  fail "the queue was probed $(grep -c '^ps -eo args$' "$calls") times, not four: $(cat "$calls")"
fi
if [ "$(grep -c '^sleep 2$' "$sleeps")" != 3 ]; then
  fail "the queue paused $(grep -c '^sleep 2$' "$sleeps") times, not three: $(cat "$sleeps")"
fi
no_merge
no_admin

# The run's clock is what the deadlines are counted from, so a run that started
# long ago has none left: the window closes and opens again with it.
saved_started="$RUN_STARTED"
RUN_STARTED=$(( $(date +%s) - 2000 ))
[ "$(promote_window_left)" -le 0 ] || fail "a run of 2000s still has a promote window open"
RUN_STARTED=$(( $(date +%s) - 1000 ))
[ "$(promote_window_left)" -gt 0 ] || fail "a run of 1000s has no promote window left"
RUN_STARTED="$saved_started"

# ------------------------------------------------------------------ the run's log
# One file per run, named by the run's UTC start time, folder 0700 and file 0600.
fresh POKOIN_SITE_MAP_LOG_DIR="$t/logs"
setup_log 2> "$t/log-setup.err"
[ -d "$t/logs" ] || fail "the log folder was never made: $(cat "$t/log-setup.err")"
[ "$(stat -c %a "$t/logs")" = 700 ] || fail "the log folder is not 0700: $(stat -c %a "$t/logs")"
[ "$(ls -1 "$t/logs" | wc -l)" = 1 ] || fail "the run left more than one log file"
log_name="$(ls -1 "$t/logs")"
if [[ ! "$log_name" =~ ^site-map-refresh-[0-9]{8}T[0-9]{6}Z\.log$ ]]; then
  fail "the log file is not named by its UTC start time: $log_name"
fi
[ "$(stat -c %a "$t/logs/$log_name")" = 600 ] || fail "the log file is not 0600: $(stat -c %a "$t/logs/$log_name")"

# A run that fails keeps the exit status of its work, and its log holds the
# messages the job printed.
fresh POKOIN_SITE_MAP_LOG_DIR="$t/logs-failed"
setup_log
rows_file "$checks_state" rust-gate=fail repo-gate=pass secret-gate=pass js-gate=pass
out="$(merge_pull_request 731 2>&1)" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a failing run did not keep its exit status"
failed_log="$t/logs-failed/$(ls -1 "$t/logs-failed")"
grep -q 'failed or was cancelled' "$failed_log" || fail "the log holds no message: $(cat "$failed_log")"
grep -q 'the run log is' "$failed_log" || fail "the log never said where it is: $(cat "$failed_log")"
# A message of the job carries its UTC time in the log file too, so the log reads
# as a timeline even when the journal is gone.
if ! grep -qE '[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z the rust-gate check failed' "$failed_log"; then
  fail "the log's message carries no UTC time: $(cat "$failed_log")"
fi

# What the job collected from a command — gh's merge answer here — goes to the
# journal and to the log file, and the journal gets it whether or not the log file
# could be written.
fresh POKOIN_SITE_MAP_LOG_DIR="$t/logs-block"
setup_log
out="$(merge_pull_request 731 2> "$t/block.err")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the merge did not complete: $out"
blocked_log="$t/logs-block/$(ls -1 "$t/logs-block")"
grep -q 'Merge performed successfully' "$blocked_log" || fail "gh's merge answer never reached the log: $(cat "$blocked_log")"
grep -q 'Merge performed successfully' "$t/block.err" || fail "gh's merge answer never reached the journal: $(cat "$t/block.err")"
# What the job itself said is in the log with its UTC time in front of it; what a
# command answered is in there as it came.
if ! grep -qE '[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z the required checks are green' "$blocked_log"; then
  fail "the log's own message carries no UTC time: $(cat "$blocked_log")"
fi
: > "$t/not-a-folder"
fresh POKOIN_SITE_MAP_LOG_DIR="$t/not-a-folder/logs"
setup_log
out="$(merge_pull_request 731 2> "$t/block-nolog.err")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the job stopped over its log: $out"
[ "$out" = "$merge_sha" ] || fail "the merge printed $out"
grep -q 'Merge performed successfully' "$t/block-nolog.err" \
  || fail "gh's merge answer never reached the journal without a log file: $(cat "$t/block-nolog.err")"

# The thirteenth run drops the oldest: twelve files stay, and the one just written
# is the newest of them. The fixtures are named from a date the run cannot reach,
# so the case does not depend on the hour or the day.
kept="$t/logs-kept"
mkdir -p "$kept"
for d in 01 02 03 04 05 06 07 08 09 10 11 12; do
  : > "$kept/site-map-refresh-200001${d}T000000Z.log"
done
fresh POKOIN_SITE_MAP_LOG_DIR="$kept"
setup_log
if [ -e "$kept/site-map-refresh-20000101T000000Z.log" ]; then
  fail "the oldest log survived the thirteenth run: $(ls -1 "$kept")"
fi
[ -e "$kept/site-map-refresh-20000102T000000Z.log" ] || fail "a log that had to stay is gone: $(ls -1 "$kept")"
[ "$(ls -1 "$kept" | wc -l)" = 12 ] || fail "the folder holds $(ls -1 "$kept" | wc -l) logs, not 12"
[ -e "$LOG_FILE" ] || fail "the log this run just wrote was dropped: $(ls -1 "$kept")"

# A folder that cannot be written costs one line and does not stop the job.
fresh POKOIN_SITE_MAP_LOG_DIR="$t/not-a-folder/logs"
setup_log 2> "$t/log-nodir.err"
[ -z "$LOG_FILE" ] || fail "the job kept a log file it could not write: $LOG_FILE"
grep -q 'could not be written' "$t/log-nodir.err" || fail "the unwritable folder was not reported: $(cat "$t/log-nodir.err")"
# stderr goes to its own file: the merge commit is what the job prints on stdout,
# and mixing the two would compare the journal with the commit.
out="$(merge_pull_request 731 2> "$t/nolog.err")" && rc=0 || rc=$?
[ "$rc" -eq 0 ] || fail "the job stopped over its log: $out"
[ "$out" = "$merge_sha" ] || fail "the merge printed $out"

# Nothing the Cloudflare env file holds reaches the log: the file is sourced,
# never printed, and the job does not trace its shell to print it either.
printf 'PAIN_CF_MARKER=never-logged\n' > "$t/cf.env"
POKOIN_CF_ENV_FILE="$t/cf.env" POKOIN_SITE_MAP_LOG_DIR="$t/logs-cf" \
  bash -c '. "$1/refresh-site-map.sh"; setup_log; say "the log started"; exit 0' _ "$here" \
  > "$t/cf.out" 2> "$t/cf.err" || fail "the sourced run did not finish: $(cat "$t/cf.err")"
cf_log="$t/logs-cf/$(ls -1 "$t/logs-cf")"
if grep -q 'PAIN_CF_MARKER' "$cf_log" "$t/cf.out" "$t/cf.err"; then
  fail "the Cloudflare env file reached the log"
fi
grep -q 'the log started' "$cf_log" || fail "the run's own messages never reached its log"
if grep -nE '(^|[[:space:]])set[[:space:]]+-[A-Za-z]*[xv]|BASH_XTRACEFD|bash[[:space:]]+-x' "$here/refresh-site-map.sh"; then
  fail "refresh-site-map.sh traces its shell"
fi

# Nothing left in the script pushes at main or asks gh to override the rules.
if grep -nE 'HEAD:main|--admin' "$here/refresh-site-map.sh"; then
  fail "refresh-site-map.sh still pushes at main or overrides the branch rules"
fi

# ------------------------------------------------- what has to hold before publishing
# A throwaway repository with a local bare origin — the fake remote: no network,
# no GitHub. It holds the two site map files, a commit the live version was built
# from and, on top of it, the merge commit origin/main points at. A middle commit
# of its own is what another website change on main looks like, and a file that
# moves between the two commits is what a rename on main looks like.
repo="$t/repo"
live_sha=""
merge_repo_sha=""
make_repo() { # [middle] [move: from=to]
  local middle="${1:-}" move="${2:-}" from to
  local -a first=(README.md "$SITE_MAP_JSON" "$SITE_MAP_IMAGES")
  rm -rf "$repo" "$t/origin.git" "$t/no-hooks"
  git init -q "$repo"
  git -C "$repo" symbolic-ref HEAD refs/heads/main
  git -C "$repo" config user.email "site-map-test@example.invalid"
  git -C "$repo" config user.name "site map test"
  git -C "$repo" config commit.gpgsign false
  git -C "$repo" config core.hooksPath "$t/no-hooks"
  mkdir -p "$repo/scripts" "$repo/market/public/data" "$t/no-hooks"
  cat > "$repo/scripts/publish-web.sh" <<'FAKEPUBLISH'
#!/usr/bin/env bash
# The publisher the job talks to: it records what it was asked for, and the wait
# it was handed, answers an upload and a promote. FAKE_PUBLISH_MOVE_ON_UPLOAD is
# how main moving on between the upload and the promote is modelled.
printf 'publish-web %s\n' "$*" >> "${FAKE_PUBLISH_LOG:?}"
printf 'publish-web ci-wait=%s\n' "${POKOIN_CI_WAIT_S:-unset}" >> "${FAKE_PUBLISH_LOG:?}"
move_main_on() {
  git -C . commit -q --allow-empty -m "main moved on" > /dev/null 2>&1 || :
  git -C . push -q origin HEAD:refs/heads/main > /dev/null 2>&1 || :
}
case "${1:-}" in
  --promote)
    # FAKE_PUBLISH_PROMOTE_FAIL_FROM refuses the promote from that number on, so a
    # case can let the first one through and refuse the one that goes back.
    n="$(cat "${FAKE_PUBLISH_PROMOTES_FILE:-/dev/null}" 2> /dev/null || echo 0)"
    # The count file is emptied between cases: an empty file reads as an empty text.
    n="${n:-0}"
    printf '%s\n' "$((n + 1))" > "${FAKE_PUBLISH_PROMOTES_FILE:-/dev/null}"
    if [ -n "${FAKE_PUBLISH_PROMOTE_FAIL_FROM:-}" ] && [ "$n" -ge "${FAKE_PUBLISH_PROMOTE_FAIL_FROM}" ]; then
      printf '%s\n' 'publish-web: the promote was refused' >&2
      exit 1
    fi
    printf '%s\n' "promoted $2"
    # The version that got traffic now. The job reads it back before it decides
    # whether to go back, so a promote has to move it — in both directions, since
    # going back is a promote of the older version.
    printf 'Created:     2026-12-05T00:00:00.000Z\nVersion(s):  (100%%) %s\n' "$2" \
      > "${FAKE_WRANGLER_DEPLOYMENTS_FILE:?}"
    exit 0 ;;
  "")
    printf '%s\n' 'publish-web: this fake needs a commit' >&2
    exit 2 ;;
esac
if [ -n "${FAKE_PUBLISH_MOVE_ON_UPLOAD:-}" ]; then move_main_on; fi
printf 'Worker Version ID: %s\n' "${FAKE_PUBLISH_UPLOADED_ID:-0b5a2c1e-1111-4222-8333-944455556666}"
printf 'Version Preview URL: https://%s-pokoin-web.example.workers.dev\n' \
  "${FAKE_PUBLISH_UPLOADED_ID:-0b5a2c1e-1111-4222-8333-944455556666}"
FAKEPUBLISH
  chmod +x "$repo/scripts/publish-web.sh"
  printf 'the live site map\n' > "$repo/$SITE_MAP_JSON"
  printf 'the live images\n' > "$repo/$SITE_MAP_IMAGES"
  printf 'the live tree\n' > "$repo/README.md"
  # A file that moves later has to be in the commit the live version was built
  # from, or there is nothing for git to call a rename.
  if [ -n "$move" ]; then
    from="${move%%=*}"
    mkdir -p "$(dirname "$repo/$from")"
    printf 'the file that moves\n' > "$repo/$from"
    first+=("$from")
  fi
  git -C "$repo" add -- "${first[@]}"
  git -C "$repo" commit -q -m "the commit the live version was built from"
  live_sha="$(git -C "$repo" rev-parse HEAD)"
  if [ -n "$move" ]; then
    to="${move##*=}"
    mkdir -p "$(dirname "$repo/$to")"
    git -C "$repo" mv "$from" "$to"
    git -C "$repo" commit -q -m "the file moves"
  fi
  if [ -n "$middle" ]; then
    mkdir -p "$(dirname "$repo/$middle")"
    printf 'another website change\n' > "$repo/$middle"
    git -C "$repo" add -- "$middle"
    git -C "$repo" commit -q -m "another website change"
  fi
  printf 'the merge site map\n' > "$repo/$SITE_MAP_JSON"
  printf 'the merge images\n' > "$repo/$SITE_MAP_IMAGES"
  git -C "$repo" add -- "$SITE_MAP_JSON" "$SITE_MAP_IMAGES"
  git -C "$repo" commit -q -m "the merge commit"
  merge_repo_sha="$(git -C "$repo" rev-parse HEAD)"
  git init -q --bare "$t/origin.git"
  git -C "$repo" remote add origin "$t/origin.git"
  git -C "$repo" push -q origin HEAD:refs/heads/main
  git -C "$repo" fetch -q origin
  printf '2026-12-01T00:00:00Z\t%s\t%s\tgreen\n' "$live_version_id" "$live_sha" > "$versions_log"
  printf 'Created:     2026-12-01T00:00:00.000Z\nVersion(s):  (100%%) %s\n' "$live_version_id" > "$deployments_file"
  printf 'Created:     2026-12-02T00:00:00.000Z\nVersion(s):  (100%%) %s\n' "$live_version_id" > "$deployments_late"
  cp "$repo/$SITE_MAP_JSON" "$live_body"
}

# repo_fresh NAME=value ...: a pristine repository and the knobs of the case.
# REPO_MIDDLE names the path the commit another website change is made of;
# REPO_MOVE names a file that moves between the live commit and the merge commit,
# written as from=to.
repo_fresh() {
  fresh "$@"
  make_repo "${REPO_MIDDLE:-}" "${REPO_MOVE:-}"
  export POKOIN_SITE_MAP_LIVE_URL="$live_url"
}

# run_publish [sha]: publish() in the repository, with everything it printed kept.
# The status it ended with is kept in $publish_rc, because a run that stops is what
# these cases are about and must not stop the test.
publish_rc=0
run_publish() {
  local sha="${1:-$merge_repo_sha}" rc=0
  ( cd "$repo" && publish "$sha" ) > "$t/publish.out" 2> "$t/publish.err" || rc=$?
  publish_rc="$rc"
  return 0
}

# no_upload / no_promote / one_promote_back: what a case must not have called.
no_upload() {
  if [ -s "$publish_calls" ]; then
    fail "publish-web was called although the job stopped before the upload: $(cat "$publish_calls")"
  fi
}

no_promote() {
  if grep -q -- '--promote' "$publish_calls"; then
    fail "the version was promoted although the job stopped: $(cat "$publish_calls")"
  fi
}

one_promote_back() {
  local n
  n="$(grep -c -- "--promote $live_version_id" "$publish_calls" || true)"
  [ "$n" = 1 ] || fail "the version that had traffic was promoted back $n times, not once: $(cat "$publish_calls")"
}

# no_promote_back: the version that had traffic was never promoted back, whatever
# the case decided about going back.
no_promote_back() {
  if grep -q -- "--promote $live_version_id" "$publish_calls"; then
    fail "the version that had traffic was promoted back although the job was not allowed to: $(cat "$publish_calls")"
  fi
}

# main has moved on between the merge and the upload: the merge stays, nothing is
# published, and the run succeeds because the next deploy carries the site map.
repo_fresh
printf 'someone else\n' > "$repo/other.txt"
git -C "$repo" add -- other.txt
git -C "$repo" commit -q -m "someone else landed"
git -C "$repo" push -q origin HEAD:refs/heads/main
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "main moving on did not leave the run alone: $rc $(cat "$t/publish.err")"
grep -q 'merged, not published: main has moved on; the new site map goes out with the next website deploy' \
  "$t/publish.err" || fail "main moving on was not reported: $(cat "$t/publish.err")"
no_upload
no_promote

# The version with traffic cannot be read at all.
repo_fresh FAKE_WRANGLER_RC=1
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "an unreadable live version did not fail the run"
grep -q 'the version with traffic now could not be read; nothing was published and the site is untouched' \
  "$t/publish.err" || fail "the unreadable live version was not reported: $(cat "$t/publish.err")"
no_upload
no_promote

# The version's commit is not in the publisher's log: there is nothing to compare
# with and no version to go back to.
repo_fresh
: > "$versions_log"
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a live version without a commit did not fail the run"
case "$(cat "$t/publish.err")" in
  *"the commit of the live version $live_version_id is not in"*) ;;
  *) fail "the missing commit was not reported: $(cat "$t/publish.err")" ;;
esac
no_upload
no_promote

# A commit the log records but git does not know: the same, and by name.
repo_fresh
printf '2026-12-01T00:00:00Z\t%s\t%s\tgreen\n' "$live_version_id" \
  "0000000000000000000000000000000000000000" > "$versions_log"
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a live commit unknown to git did not fail the run"
grep -q 'is unknown to git; nothing was published and the site is untouched' "$t/publish.err" \
  || fail "the unknown commit was not reported: $(cat "$t/publish.err")"
no_upload
no_promote

# git cannot answer the comparison: the run fails and publishes nothing.
repo_fresh
out="$( cd "$repo" && confirm_only_the_site_map_differs "$live_sha" "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" 2>&1 )" && rc=0 || rc=$?
[ "$rc" -ne 0 ] || fail "a comparison git cannot answer did not fail the run"
# $out is the text the run printed, so it is matched as text and not as a file.
case "$out" in
  *"git could not compare"*) ;;
  *) fail "the comparison failure was not reported: $out" ;;
esac
no_upload
no_promote

# main also holds another website change: the merge stays, nothing is published and
# the run succeeds, naming the first three of the changes.
repo_fresh REPO_MIDDLE=solid/src/app.jsx
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "another website change did not leave the run alone: $rc $(cat "$t/publish.err")"
grep -q 'merged, not published: main also holds other website changes (solid/src/app.jsx); the new site map goes out with the next website deploy' \
  "$t/publish.err" || fail "the other change was not reported: $(cat "$t/publish.err")"
no_upload
no_promote

# A file that moved out of solid/ into a folder the build reads nothing from is
# still a website change: git would call it a rename and name only where it landed,
# which is a blind folder, and the job would then publish. The comparison names both
# sides of a move, so the folder the file left is reported and nothing is published.
repo_fresh REPO_MOVE=solid/src/app.jsx=docs/app.jsx
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "the moved file did not leave the run alone: $rc $(cat "$t/publish.err")"
grep -q 'merged, not published: main also holds other website changes' "$t/publish.err" \
  || fail "the move was not reported: $(cat "$t/publish.err")"
grep -q 'solid/src/app.jsx' "$t/publish.err" \
  || fail "the folder the file left was not named: $(cat "$t/publish.err")"
no_upload
no_promote

# A change in a folder the website build reads nothing from is not a website
# change: the job publishes, and the publisher is handed the wait the run has left
# of its promote deadline and no more.
repo_fresh REPO_MIDDLE=docs/SEO.md POKOIN_CI_WAIT_S=9
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "a change in a folder the build reads nothing from stopped the run: $rc $(cat "$t/publish.err")"
grep -q 'promoted 0b5a2c1e-1111-4222-8333-944455556666' "$t/publish.err" || fail "the run did not promote: $(cat "$t/publish.err")"
grep -q 'the live site answers the four paths and /market/data/site-map.json is the file of' "$t/publish.err" \
  || fail "the live site was never confirmed: $(cat "$t/publish.err")"
grep -q '^publish-web ci-wait=9$' "$publish_calls" \
  || fail "the upload was not handed the wait the run has left: $(cat "$publish_calls")"
grep -qF -- "publish-web $merge_repo_sha" "$publish_calls" || fail "the upload was not handed the merge commit: $(cat "$publish_calls")"
# $live_url already carries the scheme, so the address is matched as it is.
grep -q "$live_url/market/data/site-map.json" "$curl_log" || fail "the live site was never asked for the site map: $(cat "$curl_log")"

# The upload's own wait is never longer than what is left of the promote deadline.
repo_fresh
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "the whole publish did not complete: $rc $(cat "$t/publish.err")"
ci_wait="$(sed -n 's/^publish-web ci-wait=//p' "$publish_calls" | head -1)"
case "$ci_wait" in '' | *[!0-9]*) fail "the upload was handed no wait at all: $(cat "$publish_calls")" ;; esac
[ "$ci_wait" -le 1320 ] || fail "the upload was handed a wait of ${ci_wait}s, past the promote deadline"
[ "$(grep -c -- '--promote' "$publish_calls")" = 1 ] || fail "the promote ran $(grep -c -- '--promote' "$publish_calls") times"

# main moves on between the upload and the promote: the uploaded version gets no
# traffic and the run fails.
repo_fresh FAKE_PUBLISH_MOVE_ON_UPLOAD=1
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "main moving on before the promote did not fail the run"
case "$(cat "$t/publish.err")" in
  *"not the merge commit"*"was uploaded but got no traffic"*) ;;
  *) fail "the upload without traffic was not reported: $(cat "$t/publish.err")" ;;
esac
if grep -q -- '--promote' "$publish_calls"; then
  fail "the version was promoted although main had moved on: $(cat "$publish_calls")"
fi

# The version with traffic is not the one this run measured any more: the same, by
# the other door.
repo_fresh FAKE_WRANGLER_LATE_AFTER_N=1
printf 'Created:     2026-12-03T00:00:00.000Z\nVersion(s):  (100%%) 7593dc2d-0e08-4723-8638-cdaec722a164\n' > "$deployments_late"
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a live version that changed did not fail the run"
case "$(cat "$t/publish.err")" in
  *"the version with traffic is 7593dc2d-0e08-4723-8638-cdaec722a164 now, not $live_version_id"*"got no traffic"*) ;;
  *) fail "the takeover was not reported: $(cat "$t/publish.err")" ;;
esac
if grep -q -- '--promote' "$publish_calls"; then
  fail "the version was promoted although another one had taken traffic: $(cat "$publish_calls")"
fi

# The run is past its promote deadline before the upload: nothing is uploaded and
# the site still runs the version it had.
repo_fresh POKOIN_SITE_MAP_PUBLISH_BY_S=0
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "the promote deadline did not stop the run"
grep -q 'reached its promote deadline before the upload; nothing was uploaded and the site still runs' "$t/publish.err" \
  || fail "the deadline was not reported: $(cat "$t/publish.err")"
no_upload
no_promote

# The preview does not answer: the version is left unpromoted and the run fails.
repo_fresh FAKE_CURL_PREVIEW_FAIL_N=99
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a preview that never answered did not fail the run"
case "$(cat "$t/publish.err")" in
  *"preview check failed; version 0b5a2c1e-1111-4222-8333-944455556666 left unpromoted"*) ;;
  *) fail "the failed preview was not reported: $(cat "$t/publish.err")" ;;
esac
no_promote

# After the promote the live site does not answer at all: five looks ten seconds
# apart, then — the version with traffic being still the one this run promoted —
# it goes back exactly once and the run says where things stand. The live site is
# asked six times in all: the first path of each of the five looks, and the first
# path once more after going back.
repo_fresh FAKE_CURL_LIVE_RC=22
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a live site that never answered did not fail the run"
case "$(cat "$t/publish.err")" in
  *"after promoting 0b5a2c1e-1111-4222-8333-944455556666 the live site did not answer as it should"*"the version with traffic now is $live_version_id"*"the site answers it: no"*) ;;
  *) fail "the rollback was not reported: $(cat "$t/publish.err")" ;;
esac
[ "$(grep -c 'sleep 10' "$sleeps")" = 4 ] || fail "the five looks were not ten seconds apart: $(cat "$sleeps")"
if [ "$(grep -c "^curl.*$live_url" "$curl_log")" != 6 ]; then
  fail "the live site was asked $(grep -c "^curl.*$live_url" "$curl_log") times: the five looks and the one after going back were expected: $(cat "$curl_log")"
fi
one_promote_back
if [ "$(grep -c -- '--promote' "$publish_calls")" != 2 ]; then
  fail "the promote ran $(grep -c -- '--promote' "$publish_calls") times: one forward and one back were expected: $(cat "$publish_calls")"
fi

# The site answers but the site map is not the file of the merge commit: the same
# way back, and the paths do answer once the comparison is left out.
repo_fresh
printf 'some other site map\n' > "$live_body"
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a site map that is not the merge commit's did not fail the run"
case "$(cat "$t/publish.err")" in
  *"the site answers it: yes"*) ;;
  *) fail "the rollback report did not say whether the site answers: $(cat "$t/publish.err")" ;;
esac
one_promote_back

# Going back fails: the job says so in capitals and with the command to run.
repo_fresh FAKE_CURL_LIVE_RC=22 FAKE_PUBLISH_PROMOTE_FAIL_FROM=1
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a failed rollback did not fail the run"
case "$(cat "$t/publish.err")" in
  *"GOING BACK TO $live_version_id FAILED. RUN: scripts/publish-web.sh --promote $live_version_id"*) ;;
  *) fail "the failed rollback was not reported: $(cat "$t/publish.err")" ;;
esac
one_promote_back

# The live site does not answer and, by the time the job reads what is up again,
# another version has traffic: going back would replace somebody else's version, so
# nothing is promoted, the version with traffic is named together with the command
# the run would have run, and the run fails.
repo_fresh FAKE_CURL_LIVE_RC=22 FAKE_WRANGLER_LATE_AFTER_N=2
printf 'Created:     2026-12-03T00:00:00.000Z\nVersion(s):  (100%%) 7593dc2d-0e08-4723-8638-cdaec722a164\n' \
  > "$deployments_late"
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a live site that never answered did not fail the run"
case "$(cat "$t/publish.err")" in
  *"after promoting 0b5a2c1e-1111-4222-8333-944455556666 the live site did not answer as it should"*"the version with traffic now is 7593dc2d-0e08-4723-8638-cdaec722a164 and not 0b5a2c1e-1111-4222-8333-944455556666, so nothing was promoted back"*"The command this run would have run is: scripts/publish-web.sh --promote $live_version_id"*) ;;
  *) fail "the refused rollback was not reported: $(cat "$t/publish.err")" ;;
esac
no_promote_back
if [ "$(grep -c -- '--promote' "$publish_calls")" != 1 ]; then
  fail "the promote ran $(grep -c -- '--promote' "$publish_calls") times: only the forward one was allowed: $(cat "$publish_calls")"
fi

# The promote was reported as a failure and the new version has traffic anyway: the
# run reads what is up before it decides, goes on with the look at the live site,
# and succeeds.
repo_fresh FAKE_PUBLISH_PROMOTE_FAIL_FROM=0 FAKE_WRANGLER_LATE_AFTER_N=2
printf 'Created:     2026-12-04T00:00:00.000Z\nVersion(s):  (100%%) 0b5a2c1e-1111-4222-8333-944455556666\n' \
  > "$deployments_late"
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "a promote that failed with the new version up did not go on: $rc $(cat "$t/publish.err")"
case "$(cat "$t/publish.err")" in
  *"publish-web called the promote of 0b5a2c1e-1111-4222-8333-944455556666 a failure, but 0b5a2c1e-1111-4222-8333-944455556666 has traffic"*"the live site answers the four paths"*) ;;
  *) fail "the promote that failed but took traffic was not reported: $(cat "$t/publish.err")" ;;
esac
if [ "$(grep -c -- '--promote' "$publish_calls")" != 1 ]; then
  fail "the promote ran $(grep -c -- '--promote' "$publish_calls") times, not once: $(cat "$publish_calls")"
fi
no_promote_back

# The promote was reported as a failure and the old version has traffic: there is
# nothing to go back from, so the run fails and names the version that is up.
repo_fresh FAKE_PUBLISH_PROMOTE_FAIL_FROM=0
run_publish
rc="$publish_rc"
[ "$rc" -ne 0 ] || fail "a promote that failed with the old version up did not fail the run"
case "$(cat "$t/publish.err")" in
  *"publish-web called the promote of 0b5a2c1e-1111-4222-8333-944455556666 a failure; the version with traffic is $live_version_id, not 0b5a2c1e-1111-4222-8333-944455556666"*) ;;
  *) fail "the failed promote was not reported: $(cat "$t/publish.err")" ;;
esac
no_promote_back
if [ "$(grep -c -- '--promote' "$publish_calls")" != 1 ]; then
  fail "the promote ran $(grep -c -- '--promote' "$publish_calls") times, not once: $(cat "$publish_calls")"
fi

# The live site is asked on the address the job defaults to when the variable is
# not set: https://pokoin.com. The fake curl keeps it off the network.
repo_fresh
unset POKOIN_SITE_MAP_LIVE_URL
run_publish
rc="$publish_rc"
[ "$rc" -eq 0 ] || fail "the default address did not work: $rc $(cat "$t/publish.err")"
grep -q 'https://pokoin.com/market/data/site-map.json' "$curl_log" || fail "the default address was not asked: $(cat "$curl_log")"

echo "refresh-site-map: ok"
