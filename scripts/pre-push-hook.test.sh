#!/usr/bin/env bash
# Run: bash scripts/pre-push-hook.test.sh
# Tests .githooks/pre-push. Throwaway repositories; the hook is called directly, exactly as git calls it: two arguments
# (remote name, remote url) and the ref lines on stdin — except in the last section (cases 21 to 31), which runs real
# `git push` commands instead, because only git itself can show what it puts in a hook's environment (PKN-15). The fake
# `gh` arrives through GH= as in
# scripts/require-ci-green.test.sh and reuses that test's fixtures under scripts/testdata/check-runs/ (derived with jq,
# never copied). Every case that reaches the hook's scan runs real gitleaks and assembles its secret-shaped string at
# run time, so the clean fixtures scan clean; only case 16 stands for a host without the binary. The throwaway
# repository carries an untracked copy of the real .gitleaks.toml (untracked, so the scanned history stays small and
# the allowlist itself is never a scanned file) and an origin whose main holds the very scripts/require-ci-green.sh
# and scripts/ci-required-checks its work tree has, because the gate compares itself with origin/main before it asks
# GitHub (PK-C010) — the repository is built the way scripts/require-ci-green.test.sh builds its own.
# Exit 2 when gitleaks is missing: no case may be skipped into a pass.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
hook="$root/.githooks/pre-push"
real="$here/testdata/check-runs/main-b757cc1a.json"
t="$(mktemp -d "${TMPDIR:-/tmp}/pre-push-hook-test.XXXXXX")"
trap 'rm -rf "$t"' EXIT

gl="${GITLEAKS:-gitleaks}"
if ! command -v "$gl" > /dev/null 2>&1; then
  if [ -f "$HOME/.local/bin/gitleaks" ] && [ -x "$HOME/.local/bin/gitleaks" ]; then
    gl="$HOME/.local/bin/gitleaks"
  else
    echo "pre-push-hook.test: gitleaks is not installed; the secret-scan cases cannot run" >&2
    exit 2
  fi
fi

fail() {
  echo "FAIL: $*" >&2
  if [ -f "$t/out" ]; then sed 's/^/  | /' "$t/out" >&2; fi
  exit 1
}
ok() { echo "ok: $*"; }
# core.hooksPath is forced empty: a host that sets it globally (scripts/setup-git-hooks.sh, or a CI lane that wraps
# this repository's own hooks) would run the canonical-checkout guard inside every throwaway fixture below and refuse
# its base commit. Only the fixture *commits* are ungoverned this way: cases 21 to 31 push with git itself, with
# core.hooksPath set on the fixture work tree, so the hook under test still runs there.
gitq() { git -c user.name=t -c user.email=t@example.invalid -c core.hooksPath= "$@"; }

ZERO='0000000000000000000000000000000000000000'
# The url of the repository this guard exists for, in the form a clone has by default.
POKOIN_URL=https://github.com/gvitolocs/pokoin.git
# The refusal the hook owes a red push to main, verbatim (docs/CI.md, "Pushing to main").
MAIN_TEXT='pre-push: main takes only a commit whose required checks are already green on GitHub. Push your branch and open a pull request; merge it there when its checks pass. (An agent never overrides this: stop and report.)'
GOODREASON="owner approved hotfix for checkout"

# ---- fake gh: records that it was called, then applies the gate's own --jq filter to the fixture (real jq) ----
cat > "$t/gh" << 'FAKE'
#!/usr/bin/env bash
echo "$*" >> "$FAKE_GH_CALLS"
filter=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--jq" ]; then filter="$a"; fi
  prev="$a"
done
jq -r "$filter" "$FAKE_GH_FIXTURE"
FAKE
chmod +x "$t/gh"
: > "$t/gh-calls"

# ---- fixtures: rust-gate is success in the real answer, and the throwaway repo requires only rust-gate ----
# fx-green stands for every required check green, so it carries a green js-gate run too, as the real
# scripts/ci-required-checks now names it; these throwaway repos ask for rust-gate only, so it decides no case.
jq '.check_runs += [{id:200000000003,name:"js-gate",status:"completed",conclusion:"success",app:{slug:"github-actions"}}]' "$real" > "$t/fx-green.json"
jq '(.check_runs[] | select(.name == "rust-gate") | .conclusion) = "failure"' "$real" > "$t/fx-fail.json"
jq '(.check_runs[] | select(.name == "rust-gate") | .status) = "in_progress"
     | (.check_runs[] | select(.name == "rust-gate") | .conclusion) = null' "$real" > "$t/fx-running.json"
jq '.check_runs = []' "$real" > "$t/fx-none.json"

# ---- throwaway repository ----
# The gate refuses a checkout whose own scripts differ from origin/main's, so the repository gets a bare origin
# remote whose main holds the same two files the work tree has: from here on the self-check passes, and cases 19
# and 20 are the two ways it does not.
gitq init -q --bare "$t/origin.git"
repo="$t/repo"
gitq init -q "$repo"
mkdir -p "$repo/scripts"
# The hook runs <top level>/scripts/require-ci-green.sh from the work tree, so it only has to exist there; it is
# committed and published because the gate compares its bytes with origin/main's copy of the same path.
cp "$root/scripts/require-ci-green.sh" "$repo/scripts/require-ci-green.sh"
cp "$root/scripts/require-ci-green.sh" "$t/pristine-gate.sh"
# The hook also runs <top level>/scripts/check-release-hold.sh on every push to this repository, so the fixture has
# to carry a copy of it too; it is left untracked, because no check compares it with origin/main.
cp "$root/scripts/check-release-hold.sh" "$repo/scripts/check-release-hold.sh"
cp "$root/.gitleaks.toml" "$repo/.gitleaks.toml"
printf 'rust-gate\n' > "$repo/scripts/ci-required-checks"
echo x > "$repo/f.txt"
gitq -C "$repo" remote add origin "$t/origin.git"
gitq -C "$repo" add f.txt scripts/require-ci-green.sh scripts/ci-required-checks
gitq -C "$repo" commit -q -m base
gitq -C "$repo" branch -M main

# main moves BASE -> MAIN1 -> MAIN2; SIDE branches off MAIN1, so pushing SIDE over MAIN2 is a rewrite.
echo one > "$repo/f.txt"
gitq -C "$repo" commit -qam main1
MAIN1="$(gitq -C "$repo" rev-parse HEAD)"
echo two > "$repo/f.txt"
gitq -C "$repo" commit -qam main2
MAIN2="$(gitq -C "$repo" rev-parse HEAD)"
# publish that main, so origin/main exists and holds the gate files: every ref line below that says the remote's
# main is at $MAIN2 now matches a state this clone really has fetched.
gitq -C "$repo" push -q origin main
gitq -C "$repo" checkout -q -b rewrite "$MAIN1"
echo rewritten > "$repo/f.txt"
gitq -C "$repo" commit -qam side
SIDE="$(gitq -C "$repo" rev-parse HEAD)"
gitq -C "$repo" checkout -q main
gitq -C "$repo" checkout -q -b feature "$MAIN2"
echo feature > "$repo/g.txt"
gitq -C "$repo" add g.txt
gitq -C "$repo" commit -q -m feature
FEATURE="$(gitq -C "$repo" rev-parse HEAD)"
gitq -C "$repo" checkout -q main

# ---- running the hook ----
EV=()
rc=0
work_repo=
expect_warning=0
npush=0
push() { # push <remote name> <remote url> <ref line>... : the hook with EV as its environment, lines on stdin
  local name=$1 url=$2
  shift 2
  : > "$t/gh-calls"
  rm -f "$t/gate.log"
  printf '%s\n' "$@" > "$t/in"
  rc=0
  npush=$((npush + 1))
  ( cd "${work_repo:-$repo}" && env "${EV[@]}" bash "$hook" "$name" "$url" < "$t/in" ) > "$t/out" 2>&1 || rc=$?
  # Saying "this push was not scanned" is only ever right in the case that expects it: everywhere else the host has
  # gitleaks and the scan has to have run. Checked per push so a skipped scan cannot pass unnoticed.
  if grep -qF -- 'was NOT secret-scanned' "$t/out"; then
    [ "$expect_warning" = 1 ] || fail "push #$npush said the push was NOT secret-scanned although gitleaks is here ($gl)"
  else
    [ "$expect_warning" = 0 ] || fail "push #$npush is the missing-gitleaks case but printed no warning"
  fi
}
want_rc() { [ "$rc" = "$1" ] || fail "$2: expected exit $1, got $rc"; }
has() { grep -qF -- "$1" "$t/out" || fail "$2: output lacks '$1'"; }
hasnt() { if grep -qF -- "$1" "$t/out"; then fail "$2: output has '$1'"; fi; }
gh_calls() { wc -l < "$t/gh-calls" | tr -d ' '; }
gh_quiet() { [ ! -s "$t/gh-calls" ] || fail "$1: gh was called ($(gh_calls) time(s)) although it must not be"; }
gh_used() { [ -s "$t/gh-calls" ] || fail "$1: gh was not called"; }

# Every case scans with the real gitleaks of this host, the CI-gate cases included: the hook scans what a push
# publishes before it asks GitHub, and the fixtures here are clean, so the scan is silent and passes. HOME is only
# pointed at an empty directory in case 16, which is the case that tests a host without the binary.
mkdir -p "$t/nohome"
gate_env=(
  "GITLEAKS=$gl"
  "GH=$t/gh"
  "POKOIN_CI_LOG=$t/gate.log"
  "POKOIN_CI_POLL_S=30"
  "POKOIN_CI_WAIT_S=100"
  "POKOIN_CI_MISSING_GRACE_S=1000"
  "FAKE_GH_CALLS=$t/gh-calls"
)
# The scan cases use real gitleaks; nothing here targets main, so the gate is never reached.
scan_env=("GITLEAKS=$gl" "GH=$t/gh" "FAKE_GH_CALLS=$t/gh-calls")

# 1. a branch push to the Pokoin url: allowed, and gh is not called
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/feature $FEATURE refs/heads/feature $ZERO"
want_rc 0 "1 branch push"
gh_quiet "1 branch push"
ok "1: branch push to the Pokoin url -> 0, gh not called"

# 2. a push to main on another url: allowed, gh not called (the default url pattern does not match it)
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin https://github.com/gvitolocs/cardvault.git "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 0 "2 main on another url"
gh_quiet "2 main on another url"
ok "2: main on a different repository url -> 0, gh not called"

# 2b. the ssh form of this repository is the same repository
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
push origin git@github.com:gvitolocs/pokoin.git "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "2b ssh form"
gh_used "2b ssh form"
has "$MAIN_TEXT" "2b ssh form"
ok "2b: git@github.com:gvitolocs/pokoin.git is guarded as this repository"

# 2c. a repository whose name only looks like ours is not
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
push origin https://github.com/gvitolocs/pokoin-extra.git "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 0 "2c near-miss url"
gh_quiet "2c near-miss url"
ok "2c: github.com/gvitolocs/pokoin-extra -> 0, gh not called"

# 2d. the address of this repository in another shape or in other capitals is guarded like it: the same red push to
#     main is refused with the push guidance, and gh is called, which only ever happens for this repository.
for u in \
  'https://GitHub.com/Gvitolocs/Pokoin.git' \
  'ssh://git@ssh.github.com:443/gvitolocs/pokoin.git' \
  'ssh://git@github.com:22/gvitolocs/pokoin' \
  'git@ssh.github.com:gvitolocs/pokoin.git' \
  'https://github.com:443/gvitolocs/pokoin/'
do
  EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
  push origin "$u" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
  want_rc 1 "2d $u"
  gh_used "2d $u"
  has "$MAIN_TEXT" "2d $u"
done
ok "2d: the shapes and the capitals of this repository's url are guarded like it"

# 2e. urls that are not this repository: the very same push passes silently, gh is not called and nothing is printed.
for u in \
  'https://github.com/gvitolocs/pokoin-extra.git' \
  'https://notgithub.com/gvitolocs/pokoin.git' \
  'https://github.com.example.org/gvitolocs/pokoin.git' \
  'ssh://git@ssh.github.com:443/someone/pokoin.git'
do
  EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
  push origin "$u" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
  want_rc 0 "2e $u"
  gh_quiet "2e $u"
  if [ -s "$t/out" ]; then fail "2e $u: said something: $(cat "$t/out")"; fi
done
ok "2e: a near-miss, a look-alike host and another owner's path -> 0, gh not called, nothing printed"

# 3. main with green checks: allowed, by the gate, with the caller it logs
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 0 "3 main green"
gh_used "3 main green"
# gitleaks really ran on the way to the gate: its own verdict is in the output, and no "not scanned" warning is.
has "no leaks found" "3 main green"
has "rust-gate success (run 134049989018)" "3 main green"
[ -f "$t/gate.log" ] || fail "3 main green: the gate wrote no log"
[ "$(awk -F'\t' '{print $5}' "$t/gate.log" | sort -u | tr '\n' ' ')" = "pre-push " ] \
  || fail "3 main green: the gate did not log pre-push as its caller: $(cat "$t/gate.log")"
ok "3: main whose required checks are green -> 0, gate called with POKOIN_CI_CALLER=pre-push"

# 4. main with a failed check: refused with the push guidance
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "4 main red"
has "rust-gate finished as failure" "4 main red"
has "$MAIN_TEXT" "4 main red"
ok "4: main with a failed check -> 1 and the refusal text"

# 5. main with a check still in progress: refused at once, not waited for
s0=$SECONDS
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-running.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
[ $((SECONDS - s0)) -lt 10 ] || fail "5: the hook waited for a running check"
want_rc 1 "5 main in progress"
has "$MAIN_TEXT" "5 main in progress"
[ "$(gh_calls)" = 1 ] || fail "5: expected 1 gh call, got $(gh_calls)"
ok "5: main with a check in progress -> 1 without waiting"

# 6. main with no check runs at all: refused (a commit that never went through a pull request)
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-none.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "6 main without runs"
has "no rust-gate check run" "6 main without runs"
has "$MAIN_TEXT" "6 main without runs"
ok "6: main with no check runs -> 1"

# 7. deleting main: refused whatever the checks, and without asking GitHub
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "(delete) $ZERO refs/heads/main $MAIN2"
want_rc 1 "7 delete main"
gh_quiet "7 delete main"
has "main is never deleted" "7 delete main"
ok "7: deleting main -> 1"

# 8. a rewrite of main: refused even when the checks of that commit are green
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $SIDE refs/heads/main $MAIN2"
want_rc 1 "8 rewrite main"
gh_quiet "8 rewrite main"
has "would not fast-forward" "8 rewrite main"
ok "8: a non-fast-forward push to main -> 1 even with green checks, gh not called"

# 8b. a remote sha this clone does not have is not an ancestor
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main 9999999999999999999999999999999999999999"
want_rc 1 "8b unknown remote sha"
gh_quiet "8b unknown remote sha"
ok "8b: a remote sha unknown locally is treated as not an ancestor -> 1"

# 9. two lines, one branch and one main with red checks: refused
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json")
push origin "$POKOIN_URL" \
  "refs/heads/feature $FEATURE refs/heads/feature $ZERO" \
  "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "9 two lines"
has "$MAIN_TEXT" "9 two lines"
ok "9: a branch line and a red main line -> 1"

# 10. a lane worker is never given the override, so main stays shut
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json" "LANE_WORKER=1" "POKOIN_CI_OVERRIDE=$MAIN2:$GOODREASON")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "10 lane worker override"
gh_quiet "10 lane worker override"
has "lane worker" "10 lane worker override"
has "$MAIN_TEXT" "10 lane worker override"
ok "10: LANE_WORKER=1 plus a correctly formed POKOIN_CI_OVERRIDE -> 1"

# 11. POKOIN_PUSH_GUARD_URL_RE decides which url is this repository
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-fail.json" "POKOIN_PUSH_GUARD_URL_RE=^/srv/backup/pokoin.git$")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 0 "11 url pattern"
gh_quiet "11 url pattern"
ok "11: a remote url the pattern does not name passes ungated"

# ---- the secret scan, with real gitleaks ----
mk_secret() { # a GitHub-token-shaped string, assembled at run time so this file scans clean
  local s="" i chars=abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789
  for i in $(seq 0 35); do s+=${chars:$(((i * 7 + $1) % 62)):1}; done
  printf '%s_%s' ghp "$s"
}
add_file() { # add_file <name> <content>: one committed file, returns its commit in $NEW_COMMIT
  printf 'token = "%s"\n' "$2" > "$repo/$1"
  gitq -C "$repo" add "$1"
  gitq -C "$repo" commit -q -m "add-$1"
  NEW_COMMIT="$(gitq -C "$repo" rev-parse HEAD)"
}

# 12. a branch push whose new commits are clean: allowed, and gitleaks really ran
gitq -C "$repo" checkout -q -b clean-branch "$MAIN2"
echo still clean > "$repo/h.txt"
gitq -C "$repo" add h.txt
gitq -C "$repo" commit -q -m clean
CLEAN="$(gitq -C "$repo" rev-parse HEAD)"
EV=("${scan_env[@]}")
push origin "$POKOIN_URL" "refs/heads/clean-branch $CLEAN refs/heads/clean-branch $MAIN2"
want_rc 0 "12 clean branch"
has "no leaks found" "12 clean branch"
gh_quiet "12 clean branch"
ok "12: a branch push whose new commits are clean -> 0, scanned"

# 13. a secret in one of the new commits: the push is refused
gitq -C "$repo" checkout -q -b secret-branch "$MAIN2"
add_file cfg.txt "$(mk_secret 3)"
gitq -C "$repo" checkout -q main
EV=("${scan_env[@]}")
push origin "$POKOIN_URL" "refs/heads/secret-branch $NEW_COMMIT refs/heads/secret-branch $MAIN2"
want_rc 1 "13 secret in a new commit"
has "push rejected, gitleaks found a secret" "13 secret in a new commit"
has "Do not push and do not widen" "13 secret in a new commit"
ok "13: a branch push with a secret in its new commits -> 1"

# 14. a secret added in one new commit and removed in the next: still in history, still refused
gitq -C "$repo" checkout -q -b addrm-branch "$MAIN2"
add_file gone.txt "$(mk_secret 5)"
ADDED="$NEW_COMMIT"
gitq -C "$repo" rm -q gone.txt
gitq -C "$repo" commit -q -m remove-it
REMOVED="$(gitq -C "$repo" rev-parse HEAD)"
gitq -C "$repo" checkout -q main
EV=("${scan_env[@]}")
push origin "$POKOIN_URL" "refs/heads/addrm-branch $REMOVED refs/heads/addrm-branch $MAIN2"
want_rc 1 "14 added then removed"
has "push rejected, gitleaks found a secret" "14 added then removed"
ok "14: a secret added and removed again inside the pushed range -> 1"

# 15. a brand-new branch (remote sha all zeros): the commits no remote branch has are scanned
gitq -C "$repo" checkout -q -b new-branch "$ADDED"
NEWBR="$(gitq -C "$repo" rev-parse HEAD)"
gitq -C "$repo" checkout -q main
EV=("${scan_env[@]}")
push origin "$POKOIN_URL" "refs/heads/new-branch $NEWBR refs/heads/new-branch $ZERO"
want_rc 1 "15 new branch with a secret"
has "push rejected, gitleaks found a secret" "15 new branch with a secret"
ok "15: a new branch carrying a secret -> 1"

# 16. no gitleaks on this host: one warning line, and the push is allowed. This is the only case that may warn:
#     GITLEAKS points at a missing file and HOME at an empty directory, so neither lookup finds the binary.
EV=("GITLEAKS=/nonexistent" "HOME=$t/nohome" "GH=$t/gh" "FAKE_GH_CALLS=$t/gh-calls")
expect_warning=1
push origin "$POKOIN_URL" "refs/heads/clean-branch $CLEAN refs/heads/clean-branch $MAIN2"
expect_warning=0
want_rc 0 "16 gitleaks missing"
has "was NOT secret-scanned" "16 gitleaks missing"
ok "16: no gitleaks and no ~/.local/bin/gitleaks -> 0 with the warning that it was not scanned"

# 17. a secret pushed to another repository: not ours to scan, and silent about it
EV=("${scan_env[@]}")
push origin https://gitlab.example.invalid/gvitolocs/pokoin.git "refs/heads/addrm-branch $ADDED refs/heads/addrm-branch $MAIN2"
want_rc 0 "17 another url"
if grep -qiE 'gitleaks|scan' "$t/out"; then fail "17 another url: said something about the scan: $(cat "$t/out")"; fi
ok "17: a secret on a remote url that is not this repository -> 0, nothing published here"

# 18. git skips a hook that is not executable, silently, so every tracked file under .githooks/ must be 100755
hooks_not_executable() { git -C "$1" ls-files -s .githooks/ | awk '$1 != "100755" { print $4 }'; }
bad="$(hooks_not_executable "$root")"
[ -z "$bad" ] || fail ".githooks file(s) not mode 100755 in the index: $bad (git skips such a hook silently)"
ok "18: every tracked .githooks file is mode 100755 in the index"
gitq init -q "$t/modes"
mkdir -p "$t/modes/.githooks"
printf '#!/bin/sh\nexit 0\n' > "$t/modes/.githooks/pre-push"
chmod 644 "$t/modes/.githooks/pre-push"
gitq -C "$t/modes" add .githooks/pre-push
[ -n "$(hooks_not_executable "$t/modes")" ] || fail "18b: a 100644 hook was not detected by the check above"
ok "18b: the same check does fail on a 100644 hook"

# ---- the gate's self-check of its own checkout (PK-C010), reached through the hook ----
# The gate compares its own file and the required-check list with origin/main before it does anything else, and that
# check has no override. Two ways it refuses, both of which case 3's green answer must not be able to save.
# 19. the push case 3 allows, from a work tree whose copy of the gate script was edited by one byte: refused, and
#     gh is never called. The file is put back afterwards.
printf '#' >> "$repo/scripts/require-ci-green.sh"
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 1 "19 gate script edited locally"
gh_quiet "19 gate script edited locally"
has "this checkout's deploy scripts are not origin/main's" "19 gate script edited locally"
has "require-ci-green.sh differs from origin/main" "19 gate script edited locally"
has "This check has no override." "19 gate script edited locally"
has "$MAIN_TEXT" "19 gate script edited locally"
cp "$t/pristine-gate.sh" "$repo/scripts/require-ci-green.sh"
[ -z "$(gitq -C "$repo" status --porcelain -- scripts/require-ci-green.sh)" ] \
  || fail "19: the gate script was not restored byte for byte"
ok "19: a locally edited gate script -> 1 with the gate's own message, gh not called"

# 19b. the same work tree with the byte taken back is allowed again: the refusal was the edit, nothing else.
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $MAIN2 refs/heads/main $MAIN1"
want_rc 0 "19b gate script restored"
ok "19b: after the byte is taken back the same push is green -> 0"

# 20. a repository that has never fetched origin/main: the gate says so and refuses, without asking GitHub.
repo2="$t/repo-never-fetched"
gitq init -q "$repo2"
mkdir -p "$repo2/scripts"
cp "$t/pristine-gate.sh" "$repo2/scripts/require-ci-green.sh"
cp "$root/scripts/check-release-hold.sh" "$repo2/scripts/check-release-hold.sh"
cp "$root/.gitleaks.toml" "$repo2/.gitleaks.toml"
printf 'rust-gate\n' > "$repo2/scripts/ci-required-checks"
echo one > "$repo2/f.txt"
gitq -C "$repo2" add scripts/require-ci-green.sh scripts/ci-required-checks f.txt
gitq -C "$repo2" commit -q -m one
OLD2="$(gitq -C "$repo2" rev-parse HEAD)"
echo two > "$repo2/f.txt"
gitq -C "$repo2" commit -qam two
NEW2="$(gitq -C "$repo2" rev-parse HEAD)"
gitq -C "$repo2" branch -M main
work_repo="$repo2"
EV=("${gate_env[@]}" "FAKE_GH_FIXTURE=$t/fx-green.json")
push origin "$POKOIN_URL" "refs/heads/main $NEW2 refs/heads/main $OLD2"
work_repo=
want_rc 1 "20 origin/main never fetched"
gh_quiet "20 origin/main never fetched"
has "origin/main: this checkout has not fetched it" "20 origin/main never fetched"
has "This check has no override." "20 origin/main never fetched"
has "$MAIN_TEXT" "20 origin/main never fetched"
ok "20: a checkout that has not fetched origin/main -> 1 with the gate's message, gh not called"

# 20b. a last ref line that ends at end of file, with no newline after it, is read and checked like any other: the
#      held commit of that line holds the push back.
gitq -C "$repo" checkout -q -b hold-branch "$MAIN2"
printf 'held\n' > "$repo/held.txt"
gitq -C "$repo" add held.txt
gitq -C "$repo" commit -q --cleanup=verbatim -m 'hold-subject' -m 'Release: hold'
HOLD_SHA="$(gitq -C "$repo" rev-parse HEAD)"
gitq -C "$repo" checkout -q main
: > "$t/in"
printf 'refs/heads/hold-branch %s refs/heads/hold-branch %s' "$HOLD_SHA" "$ZERO" > "$t/in"
rc=0
( cd "$repo" && env "${gate_env[@]}" bash "$hook" origin "$POKOIN_URL" < "$t/in" ) > "$t/out" 2>&1 || rc=$?
want_rc 1 "20b a last ref line without a newline"
has 'refs/heads/hold-branch holds 1 commit(s) marked "Release: hold"' "20b a last ref line without a newline"
has "the release-hold check did not pass, so nothing was pushed." "20b a last ref line without a newline"
ok "20b: a ref line that ends at end of file -> 1 with the release-hold refusal"

# ---- the hook as git really runs it: a throwaway repository pushed to for real (PKN-15) ----
# Every case above calls the hook by hand with git's own arguments, so not one of them can see what git puts in a
# hook's environment. It exports GIT_DIR (absolute, and inside a linked work tree the work tree's own gitdir),
# GIT_PREFIX, GIT_EXEC_PATH and GIT_CONFIG_PARAMETERS. The gate resolved its own file through a relative
# `rev-parse --show-toplevel`, which with GIT_DIR set and no GIT_WORK_TREE answers the directory it was called
# from, so its self-check refused EVERY push to main ("origin/main has no require-ci-green.sh") before it ever
# asked GitHub. These cases run real `git push` commands and so cannot be passed by calling the hook correctly:
# a linked work tree with core.hooksPath=.githooks holding a copy of the real hook, the real gate and a copy of
# scripts/check-release-hold.sh, a local bare repository as origin whose main holds the same gate files, that bare's
# path presented as this repository through POKOIN_PUSH_GUARD_URL_RE, and the same fake gh as the cases above.
# core.hooksPath is set on the work tree only and
# only after the base commit was published from the clone, so the fixture reaches origin/main with no guard to
# fake a green answer for. That the refusals below arrive through a real push is also what proves the hook ran at
# all: an inactive core.hooksPath would have answered 0 for them.
e2e_origin="$t/e2e-origin.git"
e2e_clone="$t/e2e-clone"
e2e_wt="$t/e2e-worktree"
gitq init -q --bare "$e2e_origin"
gitq init -q "$e2e_clone"
gitq -C "$e2e_clone" symbolic-ref HEAD refs/heads/main
mkdir -p "$e2e_clone/.githooks" "$e2e_clone/scripts"
cp "$hook" "$e2e_clone/.githooks/pre-push"
cp "$root/scripts/require-ci-green.sh" "$e2e_clone/scripts/require-ci-green.sh"
cp "$root/scripts/check-release-hold.sh" "$e2e_clone/scripts/check-release-hold.sh"
printf 'rust-gate\n' > "$e2e_clone/scripts/ci-required-checks"
cp "$root/.gitleaks.toml" "$e2e_clone/.gitleaks.toml"
echo base > "$e2e_clone/f.txt"
gitq -C "$e2e_clone" remote add origin "$e2e_origin"
gitq -C "$e2e_clone" add -A
gitq -C "$e2e_clone" commit -q -m e2e-base
gitq -C "$e2e_clone" push -q origin main
gitq -C "$e2e_clone" worktree add -q --detach "$e2e_wt" HEAD
gitq -C "$e2e_wt" config core.hooksPath .githooks

E2E_ENV=("GITLEAKS=$gl" "GH=$t/gh" "POKOIN_CI_LOG=$t/e2e-gate.log" "POKOIN_PUSH_GUARD_URL_RE=^$e2e_origin$")
e2e_commit() { # e2e_commit <message>: one new commit on the detached work-tree HEAD, its id in E2E_SHA
  echo "$1" > "$e2e_wt/f.txt"
  gitq -C "$e2e_wt" add f.txt
  gitq -C "$e2e_wt" commit -q -m "$1"
  E2E_SHA="$(gitq -C "$e2e_wt" rev-parse HEAD)"
}
e2e_hold_commit() { # e2e_hold_commit <message>: one new commit whose message carries Release: hold, its id in E2E_SHA
  echo "$1" > "$e2e_wt/f.txt"
  gitq -C "$e2e_wt" add f.txt
  gitq -C "$e2e_wt" commit -q --cleanup=verbatim -m "$1" -m 'Release: hold'
  E2E_SHA="$(gitq -C "$e2e_wt" rev-parse HEAD)"
}
e2e_push_at() { # e2e_push_at <label> <fixture> <directory git runs from> <refspec>...: a real git push of every refspec
  local label=$1 fixture=$2 from=$3
  shift 3
  : > "$t/gh-calls"
  rm -f "$t/e2e-gate.log"
  rc=0
  env "${E2E_ENV[@]}" "FAKE_GH_CALLS=$t/gh-calls" "FAKE_GH_FIXTURE=$fixture" \
    git -C "$from" push origin "$@" > "$t/out" 2>&1 || rc=$?
  if grep -qF -- 'was NOT secret-scanned' "$t/out"; then fail "$label: gitleaks did not run although it is here ($gl)"; fi
}
e2e_push() { # e2e_push <label> <fixture> <refspec> [<directory git runs from>]
  e2e_push_at "$1" "$2" "${4:-$e2e_wt}" "$3"
}
remote_main() { gitq -C "$e2e_origin" rev-parse --verify --quiet refs/heads/main || printf none; }
remote_ref_sha() { # remote_ref_sha <branch>: what the bare origin has on that branch, or none
  gitq -C "$e2e_origin" rev-parse --verify --quiet "refs/heads/$1" || printf none
}
remote_lacks_ref() { # remote_lacks_ref <branch> <label>: the branch is not on the bare origin at all
  if gitq -C "$e2e_origin" rev-parse --verify --quiet "refs/heads/$1" > /dev/null 2>&1; then
    fail "$2: the bare origin has $1, so something was published after all"
  fi
}
remote_lacks() { # remote_lacks <sha> <label>: the refused commit never reached the bare repository at all
  if gitq -C "$e2e_origin" cat-file -e "$1^{commit}" 2> /dev/null; then
    fail "$2: the bare origin holds the refused commit $1, so something was published after all"
  fi
}

# 21. a real push to main whose checks are green: the hook lets it through and the bare remote takes the commit
e2e_commit e2e-green
E2E_GREEN="$E2E_SHA"
e2e_push "21 push main green" "$t/fx-green.json" "HEAD:refs/heads/main"
want_rc 0 "21 push main green"
gh_used "21 push main green"
has "rust-gate success (run 134049989018)" "21 push main green"
[ "$(remote_main)" = "$E2E_GREEN" ] || fail "21 push main green: origin/main is $(remote_main), not the pushed $E2E_GREEN"
ok "21: a real push of a green commit to main -> 0, and the bare origin has it"

# 22. the same with a failed check: refused, the remote untouched, the hook's own guidance and not the self-check's
e2e_commit e2e-red
E2E_RED="$E2E_SHA"
e2e_push "22 push main red" "$t/fx-fail.json" "HEAD:refs/heads/main"
want_rc 1 "22 push main red"
gh_used "22 push main red"
has "rust-gate finished as failure" "22 push main red"
has "$MAIN_TEXT" "22 push main red"
hasnt "origin/main has no require-ci-green.sh" "22 push main red"
hasnt "this checkout's deploy scripts are not origin/main's" "22 push main red"
[ "$(remote_main)" = "$E2E_GREEN" ] \
  || fail "22 push main red: the refused commit reached the remote, which is now $(remote_main)"
remote_lacks "$E2E_RED" "22 push main red"
ok "22: a real push of a red commit to main -> 1, the bare origin still at the green commit, and the refusal is the CI one"

# 23. a real branch push: allowed at once, whatever the checks say, and gh is never reached
e2e_commit e2e-branch
E2E_BRANCH="$E2E_SHA"
e2e_push "23 push a branch" "$t/fx-fail.json" "HEAD:refs/heads/e2e-branch"
want_rc 0 "23 push a branch"
gh_quiet "23 push a branch"
[ "$(gitq -C "$e2e_origin" rev-parse --verify --quiet refs/heads/e2e-branch)" = "$E2E_BRANCH" ] \
  || fail "23 push a branch: the bare origin does not have refs/heads/e2e-branch"
ok "23: a real push of a branch whose checks would fail -> 0 without asking GitHub, and the bare origin has it"

# 24. both of them again from a subdirectory of the work tree, where git also sets GIT_PREFIX=scripts/
e2e_commit e2e-subdir-green
E2E_SUB_GREEN="$E2E_SHA"
e2e_push "24 push main green from scripts/" "$t/fx-green.json" "HEAD:refs/heads/main" "$e2e_wt/scripts"
want_rc 0 "24 push main green from scripts/"
gh_used "24 push main green from scripts/"
[ "$(remote_main)" = "$E2E_SUB_GREEN" ] \
  || fail "24 push main green from scripts/: origin/main is $(remote_main), not the pushed $E2E_SUB_GREEN"
e2e_commit e2e-subdir-red
E2E_SUB_RED="$E2E_SHA"
e2e_push "25 push main red from scripts/" "$t/fx-fail.json" "HEAD:refs/heads/main" "$e2e_wt/scripts"
want_rc 1 "25 push main red from scripts/"
has "$MAIN_TEXT" "25 push main red from scripts/"
hasnt "origin/main has no require-ci-green.sh" "25 push main red from scripts/"
[ "$(remote_main)" = "$E2E_SUB_GREEN" ] \
  || fail "25 push main red from scripts/: the refused commit reached the remote, which is now $(remote_main)"
remote_lacks "$E2E_SUB_RED" "25 push main red from scripts/"
ok "24/25: the same push from a subdirectory of the work tree behaves exactly the same, green and red"

# 26. a real push of a branch whose commits carry Release: hold: refused by the release-hold check, with the hook's
#     own sentence, and the branch never reaches the bare origin.
e2e_hold_commit e2e-held
E2E_HELD="$E2E_SHA"
e2e_push "26 push a held branch" "$t/fx-fail.json" "HEAD:refs/heads/e2e-held-branch"
want_rc 1 "26 push a held branch"
gh_quiet "26 push a held branch"
has 'refs/heads/e2e-held-branch holds 1 commit(s) marked "Release: hold"' "26 push a held branch"
has "the release-hold check did not pass, so nothing was pushed." "26 push a held branch"
remote_lacks_ref e2e-held-branch "26 push a held branch"
remote_lacks "$E2E_HELD" "26 push a held branch"
ok "26: a real push of a branch with a held commit -> 1 with the hook's sentence, nothing on the bare origin"
# Case 26 left the work tree on the held commit, and every case below commits on top of it, so their branches would
# carry the Release: hold line too and be held back as well. Take the work tree back to the commit before it.
gitq -C "$e2e_wt" reset -q --hard HEAD~1

# 27. a real push of a branch whose commits are clean: allowed, and the bare origin takes it
e2e_commit e2e-clean-branch
E2E_CLEAN="$E2E_SHA"
e2e_push "27 push a clean branch" "$t/fx-fail.json" "HEAD:refs/heads/e2e-clean-branch"
want_rc 0 "27 push a clean branch"
gh_quiet "27 push a clean branch"
[ "$(remote_ref_sha e2e-clean-branch)" = "$E2E_CLEAN" ] \
  || fail "27 push a clean branch: the bare origin has $(remote_ref_sha e2e-clean-branch), not the pushed $E2E_CLEAN"
ok "27: a real push of a branch with clean commits -> 0, and the bare origin has it"

# 28. the work tree without scripts/check-release-hold.sh: refused for that and nothing is published. The file is
#     put back afterwards, byte for byte.
e2e_commit e2e-missing-check
E2E_MISSING="$E2E_SHA"
rm "$e2e_wt/scripts/check-release-hold.sh"
e2e_push "28 push without the check script" "$t/fx-fail.json" "HEAD:refs/heads/e2e-missing-branch"
want_rc 1 "28 push without the check script"
gh_quiet "28 push without the check script"
has "the release-hold check is not here" "28 push without the check script"
remote_lacks_ref e2e-missing-branch "28 push without the check script"
remote_lacks "$E2E_MISSING" "28 push without the check script"
cp "$root/scripts/check-release-hold.sh" "$e2e_wt/scripts/check-release-hold.sh"
[ -z "$(gitq -C "$e2e_wt" status --porcelain -- scripts/check-release-hold.sh)" ] \
  || fail "28: the check script was not restored byte for byte"
ok "28: a work tree without the check script -> 1 with the hook's sentence, and the file is back"

# 29. a scripts/check-release-hold.sh in the work tree that ends with 2: the push is refused for that and nothing is
#     published. The real file is put back afterwards, byte for byte.
e2e_commit e2e-broken-check
E2E_BROKEN="$E2E_SHA"
{ printf 'exit 2\n'; tail -n +2 "$root/scripts/check-release-hold.sh"; } > "$e2e_wt/scripts/check-release-hold.sh"
e2e_push "29 push with a check that exits 2" "$t/fx-fail.json" "HEAD:refs/heads/e2e-broken-branch"
want_rc 1 "29 push with a check that exits 2"
gh_quiet "29 push with a check that exits 2"
has "the release-hold check did not pass, so nothing was pushed." "29 push with a check that exits 2"
remote_lacks_ref e2e-broken-branch "29 push with a check that exits 2"
remote_lacks "$E2E_BROKEN" "29 push with a check that exits 2"
cp "$root/scripts/check-release-hold.sh" "$e2e_wt/scripts/check-release-hold.sh"
[ -z "$(gitq -C "$e2e_wt" status --porcelain -- scripts/check-release-hold.sh)" ] \
  || fail "29: the check script was not restored byte for byte"
ok "29: a check script that exits 2 -> 1 with the hook's sentence, and the real file is back"

# 30. a push that only deletes a branch: nothing is published, so the check holds nothing back and the branch is gone
#     from the bare origin
e2e_commit e2e-delete-target
E2E_DELETED="$E2E_SHA"
e2e_push "30 push the branch to delete" "$t/fx-fail.json" "HEAD:refs/heads/e2e-delete-branch"
want_rc 0 "30 push the branch to delete"
[ "$(remote_ref_sha e2e-delete-branch)" = "$E2E_DELETED" ] \
  || fail "30: the bare origin does not have the branch to delete"
e2e_push_at "30 delete the branch" "$t/fx-fail.json" "$e2e_wt" ":refs/heads/e2e-delete-branch"
want_rc 0 "30 delete the branch"
gh_quiet "30 delete the branch"
[ "$(remote_ref_sha e2e-delete-branch)" = none ] \
  || fail "30: the branch is still on the bare origin after the deletion"
ok "30: a push that only deletes a branch -> 0, and the branch is gone from the bare origin"

# 31. two branches in one push, the second one held: refused, and neither of them is on the bare origin
e2e_commit e2e-two-clean
E2E_TWO_CLEAN="$E2E_SHA"
e2e_hold_commit e2e-two-held
E2E_TWO_HELD="$E2E_SHA"
e2e_push_at "31 push two branches" "$t/fx-fail.json" "$e2e_wt" \
  "$E2E_TWO_CLEAN:refs/heads/e2e-two-a" "$E2E_TWO_HELD:refs/heads/e2e-two-b"
want_rc 1 "31 push two branches"
gh_quiet "31 push two branches"
has 'refs/heads/e2e-two-b holds 1 commit(s) marked "Release: hold"' "31 push two branches"
has "the release-hold check did not pass, so nothing was pushed." "31 push two branches"
remote_lacks_ref e2e-two-a "31 push two branches"
remote_lacks_ref e2e-two-b "31 push two branches"
remote_lacks "$E2E_TWO_CLEAN" "31 push two branches"
remote_lacks "$E2E_TWO_HELD" "31 push two branches"
ok "31: two branches in one push, the second one held -> 1, and neither is on the bare origin"

echo "pre-push-hook.test: all cases passed"
