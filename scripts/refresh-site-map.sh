#!/usr/bin/env bash
# Weekly pokoin.com/sitemap refresh (pokoin-site-map-refresh.timer on nezopt).
#
#   scripts/refresh-site-map.sh            # run inside the site-map-refresh Paseo worktree
#
# Rebuilds market/public/data/site-map.json and site-map-images.json from the
# latest origin/main and the 15T catalog. When either file changed it commits,
# pushes a site-map-refresh/<timestamp> branch and opens a pull request against
# main with gh, waits for the required checks, waits out any deploy or publish
# already running, squash-merges the pull request with no admin rights and
# publishes the merge commit with scripts/publish-web.sh. Nothing reaches main
# any other way. It runs in its own Paseo worktree that nothing else uses, so
# resetting that tree is safe; it refuses to run in the canonical checkout or
# any other worktree.
#
#   POKOIN_SITE_MAP_CHECKS_APPEAR_S   bounds the wait for checks to appear (180)
#   POKOIN_SITE_MAP_CHECKS_POLL_S     how often they are looked for (10)
#   POKOIN_SITE_MAP_CHECKS_TIMEOUT_S  bounds the required-checks wait (600)
#   POKOIN_SITE_MAP_BUSY_WAIT_S       bounds the deploy/publish queue wait (600)
#   POKOIN_SITE_MAP_BUSY_POLL_S       how often that queue is re-checked (60)
# The sum of those waits, plus the rebuild, has to stay under the unit's
# 30-minute TimeoutStartSec; the defaults keep it under 25 minutes.
set -euo pipefail

# shellcheck source=/dev/null
. "$(dirname "${BASH_SOURCE[0]}")/lib/load-cf-env.sh"

die() { echo "refresh-site-map: $*" >&2; exit 1; }
say() { echo "== $(date -u +%FT%TZ) $*"; }

if [ -n "${WRANGLER:-}" ]; then
  WRANGLER_CMD=("$WRANGLER")
elif command -v wrangler >/dev/null 2>&1; then
  WRANGLER_CMD=(wrangler)
else
  WRANGLER_CMD=(npx --yes wrangler@4)
fi

if [ -n "${GH:-}" ]; then
  GH_CMD=("$GH")
else
  GH_CMD=(gh)
fi

GH_REPO=gvitolocs/pokoin
PR_TITLE="chore(market): weekly site map refresh"

# `gh pr create` prints the pull request URL; a bare number is accepted too.
parse_pr_number() {
  local n
  n="$(printf '%s' "$1" | grep -oE 'pull/[0-9]+' | tail -1 || true)"
  [ -n "$n" ] || n="$(printf '%s' "$1" | grep -oxE '[0-9]+' | tail -1 || true)"
  printf '%s' "${n#pull/}"
}

pr_url() {
  printf 'https://github.com/%s/pull/%s' "$GH_REPO" "$1"
}

parse_version_id() {
  printf '%s' "$1" | grep -oE 'Version ID: [0-9a-f-]{36}' | head -1 | awk '{print $3}'
}

parse_preview_url() {
  printf '%s' "$1" | grep -oE 'https://[^[:space:]]+workers\.dev' | head -1
}

# `wrangler deployments list` prints oldest first: the live version is the last one.
parse_production_version() {
  printf '%s' "$1" | grep -E '^Version\(s\):' | grep -oE '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}' | tail -1
}

preview_curl() {
  local url="$1"
  local attempt
  for attempt in 1 2 3 4 5; do
    if curl -fsS --max-time 30 -o /dev/null "$url"; then
      return 0
    fi
    if [ "$attempt" -lt 5 ]; then
      sleep 5
    fi
  done
  return 1
}

publish() {
  local commit="$1"
  local out id preview dep_out previous rollback_hint

  out="$(bash scripts/publish-web.sh "$commit" 2>&1)" || {
    printf '%s\n' "$out"
    die "publish-web upload failed"
  }
  printf '%s\n' "$out"

  id="$(parse_version_id "$out")"
  preview="$(parse_preview_url "$out")"
  [ -n "$id" ] || die "could not parse version id from publish output"
  [ -n "$preview" ] || die "could not parse preview URL from publish output"

  preview="${preview%/}"
  for path in / /marketplace /sitemap /market/data/site-map.json; do
    preview_curl "${preview}${path}" || die "preview check failed; version $id left unpromoted"
  done

  previous=""
  if dep_out="$("${WRANGLER_CMD[@]}" deployments list --name pokoin-web 2>&1)"; then
    previous="$(parse_production_version "$dep_out")"
  fi
  if [ -z "$previous" ]; then
    say "previous version unknown"
    rollback_hint="<previous>"
  else
    rollback_hint="$previous"
  fi

  bash scripts/publish-web.sh --promote "$id"
  say "promoted $id (main ${commit:0:12}); rollback: scripts/publish-web.sh --promote $rollback_hint"
}

# Opens the pull request that carries the rebuild and prints its number. gh
# answers with the pull request URL; a bare number is looked up by branch head.
open_pull_request() {
  local branch="$1" base="$2" out n
  out="$("${GH_CMD[@]}" pr create --repo "$GH_REPO" --base main --head "$branch" \
    --title "$PR_TITLE" \
    --body "Rebuilt the site map with scripts/refresh-site-map.sh (pokoin-site-map-refresh.timer). Base $base.")" \
    || die "could not open the pull request for $branch"
  n="$(parse_pr_number "$out")"
  if [ -z "$n" ]; then
    out="$("${GH_CMD[@]}" pr view "$branch" --repo "$GH_REPO" --json number --jq .number 2>/dev/null || true)"
    n="$(parse_pr_number "$out")"
  fi
  [ -n "$n" ] || die "could not read the pull request number for $branch"
  printf '%s\n' "$n"
}

# For a few seconds after the pull request opens GitHub has not registered the
# workflow runs yet, and `gh pr checks` answers "no checks reported" — with
# --required, which is how it is asked below, "no required checks reported" —
# and exits non-zero. On a healthy pull request that is not a failing check, so
# the watch first waits for the checks to appear. checks_appear is the poll the
# test puts a blanking fake gh behind.
checks_appear() {
  local n="$1" out
  local limit="${POKOIN_SITE_MAP_CHECKS_APPEAR_S:-180}"
  local poll="${POKOIN_SITE_MAP_CHECKS_POLL_S:-10}"
  local waited=0
  while :; do
    out="$("${GH_CMD[@]}" pr checks "$n" --repo "$GH_REPO" --required 2>&1 || true)"
    printf '%s\n' "$out" | grep -iE 'no (required )?checks reported' >/dev/null || return 0
    [ "$waited" -lt "$limit" ] || return 1
    say "the checks are not reported yet; looking again in ${poll}s (${waited}/${limit}s)" >&2
    sleep "$poll"
    waited=$((waited + poll))
  done
}

# `gh pr checks --watch` is non-zero when a required check fails and timeout
# gives 124 when the whole wait runs out; either way the pull request stays
# open for a person and the unit's alert drop-in reports the failure. Progress
# goes to stderr here: the caller reads the result off stdout.
wait_for_checks() {
  local n="$1" rc=0
  local limit="${POKOIN_SITE_MAP_CHECKS_TIMEOUT_S:-600}"
  checks_appear "$n" || die "the required checks never appeared on $(pr_url "$n"); the pull request is left open"
  timeout "$limit" "${GH_CMD[@]}" pr checks "$n" --repo "$GH_REPO" --required --watch --fail-fast 1>&2 || rc=$?
  [ "$rc" -ne 124 ] || say "the required checks did not finish within ${limit}s" >&2
  return "$rc"
}

# Another job's deploy or publish owns the web release, so wait it out rather
# than promoting over it. busy_now is the probe the test puts a fake ps behind;
# grep reads to the end instead of -q, whose early exit pipefail would report.
busy_now() {
  local out
  out="$(ps -eo args 2>/dev/null)" || return 1
  printf '%s\n' "$out" | grep -E '[d]eploy-pokoin-rust|[p]ublish-web' >/dev/null
}

wait_for_idle() {
  local limit="${POKOIN_SITE_MAP_BUSY_WAIT_S:-600}"
  local poll="${POKOIN_SITE_MAP_BUSY_POLL_S:-60}"
  local waited=0
  while busy_now; do
    [ "$waited" -lt "$limit" ] || return 1
    say "a deploy or publish is running; waiting ${poll}s (${waited}/${limit}s)" >&2
    sleep "$poll"
    waited=$((waited + poll))
  done
  return 0
}

# Checks green and the queue free: squash-merge with no admin rights, then
# report the merge commit, which is the commit publish() gets.
merge_pull_request() {
  local n="$1" url sha
  url="$(pr_url "$n")"
  wait_for_checks "$n" || die "required checks are not green on $url; the pull request is left open"
  wait_for_idle || die "a deploy or publish was still queued; $url is left open"
  # gh pr merge writes its own confirmation to stdout: it goes to stderr so the
  # merge commit below is the only thing this function prints.
  "${GH_CMD[@]}" pr merge "$n" --repo "$GH_REPO" --squash --delete-branch 1>&2 \
    || die "could not merge $url"
  sha="$("${GH_CMD[@]}" pr view "$n" --repo "$GH_REPO" --json mergeCommit --jq .mergeCommit.oid 2>/dev/null || true)"
  [ -n "$sha" ] || die "could not read the merge commit of $url"
  printf '%s\n' "$sha"
}

# The checkout below rewrites this file mid-run: everything lives in main(),
# which bash has parsed in full before the first git command.
main() {
  HERE="$(cd "$(dirname "$0")/.." && pwd)"
  CANONICAL="${POKOIN_WEB_CANONICAL:-/home/nez/Projects/Startup/Pokoin/pokoin-web}"
  [[ "$HERE" != "$CANONICAL" ]] || die "never run in the canonical checkout; use the site-map-refresh Paseo worktree"
  [[ "$(basename "$HERE")" == "site-map-refresh" ]] || die "$HERE is not the site-map-refresh worktree (this script resets its tree)"
  cd "$HERE"

  MAP=market/public/data/site-map.json
  IMAGES=market/public/data/site-map-images.json

  say "sync to origin/main"
  git fetch -q origin
  git reset -q --hard
  git clean -qfd -- market/public/data
  git checkout -q --detach origin/main
  base="$(git rev-parse HEAD)"

  node scripts/build-site-map.mjs
  if git diff --quiet -- "$MAP" "$IMAGES"; then
    say "site map unchanged on $base — nothing to publish"
    exit 0
  fi
  node --test market/src/site-map-graph.test.js

  git add -- "$MAP" "$IMAGES"
  git commit -q -m "$PR_TITLE" \
    -m "Rebuilt $MAP and $IMAGES with scripts/refresh-site-map.sh (pokoin-site-map-refresh.timer)."

  branch="site-map-refresh/$(date -u +%Y%m%dT%H%M%SZ)"
  say "pushing $branch"
  git push -q origin "HEAD:refs/heads/$branch" || die "could not push $branch"

  n="$(open_pull_request "$branch" "$base")"
  say "opened $(pr_url "$n") for $branch"

  merge_sha="$(merge_pull_request "$n")"
  say "merged $merge_sha; publishing"
  publish "$merge_sha"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
  exit
fi
