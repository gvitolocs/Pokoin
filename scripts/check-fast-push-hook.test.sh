#!/usr/bin/env bash
# Run: bash scripts/check-fast-push-hook.test.sh
#
# Tests the push-hook step of scripts/check-fast. That step is the one that says whether a push from this checkout
# is checked at all: where origin is this repository the pre-push hook has to be active, and an inactive hook means
# every push leaves this machine unchecked.
#
# Only step_push_hook runs here, lifted out of scripts/check-fast together with the URL_RE_DEFAULT line it reads, so
# this tests the real code; the rest of check-fast needs cargo, python and a Rust workspace and belongs to
# scripts/check-fast.test.sh. Every case works in a throwaway git repository whose origin is pointed at an address of
# the test's choosing, and whose .githooks/pre-push is either the file the hook path names or another one.
#
# GITHUB_ACTIONS is unset for every case but the one that tests it: these tests run on GitHub, where the step skips
# itself, and a skipped step is never a pass.
# Exits 0 with a message when git is missing: nothing here can run without it.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
export TMPDIR=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$TMPDIR"
box=$(mktemp -d "$TMPDIR/check-fast-push-hook-test.XXXXXX")
# The trap runs on a failing case too, so the throwaway repository never survives the run.
trap 'rm -rf "$box"' EXIT

if ! command -v git >/dev/null 2>&1; then
    echo "SKIPPED: git is not installed, so the check-fast push-hook step is not tested here"
    exit 0
fi

pass=0
fails=0
out=$box/out.txt
repo=$box/repo
rc=0
gh_actions=
ok() { pass=$((pass + 1)); echo "ok   - $1"; }
bad() {
    fails=$((fails + 1))
    echo "FAIL - $1"
    if [ -f "$out" ]; then sed 's/^/       | /' "$out"; fi
}

# ---- the step under test -----------------------------------------------------------------------------------------
step_script=$box/step_push_hook.sh
url_script=$box/url_re.sh
awk '/^step_push_hook\(\) \{/ { f = 1 } f { print } f && /^\}/ { exit }' "$here/check-fast" >"$step_script"
if ! grep -q 'step_push_hook()' "$step_script"; then
    echo "FAIL - no step_push_hook function found in scripts/check-fast, so there is nothing to test here"
    exit 1
fi
if [ "$(grep -c '^URL_RE_DEFAULT=' "$here/check-fast" || true)" != 1 ]; then
    echo "FAIL - scripts/check-fast does not carry exactly one URL_RE_DEFAULT line, so the step has no address to read"
    exit 1
fi
grep '^URL_RE_DEFAULT=' "$here/check-fast" >"$url_script"

# run_step <directory>: the step as check-fast runs it, with $root the repository it runs in. The step's note
# (REASON) is printed, because that is where check-fast reports why a step skipped itself.
run_step() {
    rc=0
    (
        set -euo pipefail
        if [ -n "$gh_actions" ]; then export GITHUB_ACTIONS="$gh_actions"; else unset GITHUB_ACTIONS; fi
        root=$1
        REASON=""
        cd "$root"
        # shellcheck disable=SC1090
        source "$url_script"
        # shellcheck disable=SC1090
        source "$step_script"
        step_push_hook && rc=0 || rc=$?
        printf 'note: %s\n' "$REASON"
        exit "$rc"
    ) >"$out" 2>&1 || rc=$?
}
expect_pass() { if [ "$rc" = 0 ]; then ok "$1: the step passes"; else bad "$1: the step exited $rc, wanted 0"; fi; }
expect_fail() {
    if [ "$rc" = 1 ]; then
        ok "$1: the step fails"
    elif [ "$rc" = 3 ]; then
        bad "$1: the step SKIPPED itself instead of looking at the hook"
    else
        bad "$1: the step exited $rc, wanted a failure"
    fi
}
expect_skip() {
    if [ "$rc" = 3 ]; then
        ok "$1: the step skips itself"
    else
        bad "$1: the step exited $rc, wanted a skip"
    fi
}
says() {
    if grep -qF -- "$2" "$out"; then ok "$1: says '$2'"; else bad "$1: says nothing about '$2': $(cat "$out")"; fi
}

# ---- the throwaway repositories ------------------------------------------------------------------------------------
# core.hooksPath is forced empty on the fixture commits: a host that sets it globally (scripts/setup-git-hooks.sh, or
# a CI lane that wraps this repository's own hooks) would run its guards inside the fixture. The cases that want a
# hooksPath set put it in the repository's own config, which the step then reads.
gitq() { git -C "$repo" -c user.name=t -c user.email=t@example.invalid -c core.hooksPath= "$@"; }
git_plain() { git -C "$repo" "$@"; }
POKOIN_URL=https://github.com/gvitolocs/pokoin.git
OTHER_URL=https://example.invalid/some/other-repository.git

# new_repo <origin url|none>: a repository on main whose .githooks/pre-push is a committed copy of the real hook and
# whose origin is <origin url>, or no origin at all.
new_repo() {
    rm -rf "$repo" "$box/wt"
    mkdir -p "$repo" "$repo/.githooks"
    gitq init -q -b main
    echo base >"$repo/README"
    cp "$here/../.githooks/pre-push" "$repo/.githooks/pre-push"
    chmod +x "$repo/.githooks/pre-push"
    gitq add -A
    gitq commit -qm base
    if [ "$1" != none ]; then
        git_plain remote add origin "$1"
    fi
}
# active: the repository's own core.hooksPath names .githooks, so the hook the step looks for is the real one.
active() { git_plain config core.hooksPath .githooks; }

# ---- 1. no hook at all: the step fails and prints the command that fixes it ---------------------------------------
new_repo "$POKOIN_URL"
run_step "$repo"
expect_fail "1. the hook is not active"
says "1. the hook is not active" "scripts/setup-git-hooks.sh"

# ---- 2. core.hooksPath=.githooks: the hook is the real one and the step passes ------------------------------------
new_repo "$POKOIN_URL"
active
run_step "$repo"
expect_pass "2. core.hooksPath=.githooks"

# ---- 3. a linked work tree with core.hooksPath=.githooks of its own: the step passes ------------------------------
new_repo "$POKOIN_URL"
git_plain worktree add -q --detach "$box/wt" HEAD
git -C "$box/wt" config core.hooksPath .githooks
run_step "$box/wt"
expect_pass "3. a linked work tree"

# ---- 4. the hook file is there but not executable: git would skip it silently, so the step fails -------------------
new_repo "$POKOIN_URL"
active
chmod 644 "$repo/.githooks/pre-push"
run_step "$repo"
expect_fail "4. the hook file is not executable"

# ---- 5. core.hooksPath points at another folder with a pre-push of its own: not this repository's hook -------------
new_repo "$POKOIN_URL"
mkdir -p "$repo/other-hooks"
printf '#!/bin/sh\nexit 0\n' >"$repo/other-hooks/pre-push"
chmod +x "$repo/other-hooks/pre-push"
git_plain config core.hooksPath other-hooks
run_step "$repo"
expect_fail "5. core.hooksPath points at another folder"

# ---- 6. a second address of origin that is this repository: the step looks at the hook, it does not skip ----------
new_repo "$OTHER_URL"
active
git_plain remote set-url --push --add origin "$POKOIN_URL"
run_step "$repo"
expect_pass "6. a push address that is this repository while the fetch address is not"
if grep -qF 'no address of origin is this repository' "$out"; then
    bad "6. the second address was not read"
else
    ok "6. the second address is read"
fi

# ---- 7. an origin that is another repository: nothing of this repository is pushed there --------------------------
new_repo "$OTHER_URL"
run_step "$repo"
expect_skip "7. another repository"
says "7. another repository" "no address of origin is this repository"

# ---- 8. no origin at all -------------------------------------------------------------------------------------------
new_repo none
run_step "$repo"
expect_skip "8. no origin"
says "8. no origin" "no origin remote here"

# ---- 9. GitHub Actions: nothing is pushed from there, whatever the repository looks like --------------------------
new_repo "$POKOIN_URL"
gh_actions=true
run_step "$repo"
gh_actions=
expect_skip "9. GITHUB_ACTIONS=true"
says "9. GITHUB_ACTIONS=true" "nothing is pushed from GitHub Actions"

# ---- 10. the address line is the one .githooks/pre-push carries, and both files carry it once ----------------------
hook_count=$(grep -c '^URL_RE_DEFAULT=' "$here/../.githooks/pre-push" || true)
fast_count=$(grep -c '^URL_RE_DEFAULT=' "$here/check-fast" || true)
if [ "$hook_count" = 1 ] && [ "$fast_count" = 1 ]; then
    ok "10. both files carry the URL_RE_DEFAULT line once"
else
    bad "10. .githooks/pre-push carries it $hook_count time(s), scripts/check-fast $fast_count"
fi
hook_line=$(grep '^URL_RE_DEFAULT=' "$here/../.githooks/pre-push" || true)
fast_line=$(grep '^URL_RE_DEFAULT=' "$here/check-fast" || true)
if [ "$hook_line" = "$fast_line" ]; then
    ok "10. the two lines are the same"
else
    bad "10. the two lines differ: hook '$hook_line', check-fast '$fast_line'"
fi

echo
echo "check-fast-push-hook.test: $pass passed, $fails failed"
[ "$fails" = 0 ]
