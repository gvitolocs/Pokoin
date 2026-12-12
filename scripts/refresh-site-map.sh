#!/usr/bin/env bash
# Weekly pokoin.com/sitemap refresh (pokoin-site-map-refresh.timer on nezopt).
#
#   scripts/refresh-site-map.sh            # run inside the site-map-refresh Paseo worktree
#
# Rebuilds market/public/data/site-map.json and site-map-images.json from the
# latest origin/main and the 15T catalog. When either file changed it commits,
# pushes a site-map-refresh/<timestamp> branch and opens a pull request against
# main with gh, waits until every required check has reported success on that
# pull request, waits out any deploy or publish already running, squash-merges
# the pull request with no admin rights and publishes the merge commit with
# scripts/publish-web.sh. Nothing reaches main any other way. It runs in its own
# Paseo worktree that nothing else uses, so resetting that tree is safe; it
# refuses to run in the canonical checkout or any other worktree.
#
#   POKOIN_SITE_MAP_CHECKS_POLL_S     how often the required checks are looked at (10)
#   POKOIN_SITE_MAP_CHECKS_TIMEOUT_S  bounds the required-checks wait, counted from
#                                     the start of that wait (600)
#   POKOIN_SITE_MAP_BUSY_WAIT_S       bounds the deploy/publish queue wait (600)
#   POKOIN_SITE_MAP_BUSY_POLL_S       how often that queue is re-checked (60)
#   POKOIN_SITE_MAP_MERGE_BY_S        no merge attempt may start later than this many
#                                     seconds into the run (720)
#   POKOIN_SITE_MAP_PUBLISH_BY_S      the promote may not happen later than this many seconds into the run (1320)
#   POKOIN_SITE_MAP_LIVE_URL          the address the live site is asked on (https://pokoin.com)
#   POKOIN_SITE_MAP_LOG_DIR           where the run's own log file goes
#                                     (~/.local/state/pokoin-site-map)
#
# Being stopped in the middle of a publish is the one thing that must not happen,
# so the run carries deadlines of its own: no merge attempt may start later than
# MERGE_BY_S seconds into the run, and the promote may not happen later than
# PUBLISH_BY_S seconds into the run, the upload's own wait for the merge commit's
# checks capped at what is left of the second. The two waits before the merge carry
# limits of their own, counted from the moment each of them starts, so a run that
# spent time earlier can come to the merge with MERGE_BY_S spent and then stop
# there, the pull request left open. The bounded waits add up to at most 600s for
# the required checks, 600s for the deploy queue, 30s for the three merge retries,
# at most PUBLISH_BY_S for the upload, 680s for the four preview checks (five looks
# of 30s and four pauses of 5s each) and 340s for the live site (five looks of four
# paths at 15s each and four pauses of 10s). The preview retries are the one step no
# deadline bounds, so a run that spends all of them ends near 2000s and may be
# stopped from outside before it promotes: nothing has traffic then, and the site
# still runs the version it had. A healthy run waits only a few minutes.
set -euo pipefail

# shellcheck source=/dev/null
. "$(dirname "${BASH_SOURCE[0]}")/lib/load-cf-env.sh"

# The run's clock: every deadline below is counted from this moment, so a step
# that changes something outside can never start too late for the unit to finish.
RUN_STARTED="$(date +%s)"
seconds_left() { printf '%s' "$(( $1 - $(date +%s) + RUN_STARTED ))"; }

# The run's promote window: seconds left of the moment the promote is still allowed.
# The upload may not start once it is closed either, because a version uploaded with
# no window left is a version nobody will look at.
promote_window_left() { seconds_left "${POKOIN_SITE_MAP_PUBLISH_BY_S:-1320}"; }

# The run's own log: every line the job prints also lands in one file per run,
# named by the run's UTC start time. The directory is set up before anything else
# and nothing in it points into the checkout, which this script resets mid-run.
# A directory that cannot be written costs one line and nothing else: the exit
# status of the run stays the one of the work, not of the logging.
LOG_FILE=""
LOG_KEPT=12

# Appends one line to the run's log. A write that fails stays quiet: the message
# is already on stderr and the run must not stop over its log.
log_line() {
  if [ -z "$LOG_FILE" ]; then return 0; fi
  { printf '%s\n' "$*" >> "$LOG_FILE"; } 2> /dev/null || :
  return 0
}

# Prints output the job collected — a whole command's answer — to the journal and
# to the run's log. The journal gets it whether or not the log file exists.
log_block() {
  if [ -z "${1:-}" ]; then return 0; fi
  printf '%s\n' "$1" >&2
  log_line "$1"
}

# Opens this run's log file and drops everything past the newest LOG_KEPT. The
# names sort by the timestamp they hold, so the oldest are the first to go.
setup_log() {
  local dir="${POKOIN_SITE_MAP_LOG_DIR:-$HOME/.local/state/pokoin-site-map}"
  local stale f
  # Absolute from here on: main() changes into the checkout and resets it, and a
  # relative log path would then point somewhere else.
  if [ "${dir#/}" = "$dir" ]; then dir="$PWD/$dir"; fi
  LOG_FILE="$dir/site-map-refresh-$(date -u +%Y%m%dT%H%M%SZ).log"
  # The umask keeps the folder and the file at 0700 and 0600 from the first
  # moment they exist; the chmods cover a folder or file that is already there.
  if ! { ( umask 077; mkdir -p "$dir" ) && chmod 700 "$dir" \
    && ( umask 077; : > "$LOG_FILE" ) && chmod 600 "$LOG_FILE"; } 2> /dev/null; then
    LOG_FILE=""
    echo "refresh-site-map: the run log could not be written in $dir; the job goes on without it" >&2
    return 0
  fi
  # ls prints the names with the folder in front, so they are removed as they come.
  stale="$(ls -1 "$dir"/site-map-refresh-*.log 2> /dev/null | sort \
    | awk -v keep="$LOG_KEPT" '{ names[NR] = $0 } END { for (i = 1; i <= NR - keep; i++) print names[i] }')" || stale=""
  while IFS= read -r f; do
    if [ -n "$f" ]; then rm -f -- "$f"; fi
  done <<< "$stale"
  log_line "the run log is $LOG_FILE"
  return 0
}

# Every message of the job carries its UTC time, on stderr and in the log file
# alike, so the log reads as a timeline even when the journal is gone. What a
# command answered is logged as it came, without a time of our own in front of it.
die() { echo "refresh-site-map: $*" >&2; log_line "$(date -u +%FT%TZ) $*"; exit 1; }
say() {
  local t
  t="$(date -u +%FT%TZ)"
  echo "== $t $*" >&2
  log_line "$t $*"
}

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

# The checks main requires, by the name GitHub reports them on the pull request
# (the same list as scripts/ci-required-checks). A name the pull request does not
# list yet counts as still waiting, never as fine.
REQUIRED_CHECKS=(rust-gate repo-gate secret-gate js-gate)

# The two files this job owns, and the address the live site is asked on.
SITE_MAP_JSON=market/public/data/site-map.json
SITE_MAP_IMAGES=market/public/data/site-map-images.json

# Top-level folders the website build reads nothing from, so a change in one of
# them cannot be why the live site would differ. What the build does read is
# scripts/build-web.sh — index.html, home/, audit/, explorer/, download/,
# bimi.svg, the root robots.txt, llms.txt, site.webmanifest, the generated
# sitemaps, and market/ and solid/ — plus what solid/vite.config.js imports
# (content/, scripts/) and what wrangler.pokoin-web.jsonc takes as its main
# (workers/). A folder this run is not sure of is not on the list.
BLIND_FOLDERS=(.github .githooks bench brand deploy docs pokoin-rust specs tools)

# The four paths the version preview is checked on, and the live site after the
# promote. The last one is the site map itself: it has to be the file of the
# merge commit, not merely a page that answers.
SITE_PATHS=(/ /marketplace /sitemap /market/data/site-map.json)
SITE_MAP_PATH=/market/data/site-map.json

# The log scripts/publish-web.sh keeps: one line per version it uploaded or
# promoted, <UTC><TAB><version id><TAB><commit><TAB><kind>. The commit is "-" for
# a version this host did not upload.
VERSIONS_LOG="${POKOIN_WEB_VERSIONS_LOG:-$HOME/pokoin-deploy/web-versions.tsv}"

# The rows gh answers for the pull request's checks: one "name<TAB>bucket" line
# per check. gh has jq built in, so it does the picking and this script does not
# parse JSON of its own. The query is asked for exactly like this: a fake gh in
# the test answers any other text with a failure.
CHECK_ROWS_JQ='.[] | [.name, .bucket] | @tsv'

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

# The version that has traffic now, or nothing when wrangler does not answer or
# its answer holds no version. The callers test what they get, so this never
# fails: a pipeline whose grep finds nothing would otherwise end the run.
live_version() {
  local out
  out="$("${WRANGLER_CMD[@]}" deployments list --name pokoin-web 2>&1)" || return 0
  parse_production_version "$out" || :
  return 0
}

# The commit a version was built from, as the publisher's own log records it: the
# line for this version id whose commit is a full 40-character id.
live_commit_of() {
  awk -F'\t' -v id="$1" '$2 == id && length($3) == 40 && $3 ~ /^[0-9a-f]+$/ { print $3; exit }' \
    "$VERSIONS_LOG" 2> /dev/null || true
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

# One look at the four paths on an address, the site map compared byte for byte
# with `want` (the blob id of the merge commit's file). An empty `want` skips the
# comparison and only asks whether the paths answer. Every look has its own limit.
live_paths_ok() {
  local base="$1" want="$2" path got
  base="${base%/}"
  for path in "${SITE_PATHS[@]}"; do
    if [ "$path" = "$SITE_MAP_PATH" ] && [ -n "$want" ]; then
      got="$(curl -fsS --max-time 15 "$base$path" 2> /dev/null | git hash-object --stdin)" || return 1
      [ "$got" = "$want" ] || return 1
      continue
    fi
    curl -fsS --max-time 15 -o /dev/null "$base$path" 2> /dev/null || return 1
  done
  return 0
}

# Up to five looks at the live site, ten seconds apart. The promote has already
# happened by now, so this is the step that decides whether it stays.
live_site_answers() {
  local base="$1" want="$2" attempt
  for attempt in 1 2 3 4 5; do
    if live_paths_ok "$base" "$want"; then
      return 0
    fi
    if [ "$attempt" -lt 5 ]; then
      sleep 10
    fi
  done
  return 1
}

# The live site did not answer as it should after the promote. Going back may not
# replace a version somebody else put up, so the version with traffic is read
# first: only the one this run promoted goes back, and only while it still has
# traffic. Any other answer — another version, or none that can be read — leaves
# the site as it is, says which version has traffic and what the command would
# have been, and fails the run. Looking at the four paths once more without the
# comparison is the last word of a run that did go back. Exiting 1 is always the
# last word of this function.
roll_back_and_report() {
  local uploaded="$1" why="$2" out back=0 now="" answering="no"
  now="$(live_version)"
  if [ "$now" != "$uploaded" ]; then
    say "after promoting $uploaded the live site did not answer as it should ($why); the version with traffic now is ${now:-unknown} and not $uploaded, so nothing was promoted back. The command this run would have run is: scripts/publish-web.sh --promote $LIVE_VERSION_ID"
    exit 1
  fi
  if out="$(bash scripts/publish-web.sh --promote "$LIVE_VERSION_ID" 2>&1)"; then
    log_block "$out"
  else
    back=1
    log_block "${out:-publish-web gave no answer}"
  fi
  now="$(live_version)"
  if live_paths_ok "${POKOIN_SITE_MAP_LIVE_URL:-https://pokoin.com}" ""; then
    answering="yes"
  fi
  say "after promoting $uploaded the live site did not answer as it should ($why); the version with traffic now is ${now:-unknown} and the site answers it: $answering"
  if [ "$back" -ne 0 ]; then
    say "GOING BACK TO $LIVE_VERSION_ID FAILED. RUN: scripts/publish-web.sh --promote $LIVE_VERSION_ID"
  fi
  exit 1
}

# What has to be true before the job uploads anything. The first and the third
# leave the merge in place and publish nothing with the run succeeding; the
# second and a git that cannot answer are faults of this run and fail it.
LIVE_VERSION_ID=""
LIVE_VERSION_SHA=""

# The merge commit has to be origin/main itself.
confirm_main_is_the_merge() {
  local merge="$1" head
  git fetch -q origin || die "origin could not be fetched; nothing was published and the site is untouched"
  head="$(git rev-parse --verify origin/main 2> /dev/null)" \
    || die "origin/main could not be read; nothing was published and the site is untouched"
  [ "$head" = "$merge" ] || {
    say "merged, not published: main has moved on; the new site map goes out with the next website deploy"
    return 1
  }
}

# The version with traffic now, the commit it was built from, and that commit's
# being known to git: without all three there is nothing to compare with and no
# version to go back to.
confirm_live_version_known() {
  LIVE_VERSION_ID="$(live_version)"
  [ -n "$LIVE_VERSION_ID" ] \
    || die "the version with traffic now could not be read; nothing was published and the site is untouched"
  LIVE_VERSION_SHA="$(live_commit_of "$LIVE_VERSION_ID")"
  [ -n "$LIVE_VERSION_SHA" ] \
    || die "the commit of the live version $LIVE_VERSION_ID is not in $VERSIONS_LOG; nothing was published and the site is untouched"
  git rev-parse --verify "${LIVE_VERSION_SHA}^{commit}" > /dev/null 2>&1 \
    || die "the commit $LIVE_VERSION_SHA of the live version $LIVE_VERSION_ID is unknown to git; nothing was published and the site is untouched"
}

# A path that cannot end up in the website.
path_cannot_change_the_site() {
  local p="$1" allowed
  for allowed in "$SITE_MAP_JSON" "$SITE_MAP_IMAGES"; do
    if [ "$p" = "$allowed" ]; then return 0; fi
  done
  for allowed in "${BLIND_FOLDERS[@]}"; do
    case "$p" in "$allowed"/*) return 0 ;; esac
  done
  return 1
}

# The first three of the names, for a message that has to stay short.
first_names() {
  local out="" one count=0
  for one in "$@"; do
    count=$((count + 1))
    if [ "$count" -gt 3 ]; then break; fi
    out="${out:+$out, }$one"
  done
  printf '%s' "$out"
}

# Between the live commit and the merge commit only the site map may differ. The
# comparison names both sides of a move (--no-renames): a file git would call a
# rename into docs/ still left solid/, and a blind folder never hides where the
# file came from.
confirm_only_the_site_map_differs() {
  local live="$1" merge="$2" changed p others=()
  changed="$(git diff --name-only --no-renames "$live" "$merge" 2> /dev/null)" \
    || die "git could not compare $live with $merge; nothing was published and the site is untouched"
  while IFS= read -r p; do
    if [ -z "$p" ]; then continue; fi
    if ! path_cannot_change_the_site "$p"; then others+=("$p"); fi
  done <<< "$changed"
  if [ "${#others[@]}" -eq 0 ]; then return 0; fi
  say "merged, not published: main also holds other website changes ($(first_names "${others[@]}")); the new site map goes out with the next website deploy"
  return 1
}

# Just before the promote: main must still be the merge commit and the version
# with traffic must still be the one this run measured. origin/main is fetched
# again, because the last fetch was before the upload and a main that moved on in
# between is exactly what this looks for.
confirm_still_safe_to_promote() {
  local merge="$1" uploaded="$2" head id
  git fetch -q origin \
    || die "origin could not be fetched before the promote; version $uploaded was uploaded but got no traffic"
  head="$(git rev-parse --verify origin/main 2> /dev/null)" \
    || die "origin/main could not be read; version $uploaded was uploaded but got no traffic"
  [ "$head" = "$merge" ] \
    || die "origin/main is $head now, not the merge commit; version $uploaded was uploaded but got no traffic"
  id="$(live_version)"
  [ "$id" = "$LIVE_VERSION_ID" ] \
    || die "the version with traffic is ${id:-unknown} now, not $LIVE_VERSION_ID; version $uploaded was uploaded but got no traffic"
}

publish() {
  local commit="$1" out id preview ci_wait left path base want now

  confirm_main_is_the_merge "$commit" || exit 0
  confirm_live_version_known
  confirm_only_the_site_map_differs "$LIVE_VERSION_SHA" "$commit" || exit 0

  # The site map of the merge commit, read before anything is uploaded: the live
  # look below compares with it, and a run that cannot read it uploads nothing
  # rather than putting up a version it cannot vouch for.
  base="${POKOIN_SITE_MAP_LIVE_URL:-https://pokoin.com}"
  want="$(git show "$commit:$SITE_MAP_JSON" 2> /dev/null | git hash-object --stdin)" \
    || die "the site map of $commit could not be read; nothing was uploaded and the site still runs $LIVE_VERSION_ID"

  # The upload waits for the merge commit's own checks. It may wait no longer than
  # what is left of the run's promote deadline, or the promote would be refused
  # for having run out of time.
  ci_wait="${POKOIN_CI_WAIT_S:-3600}"
  left="$(promote_window_left)"
  [ "$left" -gt 0 ] \
    || die "the run reached its promote deadline before the upload; nothing was uploaded and the site still runs $LIVE_VERSION_ID"
  if [ "$ci_wait" -gt "$left" ]; then ci_wait="$left"; fi
  out="$(POKOIN_CI_WAIT_S="$ci_wait" bash scripts/publish-web.sh "$commit" 2>&1)" || {
    log_block "$out"
    die "publish-web upload failed"
  }
  log_block "$out"

  # set -e would end the run on a parser's failing pipeline before these messages.
  id="$(parse_version_id "$out")" || id=""
  preview="$(parse_preview_url "$out")" || preview=""
  [ -n "$id" ] || die "could not parse version id from publish output"
  [ -n "$preview" ] || die "could not parse preview URL from publish output"

  preview="${preview%/}"
  for path in "${SITE_PATHS[@]}"; do
    preview_curl "${preview}${path}" || die "preview check failed; version $id left unpromoted"
  done

  left="$(promote_window_left)"
  [ "$left" -gt 0 ] \
    || die "the run reached its promote deadline; version $id was uploaded but got no traffic and the site still runs $LIVE_VERSION_ID"
  confirm_still_safe_to_promote "$commit" "$id"

  # A promote that failed does not prove what has traffic, so the version with
  # traffic is read before the run decides: the new one up means the live site is
  # looked at all the same, anything else stops the run and names what is up.
  if out="$(bash scripts/publish-web.sh --promote "$id" 2>&1)"; then
    log_block "$out"
  else
    log_block "${out:-publish-web gave no answer}"
    now="$(live_version)"
    if [ "$now" = "$id" ]; then
      say "publish-web called the promote of $id a failure, but $id has traffic; the live site is looked at all the same"
    elif [ -z "$now" ]; then
      die "publish-web called the promote of $id a failure and the version with traffic could not be read"
    else
      die "publish-web called the promote of $id a failure; the version with traffic is $now, not $id"
    fi
  fi
  say "promoted $id (main ${commit:0:12}); the version with traffic before was $LIVE_VERSION_ID"

  # The site has traffic on the new version now, so it is asked for the same four
  # paths as the preview, and the site map has to be the merge commit's own.
  if ! live_site_answers "$base" "$want"; then
    roll_back_and_report "$id" "the four paths did not answer, or $SITE_MAP_PATH was not the file of the merge commit"
  fi
  say "the live site answers the four paths and $SITE_MAP_PATH is the file of $commit"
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

# One look at the pull request's checks, as rows gh itself picked out of its
# answer. An answer that cannot be read — gh failing, an empty answer — gives no
# rows, which the caller reads as "nothing reported yet", never as a success.
check_rows() {
  local n="$1"
  "${GH_CMD[@]}" pr checks "$n" --repo "$GH_REPO" --json name,bucket --jq "$CHECK_ROWS_JQ" 2> /dev/null || true
  return 0
}

# Waits until every name in REQUIRED_CHECKS has reported success (the pass
# bucket). GitHub creates the checks that wait for other jobs only once those end,
# so a name that is not listed yet is still waiting; one that failed, was
# cancelled or was skipped stops the wait at once and names the check and the
# pull request, which stays open. A bucket nobody knows counts as still waiting,
# like a name that is not listed. An answer that cannot be read is looked at
# again until POKOIN_SITE_MAP_CHECKS_TIMEOUT_S runs out, and then the message
# names the checks that are still missing. Progress goes to stderr and to the run
# log: the caller reads the result off stdout.
wait_for_checks() {
  local n="$1" url states name row_name row_bucket good bad left started
  local limit="${POKOIN_SITE_MAP_CHECKS_TIMEOUT_S:-600}"
  local poll="${POKOIN_SITE_MAP_CHECKS_POLL_S:-10}"
  local missing=()
  url="$(pr_url "$n")"
  # The limit is the clock of this wait, not of the run: whatever the run spent
  # before this point, the wait itself gets the whole limit. The bound is the
  # clock and not a sum of the pauses, so a pause of 0s still ends the wait at the
  # limit instead of looking for ever.
  started="$(date +%s)"
  while :; do
    states="$(check_rows "$n")"
    missing=()
    for name in "${REQUIRED_CHECKS[@]}"; do
      good=""
      bad=""
      while IFS=$'\t' read -r row_name row_bucket; do
        if [ "$row_name" != "$name" ]; then continue; fi
        case "$row_bucket" in
          pass) good=yes ;;
          fail | cancel) bad="failed or was cancelled" ;;
          skipping) if [ -z "$bad" ]; then bad="was skipped"; fi ;;
        esac
      done <<< "$states"
      if [ -n "$bad" ]; then
        die "the $name check $bad on $url; the pull request is left open"
      fi
      if [ -z "$good" ]; then missing+=("$name"); fi
    done
    if [ "${#missing[@]}" -eq 0 ]; then
      say "the required checks are green on $url"
      return 0
    fi
    left=$(( started + limit - $(date +%s) ))
    if [ "$left" -le 0 ]; then
      die "the required checks did not finish within ${limit}s of waiting; still missing: ${missing[*]} ($url is left open)"
    fi
    say "still waiting for ${missing[*]}; looking again in ${poll}s ($(( limit - left ))/${limit}s of waiting)"
    sleep "$poll"
  done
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
    say "a deploy or publish is running; waiting ${poll}s (${waited}/${limit}s)"
    sleep "$poll"
    waited=$((waited + poll))
  done
  return 0
}

# Checks green, the run's own deadline not yet reached and the queue free:
# squash-merge with no admin rights, then report the merge commit, which is the
# commit publish() gets. A merge GitHub refuses although the four are green is
# tried again at most three times with the same pause; after that the pull
# request stays open. The deadline is looked at before every attempt, the retries
# included: the two waits are bounded by their own clocks, so a run can come to
# the merge with its MERGE_BY_S seconds spent, and then nothing is merged.
merge_pull_request() {
  local n="$1" url sha out poll merge_by retries=3 attempt=0
  url="$(pr_url "$n")"
  poll="${POKOIN_SITE_MAP_CHECKS_POLL_S:-10}"
  merge_by="${POKOIN_SITE_MAP_MERGE_BY_S:-720}"
  [ "$(seconds_left "$merge_by")" -gt 0 ] \
    || die "the run reached its merge deadline; the pull request is left open and nothing was published"
  wait_for_checks "$n"
  wait_for_idle || die "a deploy or publish was still queued; $url is left open"
  while :; do
    [ "$(seconds_left "$merge_by")" -gt 0 ] \
      || die "the run reached its merge deadline; the pull request is left open and nothing was published"
    # gh pr merge writes its own confirmation: it is captured and logged rather
    # than printed, so the merge commit below stays the only thing this function
    # prints on stdout.
    if out="$("${GH_CMD[@]}" pr merge "$n" --repo "$GH_REPO" --squash --delete-branch 2>&1)"; then
      if [ -n "$out" ]; then log_block "$out"; fi
      break
    fi
    attempt=$((attempt + 1))
    if [ "$attempt" -gt "$retries" ]; then
      die "could not merge $url after $((retries + 1)) tries; the pull request is left open"
    fi
    say "GitHub refused the merge of $url (${out:-it gave no answer}); trying again in ${poll}s"
    sleep "$poll"
  done
  sha="$("${GH_CMD[@]}" pr view "$n" --repo "$GH_REPO" --json mergeCommit --jq .mergeCommit.oid 2> /dev/null || true)"
  [ -n "$sha" ] || die "could not read the merge commit of $url"
  printf '%s\n' "$sha"
}

# The checkout below rewrites this file mid-run: everything lives in main(),
# which bash has parsed in full before the first git command.
main() {
  setup_log
  HERE="$(cd "$(dirname "$0")/.." && pwd)"
  CANONICAL="${POKOIN_WEB_CANONICAL:-/home/nez/Projects/Startup/Pokoin/pokoin-web}"
  [[ "$HERE" != "$CANONICAL" ]] || die "never run in the canonical checkout; use the site-map-refresh Paseo worktree"
  [[ "$(basename "$HERE")" == "site-map-refresh" ]] || die "$HERE is not the site-map-refresh worktree (this script resets its tree)"
  cd "$HERE"

  say "sync to origin/main"
  git fetch -q origin
  git reset -q --hard
  git clean -qfd -- market/public/data
  git checkout -q --detach origin/main
  base="$(git rev-parse HEAD)"

  node scripts/build-site-map.mjs
  if git diff --quiet -- "$SITE_MAP_JSON" "$SITE_MAP_IMAGES"; then
    say "site map unchanged on $base — nothing to publish"
    exit 0
  fi
  node --test market/src/site-map-graph.test.js

  git add -- "$SITE_MAP_JSON" "$SITE_MAP_IMAGES"
  git commit -q -m "$PR_TITLE" \
    -m "Rebuilt $SITE_MAP_JSON and $SITE_MAP_IMAGES with scripts/refresh-site-map.sh (pokoin-site-map-refresh.timer)."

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
