#!/usr/bin/env bash
# Run: bash scripts/check-release-hold.test.sh
# Tests scripts/check-release-hold.sh on throwaway repositories. The script is called with what a pre-push hook is
# given — the remote name as its one argument, the ref lines on stdin, and the work tree as its directory — so
# nothing here needs gitleaks, gh, a stubbed binary or a network. Every held commit is a real commit of a real
# branch of the fixture repository, written with --cleanup=verbatim, because git's own cleanup of a -m message takes
# the spaces off the end of a line and putting them there is one of the cases. The ids the script prints are git's
# abbreviations, so the expected ones are read back the same way, after the script ran, from the repository the
# script saw — and for the last case with --no-replace-objects too, because that one leaves a replace ref behind.
# docs/CI.md ("Pushing to main").
# Exit 1 on the first case that does not hold.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
check="$here/check-release-hold.sh"
t="$(mktemp -d "${TMPDIR:-/tmp}/check-release-hold-test.XXXXXX")"
trap 'rm -rf "$t"' EXIT

fail() {
  echo "FAIL: $*" >&2
  if [ -f "$t/out" ]; then sed 's/^/  | /' "$t/out" >&2; fi
  exit 1
}
ok() { echo "ok: $*"; }
# core.hooksPath is forced empty: a host that sets it globally would run its own hooks on every fixture commit here.
gitq() { git -c user.name=t -c user.email=t@example.invalid -c core.hooksPath= "$@"; }

ZERO='0000000000000000000000000000000000000000'
# The record marker byte the script puts in front of every commit, so that a case can write a message line that
# begins with it.
SOH=$'\001'
HOLD_TAIL='They stay on this machine until the day of their release; then the lead takes the line out and pushes. (An agent never takes it out or goes around it: stop and report.)'
# The whole first line of the report, the way the script owes it.
held_line() { # held_line <remote ref> <count>
  printf 'check-release-hold: %s holds %s commit(s) marked "Release: hold". %s' "$1" "$2" "$HOLD_TAIL"
}

rc=0
# run_check <remote name> [<ref line>...]: the script with no reference lines when none are given.
run_check() {
  local name=$1
  shift
  : > "$t/in"
  if [ "$#" -gt 0 ]; then
    printf '%s\n' "$@" >> "$t/in"
  fi
  rc=0
  ( cd "$repo" && bash "$check" "$name" < "$t/in" ) > "$t/out" 2>&1 || rc=$?
}
want_rc() { [ "$rc" = "$1" ] || fail "$2: expected exit $1, got $rc"; }
has() { grep -qF -- "$1" "$t/out" || fail "$2: output lacks '$1'"; }
hasnt() { if grep -qF -- "$1" "$t/out"; then fail "$2: output has '$1'"; fi; }
silent() { [ ! -s "$t/out" ] || fail "$1: said something: $(cat "$t/out")"; }
short_id() { # short_id <sha> [<directory>]: the abbreviated id of that commit, as git prints it here
  gitq -C "${2:-$repo}" log -1 --pretty=format:%h "$1"
}
commit_with() { # commit_with <file> [<message paragraph>...]: one commit on the current branch of the fixture
  # repository, its paragraphs in order; its full id lands in NEW.
  local f=$1 m
  shift
  printf 'held %s\n' "$f" > "$repo/$f.txt"
  gitq -C "$repo" add "$f.txt"
  local -a msgs=()
  for m in "$@"; do msgs+=(-m "$m"); done
  gitq -C "$repo" commit -q --cleanup=verbatim "${msgs[@]}"
  NEW="$(gitq -C "$repo" rev-parse HEAD)"
}
new_branch() { # new_branch <name> [<paragraph>...]: a fresh branch off the published main with one commit on it
  local b=$1
  shift
  gitq -C "$repo" checkout -q -b "$b" "$MAIN"
  commit_with "c-$b" "$@"
  gitq -C "$repo" checkout -q main
}

# ---- throwaway repositories ----
# origin holds main, so a first push of a branch is examined against what origin really has. fork is the second
# remote name the cases push to.
gitq init -q --bare "$t/origin.git"
gitq init -q --bare "$t/fork.git"
repo="$t/repo"
gitq init -q "$repo"
echo base > "$repo/f.txt"
gitq -C "$repo" remote add origin "$t/origin.git"
gitq -C "$repo" remote add fork "$t/fork.git"
gitq -C "$repo" add f.txt
gitq -C "$repo" commit -q -m base
gitq -C "$repo" branch -M main
gitq -C "$repo" push -q origin main
gitq -C "$repo" push -q fork main
MAIN="$(gitq -C "$repo" rev-parse HEAD)"

# 1. a first push whose messages carry no such line: nothing held, and nothing said
new_branch clean 'clean-subject' 'Change-Id: I1234'
CLEAN="$NEW"
run_check origin "refs/heads/clean $CLEAN refs/heads/clean $ZERO"
want_rc 0 "1 nothing held"
silent "1 nothing held"
ok "1: a first push with no Release line -> 0, silent"

# 2. one held commit on a first push: exit 1, its short id named, its subject nowhere in the output
new_branch held 'held-subject' 'Release: hold'
HELD="$NEW"
run_check origin "refs/heads/held $HELD refs/heads/held $ZERO"
want_rc 1 "2 one held commit"
has "$(held_line refs/heads/held 1)" "2 one held commit"
has "marked commits: $(short_id "$HELD")" "2 one held commit"
hasnt "held-subject" "2 one held commit"
ok "2: a held commit on a first push -> 1 with the ref, the count and the short id, subject unprinted"

# 3. the held commit not at the tip: it is the one named, and it is counted alone
gitq -C "$repo" checkout -q -b hold-mid "$MAIN"
commit_with m3a 'before'
commit_with m3 'mid-subject' 'Release: hold'
MID="$NEW"
commit_with m3b 'after'
gitq -C "$repo" checkout -q main
run_check origin "refs/heads/hold-mid $NEW refs/heads/hold-mid $ZERO"
want_rc 1 "3 held commit below the tip"
has "$(held_line refs/heads/hold-mid 1)" "3 held commit below the tip"
has "marked commits: $(short_id "$MID")" "3 held commit below the tip"
hasnt "mid-subject" "3 held commit below the tip"
hasnt "$(short_id "$NEW")" "3 held commit below the tip"
ok "3: a held commit under an unmarked one on a first push -> 1, and only it is named"

# 4. the line next to other trailers: where it stands does not matter
new_branch hold-among 'among-subject' "$(printf 'Change-Id: I9876\nRelease: hold\nReviewed-by: Someone')"
run_check origin "refs/heads/hold-among $NEW refs/heads/hold-among $ZERO"
want_rc 1 "4 trailer among several others"
has "$(held_line refs/heads/hold-among 1)" "4 trailer among several others"
hasnt "among-subject" "4 trailer among several others"
ok "4: Release: hold between two other trailers -> 1"

# 5. the line in another case, with spaces around its value
new_branch hold-case 'case-subject' "$(printf 'rElEaSe:   HOLD  ')"
run_check origin "refs/heads/hold-case $NEW refs/heads/hold-case $ZERO"
want_rc 1 "5 other case, spaces around the value"
has "$(held_line refs/heads/hold-case 1)" "5 other case, spaces around the value"
hasnt "case-subject" "5 other case, spaces around the value"
ok "5: 'rElEaSe:   HOLD  ' -> 1"

# 6a. the line alone in the middle of the body, other paragraphs and other trailers after it: where it stands does
# not matter, so this message holds the commit
new_branch hold-mid-body 'midbody-subject' \
  'A paragraph before it.' \
  'Release: hold' \
  'A paragraph after it.' \
  "$(printf 'Change-Id: I5555\nReviewed-by: Someone')"
run_check origin "refs/heads/hold-mid-body $NEW refs/heads/hold-mid-body $ZERO"
want_rc 1 "6a the line alone in the body"
has "$(held_line refs/heads/hold-mid-body 1)" "6a the line alone in the body"
has "marked commits: $(short_id "$NEW")" "6a the line alone in the body"
hasnt 'midbody-subject' "6a the line alone in the body"
ok "6a: Release: hold alone in the middle of the message, trailers after it -> 1"

# 6b. the same words quoted inside a sentence of the body: that line is not the line
new_branch hold-quote 'quote-subject' \
  'The rule is a line that reads "Release: hold" at the end of the message.' \
  'A paragraph after that one.' \
  "$(printf 'Change-Id: I5555\nReviewed-by: Someone')"
run_check origin "refs/heads/hold-quote $NEW refs/heads/hold-quote $ZERO"
want_rc 0 "6b the words quoted in a sentence"
hasnt 'marked "Release: hold"' "6b the words quoted in a sentence"
ok "6b: the words quoted inside a sentence -> 0"

# 7. the words inside a sentence, a longer word as the trailer value, and a key that only looks like it
gitq -C "$repo" checkout -q -b hold-words "$MAIN"
commit_with w7a 'The lead wrote Release: hold into this sentence and meant nothing by it.'
commit_with w7b 'words-subject' 'Release: holding the earlier behaviour back'
commit_with w7c 'words-subject' "$(printf 'Release-date: hold\nChange-Id: I7777')"
gitq -C "$repo" checkout -q main
run_check origin "refs/heads/hold-words $NEW refs/heads/hold-words $ZERO"
want_rc 0 "7 the words, but not that trailer"
hasnt 'marked "Release: hold"' "7 the words, but not that trailer"
ok "7: the words in a sentence, Release: holding, and a Release-date trailer -> 0"

# 8. a local branch pushed under another name: the ref the report names is the one being published to
run_check origin "refs/heads/held $HELD refs/heads/elsewhere $ZERO"
want_rc 1 "8 another name on the remote"
has "$(held_line refs/heads/elsewhere 1)" "8 another name on the remote"
hasnt "refs/heads/held holds" "8 another name on the remote"
ok "8: a branch pushed under another name -> 1 naming the remote ref"

# 9. two refs in one push, only the second held: exit 1, and only that ref is named
run_check origin \
  "refs/heads/clean $CLEAN refs/heads/clean $ZERO" \
  "refs/heads/held $HELD refs/heads/held $ZERO"
want_rc 1 "9 two refs, the second held"
has "$(held_line refs/heads/held 1)" "9 two refs, the second held"
hasnt "refs/heads/clean holds" "9 two refs, the second held"
ok "9: two ref lines, one of them held -> 1 naming only that ref"

# 10. two refs in one push, neither held: 0 and silent
run_check origin \
  "refs/heads/clean $CLEAN refs/heads/clean $ZERO" \
  "refs/words $CLEAN refs/words $ZERO"
want_rc 0 "10 two clean refs"
silent "10 two clean refs"
ok "10: two ref lines with nothing held -> 0, silent"

# 11. a lightweight tag on a held commit: the tag publishes that commit
gitq -C "$repo" tag v-light "$HELD"
LIGHT="$(gitq -C "$repo" rev-parse refs/tags/v-light)"
run_check origin "refs/tags/v-light $LIGHT refs/tags/v-light $ZERO"
want_rc 1 "11 lightweight tag"
has "$(held_line refs/tags/v-light 1)" "11 lightweight tag"
has "marked commits: $(short_id "$HELD")" "11 lightweight tag"
ok "11: a lightweight tag on a held commit -> 1"

# 12. an annotated tag on a held commit: the ref line carries the tag object, and its commit is the held one
gitq -C "$repo" tag -a v-annotated -m 'the tag message' "$HELD"
ANNOT="$(gitq -C "$repo" rev-parse refs/tags/v-annotated)"
run_check origin "refs/tags/v-annotated $ANNOT refs/tags/v-annotated $ZERO"
want_rc 1 "12 annotated tag"
has "$(held_line refs/tags/v-annotated 1)" "12 annotated tag"
has "marked commits: $(short_id "$HELD")" "12 annotated tag"
hasnt "the tag message" "12 annotated tag"
ok "12: an annotated tag on a held commit -> 1, and the tag message is not printed either"

# 13. a push of a commit id, with no branch name in front of it
run_check origin "$HELD $HELD refs/heads/picked $ZERO"
want_rc 1 "13 push by commit id"
has "$(held_line refs/heads/picked 1)" "13 push by commit id"
ok "13: a ref line whose local ref is a bare commit id -> 1"

# 14. another remote name: the range is the commits that remote does not have
run_check fork "refs/heads/held $HELD refs/heads/held $ZERO"
want_rc 1 "14 another remote name"
has "$(held_line refs/heads/held 1)" "14 another remote name"
ok "14: the same held commit published to a differently named remote -> 1"

# 15. the held commit is what the remote branch already has, with one unmarked commit on top: not looked at again
gitq -C "$repo" checkout -q -b hold-known "$HELD"
commit_with k15 'known-top'
gitq -C "$repo" checkout -q main
run_check origin "refs/heads/hold-known $NEW refs/heads/hold-known $HELD"
want_rc 0 "15 held commit already on the remote"
hasnt 'marked "Release: hold"' "15 held commit already on the remote"
ok "15: only the commits on top of what the remote has are examined -> 0"

# 16. a deletion publishes nothing, whatever the message of the commit it names
run_check origin "(delete) $ZERO refs/heads/held $HELD"
want_rc 0 "16 deleting the held branch"
silent "16 deleting the held branch"
ok "16: deleting a branch that holds a held commit -> 0, silent"

# 17. twelve held commits: ten short ids named, the rest as a number, and no subject printed
gitq -C "$repo" checkout -q -b hold-many "$MAIN"
many_ids=()
for n in 1 2 3 4 5 6 7 8 9 10 11 12; do
  commit_with "n17-$n" "many-$n" 'Release: hold'
  many_ids+=("$NEW")
done
MANY="$NEW"
gitq -C "$repo" checkout -q main
run_check origin "refs/heads/hold-many $MANY refs/heads/hold-many $ZERO"
want_rc 1 "17 twelve held commits"
has "$(held_line refs/heads/hold-many 12)" "17 twelve held commits"
has "(+2 more)" "17 twelve held commits"
shown=0
for id in "${many_ids[@]}"; do
  if grep -qF -- "$(short_id "$id")" "$t/out"; then shown=$((shown + 1)); fi
done
[ "$shown" = 10 ] || fail "17 twelve held commits: $shown of the 12 short ids are named, it must be 10"
for n in 1 2 3 4 5 6 7 8 9 10 11 12; do hasnt "many-$n" "17 twelve held commits"; done
ok "17: 12 held commits -> 10 ids named, the rest counted as 2, no subject printed"

# 18. git cannot list the commits of the line: the push cannot be judged, which is exit 2 and never 0
run_check origin "refs/heads/gone 9999999999999999999999999999999999999999 refs/heads/gone $ZERO"
want_rc 2 "18 git cannot list the commits"
has "cannot list the commits this push publishes to refs/heads/gone" "18 git cannot list the commits"
ok "18: a local sha this repository does not have -> 2"

# 19. a wrong call is exit 2 as well: no argument, an empty one, and one argument too many
: > "$t/out"
rc=0
( cd "$repo" && bash "$check" ) < /dev/null > "$t/out" 2>&1 || rc=$?
want_rc 2 "19 no argument"
has "usage: check-release-hold.sh <remote name>" "19 no argument"
rc=0
( cd "$repo" && bash "$check" "" ) < /dev/null > "$t/out" 2>&1 || rc=$?
want_rc 2 "19 empty argument"
rc=0
( cd "$repo" && bash "$check" origin extra ) < /dev/null > "$t/out" 2>&1 || rc=$?
want_rc 2 "19 two arguments"
ok "19: no argument, an empty one, and a second argument -> 2"

# 20. a ref line that is not the four fields git writes: exit 2 rather than an unchecked push
run_check origin "refs/heads/short $MAIN refs/heads/short"
want_rc 2 "20 three fields"
has "cannot read the ref line" "20 three fields"
run_check origin "refs/heads/notsha not-a-sha refs/heads/notsha $ZERO"
want_rc 2 "20 a sha that is not one"
run_check origin "refs/heads/many $MAIN refs/heads/many $ZERO extra"
want_rc 2 "20 five fields"
ok "20: three fields, a non-hex id, five fields -> 2"

# 21. no reference line at all publishes no commit
run_check origin
want_rc 0 "21 no ref lines"
silent "21 no ref lines"
ok "21: empty stdin -> 0, silent"

# 22. spaces and a tab before the line, a tab where the divider is, spaces and a tab after it
new_branch hold-spaces 'spaces-subject' "$(printf '   \tRelease:\thold \t')"
run_check origin "refs/heads/hold-spaces $NEW refs/heads/hold-spaces $ZERO"
want_rc 1 "22 spaces and tabs around the line"
has "$(held_line refs/heads/hold-spaces 1)" "22 spaces and tabs around the line"
ok "22: '   \\tRelease:\\thold \\t' -> 1"

# 23. the message written with CR line ends: the CR at the end of the line is allowed
new_branch hold-crlf "$(printf 'crlf-subject\r\n\r\nRelease: hold\r')"
run_check origin "refs/heads/hold-crlf $NEW refs/heads/hold-crlf $ZERO"
want_rc 1 "23 CR line ends"
has "$(held_line refs/heads/hold-crlf 1)" "23 CR line ends"
ok "23: a message whose lines end in CR -> 1"

# 24. the line as the only text after the subject, in the subject's own paragraph: no blank line, so git has no
# trailer block here at all, and the line counts the same
new_branch hold-para "$(printf 'para-subject\nRelease: hold')"
run_check origin "refs/heads/hold-para $NEW refs/heads/hold-para $ZERO"
want_rc 1 "24 the line in the subject's paragraph"
has "$(held_line refs/heads/hold-para 1)" "24 the line in the subject's paragraph"
hasnt 'para-subject' "24 the line in the subject's paragraph"
ok "24: subject and the line with no blank between them -> 1"

# 25. the subject itself is that line, and nothing else follows it
new_branch hold-subject 'Release: hold'
run_check origin "refs/heads/hold-subject $NEW refs/heads/hold-subject $ZERO"
want_rc 1 "25 the subject is the line"
has "$(held_line refs/heads/hold-subject 1)" "25 the subject is the line"
has "marked commits: $(short_id "$NEW")" "25 the subject is the line"
ok "25: a message that is only that line -> 1"

# 26. message lines that themselves begin with the record marker byte, before and after the held line: they are
# ordinary text, so the commit keeps its own record and its own id
marker_msg="$(printf 'marker-subject\n\n%snot a record line\nRelease: hold\n%s\n' "$SOH" "$SOH")"
new_branch hold-marker "$marker_msg"
run_check origin "refs/heads/hold-marker $NEW refs/heads/hold-marker $ZERO"
want_rc 1 "26 a line that begins with the marker byte"
has "$(held_line refs/heads/hold-marker 1)" "26 a line that begins with the marker byte"
has "marked commits: $(short_id "$NEW")" "26 a line that begins with the marker byte"
ok "26: a bare marker byte and a marker-prefixed line around the held line -> still 1, with the right id"

# 27. a ref line with no newline at its end: git writes one, but input that simply ends after the fourth field is
# still a ref line, and dropping it would let a push with a held commit in it count as clean
: > "$t/in"
printf 'refs/heads/held %s refs/heads/held %s' "$HELD" "$ZERO" >> "$t/in"
rc=0
( cd "$repo" && bash "$check" origin < "$t/in" ) > "$t/out" 2>&1 || rc=$?
want_rc 1 "27 the last ref line has no newline"
has "$(held_line refs/heads/held 1)" "27 the last ref line has no newline"
ok "27: a ref line that ends at end of file -> 1, naming that ref"

# 28. git answers with text that carries no commit record at all: the push cannot be judged, which is exit 2 and
#     never 0. A fake git, first on PATH for this one call, answers `log` with one ordinary line and hands every
#     other call to the real git.
fakebin="$t/fake-bin"
mkdir -p "$fakebin"
real_git="$(command -v git)"
cat > "$fakebin/git" <<'FAKE'
#!/usr/bin/env bash
for a in "$@"; do
  if [ "$a" = log ]; then
    echo 'an ordinary line, with no record marker in front of it'
    exit 0
  fi
done
exec "$GIT_REAL" "$@"
FAKE
chmod +x "$fakebin/git"
: > "$t/in"
printf '%s\n' "refs/heads/held $HELD refs/heads/held $ZERO" > "$t/in"
rc=0
( cd "$repo" && PATH="$fakebin:$PATH" GIT_REAL="$real_git" bash "$check" origin < "$t/in" ) > "$t/out" 2>&1 || rc=$?
want_rc 2 "28 git answers without a commit record"
has 'git answered for refs/heads/held with text that carries no commit record.' "28 git answers without a commit record"
ok "28: a git answer of text with no commit record in it -> 2, naming the ref"

# 29. the secret scan of .githooks/pre-push and this check have to be pointed at the same commits, so the two files
#     carry the publish_range function of the same bytes.
func_lines() { # func_lines <file>: the lines of publish_range, from its header to its closing brace
  awk '/^publish_range\(\) \{/{f=1} f{print} f && /^\}/{exit}' "$1"
}
hook_range="$(func_lines "$here/../.githooks/pre-push")"
check_range="$(func_lines "$here/check-release-hold.sh")"
: > "$t/out"
[ -n "$hook_range" ] || fail "29 publish_range: .githooks/pre-push carries no publish_range function"
[ -n "$check_range" ] || fail "29 publish_range: scripts/check-release-hold.sh carries no publish_range function"
[ "$hook_range" = "$check_range" ] || fail "29 publish_range: the two files do not carry the same function"
ok "29: publish_range is the same in .githooks/pre-push and scripts/check-release-hold.sh"

# 30. last, because it leaves a replace ref behind: git replace points the commit at a copy whose message lacks the
# line, and the check reads the message of the commit that is really pushed. The expected id is read back the same
# way, with --no-replace-objects before the word log, or it would be the substitute's id.
gitq -C "$repo" checkout -q -b hold-replaced "$MAIN"
commit_with r30 'replaced-subject' 'Release: hold'
REPLACED="$NEW"
HIDDEN="$(gitq -C "$repo" commit-tree "${REPLACED}^{tree}" -p "$MAIN" -m 'replaced-subject')"
gitq -C "$repo" replace "$REPLACED" "$HIDDEN"
gitq -C "$repo" checkout -q main
run_check origin "refs/heads/hold-replaced $REPLACED refs/heads/hold-replaced $ZERO"
want_rc 1 "30 a replace ref hides the line"
has "$(held_line refs/heads/hold-replaced 1)" "30 a replace ref hides the line"
has "marked commits: $(gitq --no-replace-objects -C "$repo" log -1 --pretty=format:%h "$REPLACED")" \
  "30 a replace ref hides the line"
hasnt "$(short_id "$HIDDEN")" "30 a replace ref hides the line"
ok "30: a git replace with a message that lacks the line -> still 1, naming the pushed commit"

echo "check-release-hold.test: all cases passed"
