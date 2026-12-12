#!/usr/bin/env bash
# check-release-hold.sh <remote name>: does this push publish a commit that is held for its release day?
#
# Some changes are published on the day of their release. Every commit of such a change carries this line:
#
#     Release: hold
#
# Any line of the message that is nothing but that holds the commit, wherever it stands: any case, spaces and tabs
# before it, inside it and after it, a CR at its end. The words inside a sentence, a quoted "Release: hold",
# "Release: holding" and "Release-date: hold" are not that line. The message is read whole, so the trailer rules are
# not the rule here.
#
# The script takes what a pre-push hook is given: the remote name as its one argument, one line per ref being pushed
# on stdin —
#
#     <local ref> <local sha> <remote ref> <remote sha>
#
# — and it runs in the directory and with the GIT_* environment git hands that hook. `.githooks/pre-push` calls it
# for every ref of a push to this repository (docs/CI.md, "Pushing to main").
#
# Every commit of every line is looked at, in the range that line publishes, so a commit the remote already has is
# not examined again and a deletion, which publishes nothing, is skipped. The report names the ref and the short ids
# of the held commits, at most 10 and the rest counted; it never prints a word of any message, and it judges no
# other wording than that one line. It needs neither gitleaks, nor gh, nor the network.
#
# One git call reads the messages, and it is written so that no setting of the host's git changes its answer:
#   --no-pager                 core.pager, PAGER
#   --no-replace-objects       the message of the commit that is pushed, not of a local stand-in for it
#   -c log.showSignature=false no signature text printed inside a message
#   --pretty= after log        format.pretty, log.pretty
#   %h and %B only             log.decorate, log.date, log.mailmap have nothing to add here
#
# Usage: scripts/check-release-hold.sh <remote name> < <ref lines>
# Exit: 0 nothing held, 1 at least one held commit published, 2 this check could not find out. There is no switch
# and no environment variable that turns it off; a caller treats everything except 0 as "do not push".
set -euo pipefail

ZERO='0000000000000000000000000000000000000000'
HEX40='^[0-9a-fA-F]{40}$'
# The first byte of every commit record the git call below writes, so that the commits stay apart.
SOH=$'\001'
# A record start is that byte with only an abbreviated id after it, on a line of its own. A message line may begin
# with the marker byte too; requiring hex after it keeps such a line an ordinary line of the message instead of a
# new record, which is what stops it from dropping the commit it stands in for.
RECID='^[0-9a-fA-F]+$'
# Tested against one message line at a time, never against a whole message: the line Release: hold and nothing
# else, spaces and tabs before it, around the divider and after it, a CR at its end, the letters in any case.
HOLD_RE='^[[:space:]]*[rR][eE][lL][eE][aA][sS][eE][[:space:]]*:[[:space:]]*[hH][oO][lL][dD][[:space:]]*$'
HOLD_TAIL='They stay on this machine until the day of their release; then the lead takes the line out and pushes. (An agent never takes it out or goes around it: stop and report.)'

die() { # die <message>: this check could not find out, which a caller treats as "do not push".
  printf 'check-release-hold: %s\n' "$1" >&2
  exit 2
}

if [ "$#" != 1 ] || [ -z "$1" ]; then
  die 'usage: check-release-hold.sh <remote name>, with the ref lines git gives a pre-push hook on stdin.'
fi
remote_name="$1"

# publish_range <local sha> <remote sha>: the git log range of the commits this line publishes. COPY OF THE FUNCTION
# OF THE SAME NAME IN .githooks/pre-push: the secret scan there and this check have to be pointed at exactly the same
# commits, so the two stay the same.
publish_range() {
  if [ "$2" != "$ZERO" ] && git cat-file -e "$2^{commit}" 2> /dev/null; then
    printf '%s..%s' "$2" "$1"
  else
    printf '%s --not --remotes=%s' "$1" "$remote_name"
  fi
}

lines=()
# The || [ -n "$ref_line" ] is the whole point: a last line that ends at end of file, with no newline after it, is a
# ref line like any other, and dropping it would let a push with a held commit in it count as clean.
while IFS= read -r ref_line || [ -n "$ref_line" ]; do
  if [ -n "$ref_line" ]; then
    lines+=("$ref_line")
  fi
done

found=0
i=0
while [ "$i" -lt "${#lines[@]}" ]; do
  ref_line="${lines[$i]}"
  i=$((i + 1))
  IFS=' ' read -r local_ref local_sha remote_ref remote_sha extra <<< "$ref_line"
  if [ -z "$local_ref" ] || [ -z "$remote_ref" ] || [ -n "$extra" ] \
     || ! [[ "$local_sha" =~ $HEX40 ]] || ! [[ "$remote_sha" =~ $HEX40 ]]; then
    die "cannot read the ref line \"$ref_line\"; git writes <local ref> <local sha> <remote ref> <remote sha>."
  fi
  # a deletion publishes no commit, so there is nothing to hold back
  if [ "$local_sha" = "$ZERO" ]; then
    continue
  fi
  range="$(publish_range "$local_sha" "$remote_sha")"
  read -r -a args <<< "$range"
  rc=0
  # %B is the whole message, which is the point: the line counts wherever it stands. A commit's record is the marker
  # byte with its abbreviated id on a line of its own, then its message; git separates the records with a newline.
  # --no-replace-objects so that a local git replace cannot substitute a message for the commit being pushed; it is
  # an option of git itself, so it stands before the word log, where log would not know it. git's own reason stays on
  # stderr when the call fails.
  stream="$(git --no-pager --no-replace-objects -c log.showSignature=false \
    log --pretty=format:'%x01%h%n%B' "${args[@]}")" || rc=$?
  if [ "$rc" != 0 ]; then
    die "cannot list the commits this push publishes to $remote_ref ($range)."
  fi
  ids=()
  id=''
  held=0
  while IFS= read -r record_line; do
    if [ "${record_line:0:1}" = "$SOH" ] && [[ "${record_line:1}" =~ $RECID ]]; then
      if [ "$held" = 1 ]; then
        ids+=("$id")
      fi
      id="${record_line:1}"
      held=0
    elif [ -n "$id" ] && [[ "$record_line" =~ $HOLD_RE ]]; then
      held=1
    fi
  done <<< "$stream"
  # git answered, but no line of what it answered was a commit record: the answer cannot be read, so this push
  # cannot be judged. An empty answer is no commit published, which is not this.
  if [ -n "$stream" ] && [ -z "$id" ]; then
    die "git answered for $remote_ref with text that carries no commit record."
  fi
  if [ "$held" = 1 ]; then
    ids+=("$id")
  fi
  if [ "${#ids[@]}" = 0 ]; then
    continue
  fi
  if [ "${#ids[@]}" -gt 10 ]; then
    more=$(( ${#ids[@]} - 10 ))
    shown="${ids[*]:0:10} (+$more more)"
  else
    shown="${ids[*]}"
  fi
  printf 'check-release-hold: %s holds %s commit(s) marked "Release: hold". %s\n  marked commits: %s\n' \
    "$remote_ref" "${#ids[@]}" "$HOLD_TAIL" "$shown" >&2
  found=1
done
exit "$found"
