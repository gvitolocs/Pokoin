#!/usr/bin/env bash
# scripts/cap-target.test.sh — proves scripts/lib/cap-target.sh, the shared cargo target cap of
# scripts/build-pokoin-rust-release.sh, on throwaway directories under its own temp dir.
#
# The bug it guards (PK-C088): on nezopt $POKOIN_DEPLOY_DIR/target-x86 is a symlink to a directory on
# another disk. `du` of a symlink without a trailing slash reports the link's own size, so the 40 GB cap
# never fired, and `rm -rf` of the link would have deleted only the link — cargo then recreated a real
# target-x86 on the full root disk. So the cases below put the size in one directory and the name in a
# symlink pointing at it, and require the name to survive while the size goes.
#
# It also requires the refusals: a resolved target of "/", $HOME or a non-directory must stop the wipe,
# not start it. Nothing outside $run is removed — the home case runs inside a subshell whose HOME is a
# directory under $run, and the root case is refused before du and before any rm runs.
#
# Cap units: cap_target truncates its report to GiB, so a cap of 0 KiB and a cap of 1 GiB are the two
# ends the fixture sits between. A few MiB is over 0 and under 1, which is what makes the fires-and-
# does-not-fire pair below real assertions rather than the same test twice.
#
# Usage: bash scripts/cap-target.test.sh
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
lib="$here/lib/cap-target.sh"
tmpbase=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$tmpbase"
run=$(mktemp -d "$tmpbase/pk-c088-cap-target.XXXXXX")
pass=0
fail=0
rc=''
err=''

cleanup() {
    local rc=$?
    rm -rf "$run"
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 1 ]; then
        printf 'FAIL the test stopped early with exit %s; %s is removed either way\n' "$rc" "$run" >&2
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT TERM

ok() { printf 'ok   %s\n' "$1"; pass=$((pass + 1)); }
bad() { printf 'FAIL %s\n' "$1" >&2; fail=$((fail + 1)); }
check() { # check <description> <expected> <actual>
    if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2] got [$3]"; fi
}
exists() { # exists <path>: present | absent, symlink included
    if [ -e "$1" ] || [ -L "$1" ]; then printf present; else printf absent; fi
}
say() { printf '\n== %s\n' "$1"; }

# shellcheck source=/dev/null
source "$lib"

# run_cap <dir> [max_gb]: sets rc to cap_target's status and err to what it printed on stderr.
run_cap() {
    err=$(cap_target "$@" 2>&1 >/dev/null) && rc=0 || rc=$?
}

# fill <dir>: a cargo-target-shaped directory a few MiB wide, dotfiles included, since a glob-based
# emptying would miss them.
fill() {
    local d=$1
    mkdir -p "$d/debug/deps" "$d/.cargo"
    head -c 4194304 /dev/zero >"$d/debug/deps/blob"
    : >"$d/.cargo/.rustc_info.json"
    : >"$d/CACHEDIR.TAG"
}
entries() { # entries <dir>: how many things are left inside it
    find "$1" -mindepth 1 | wc -l | tr -d '[:space:]'
}

say 'sourcing the lib defines the function and runs nothing'
# A lib that ran on source would take the build script down with it, because that script sources it under
# `set -e`.
st=0
bash -c "set -euo pipefail; . '$lib'" >"$run/src.out" 2>"$run/src.err" || st=$?
check 'a shell that only sources it exits 0' 0 "$st"
check 'it printed nothing on stdout' '' "$(cat "$run/src.out")"
check 'it printed nothing on stderr' '' "$(cat "$run/src.err")"
check 'cap_target is a function afterwards' function "$(bash -c ". '$lib'; type -t cap_target")"

say 'a real directory over the cap is emptied in place'
d="$run/real-over"
fill "$d"
before=$(entries "$d")
if [ "$before" -gt 0 ]; then
    ok "the fixture holds $before entries"
else
    bad 'the fixture is empty, so this proves nothing'
fi
run_cap "$d" 0
check 'it returned 0' 0 "$rc"
check 'the directory is empty' 0 "$(entries "$d")"
if [ -d "$d" ]; then
    ok 'the directory itself is still there'
else
    bad 'the directory is gone'
fi
check 'its report names the size and the cap' \
    "build-pokoin-rust-release: $d ($d) is 0 GB (> 0); wiping it" "$err"
run_cap "$d" 0
check 'a second call on the emptied directory returns 0' 0 "$rc"
check 'and it is still empty' 0 "$(entries "$d")"

say 'the same size stays under a cap of 1 GiB, so nothing is removed'
d="$run/under"
fill "$d"
before=$(entries "$d")
run_cap "$d" 1
check 'it returned 0' 0 "$rc"
check 'every entry is still there' "$before" "$(entries "$d")"
check 'and it printed no wipe report' '' "$err"

say 'a symlink to such a directory: the target is emptied, the link stays'
tgt="$run/symlink-target"
fill "$tgt"
link="$run/deploy-target-x86"
ln -s "$tgt" "$link"
run_cap "$link" 0
check 'it returned 0' 0 "$rc"
check 'the directory behind the link is empty' 0 "$(entries "$tgt")"
if [ -L "$link" ]; then
    ok 'the symlink is still a symlink'
else
    bad 'the symlink was deleted'
fi
check 'and it still points at the same place' "$tgt" "$(readlink "$link")"
check 'and it still resolves' present "$(exists "$link")"
check 'its report names both the link and the resolved directory' \
    "build-pokoin-rust-release: $link ($tgt) is 0 GB (> 0); wiping it" "$err"

say 'a missing path and a dangling symlink do nothing'
missing="$run/never-created"
dangling="$run/dangling-link"
ln -s "$run/no-such-directory" "$dangling"
run_cap "$missing" 0
check 'the missing path returned 0' 0 "$rc"
check 'and printed nothing' '' "$err"
check 'nothing was created for it' absent "$(exists "$missing")"
run_cap "$dangling" 0
check 'the dangling symlink returned 0' 0 "$rc"
check 'and printed nothing' '' "$err"
if [ -L "$dangling" ]; then
    ok 'the dangling symlink is still a symlink'
else
    bad 'the dangling symlink was deleted'
fi
check 'and it still points at the same place' "$run/no-such-directory" "$(readlink "$dangling")"
check 'its missing target was not created either' absent "$(exists "$run/no-such-directory")"

say 'with no second argument the cap comes from the caller MAX_GB, then from the 40 default'
d="$run/maxgb"
fill "$d"
before=$(entries "$d")
export MAX_GB=1
run_cap "$d"
check 'MAX_GB=1 leaves a few MiB alone' "$before" "$(entries "$d")"
export MAX_GB=0
run_cap "$d"
check 'MAX_GB=0 wipes it' 0 "$(entries "$d")"
unset MAX_GB
d="$run/maxgb-default"
fill "$d"
before=$(entries "$d")
run_cap "$d"
check 'with MAX_GB unset the 40 default holds' "$before" "$(entries "$d")"

say 'it refuses, returns non-zero and wipes nothing'
# A fake home under $run, so a broken guard empties a temp directory instead of a real one, and only the
# subshell sees that HOME at all.
fakehome="$run/fake-home"
mkdir -p "$fakehome/.ssh"
head -c 512 /dev/urandom >"$fakehome/.ssh/id_ed25519"
homelink="$run/link-to-home"
ln -s "$fakehome" "$homelink"
(
    export HOME="$fakehome"
    e=$(cap_target "$homelink" 0 2>&1 >/dev/null) && r=0 || r=$?
    printf 'rc=%s\nerr=%s\n' "$r" "$e"
) >"$run/home.out"
rc=$(sed -n 's/^rc=//p' "$run/home.out")
err=$(sed -n 's/^err=//p' "$run/home.out")
check 'a symlink to the home directory returns non-zero' 1 "$rc"
check 'its report names the link and the resolved home' \
    "build-pokoin-rust-release: refusing to wipe $homelink: $fakehome is the home directory" "$err"
if [ -s "$fakehome/.ssh/id_ed25519" ]; then
    ok 'the home directory kept its files'
else
    bad 'the home directory was emptied'
fi
check 'and it kept both of its entries' 2 "$(entries "$fakehome")"

# A link to / resolves to / itself, so this is the root guard reached through the same path the wipe
# takes: it has to fire before du, not after rm.
rootlink="$run/link-to-root"
ln -s / "$rootlink"
run_cap "$rootlink" 0
if [ "$rc" != 0 ]; then
    ok 'a symlink to / returns non-zero'
else
    bad 'a symlink to / was accepted (rc '"$rc"')'
fi
check 'its report names the root' \
    "build-pokoin-rust-release: refusing to wipe $rootlink: / is the filesystem root" "$err"
if [ -d /usr/bin ]; then
    ok 'the filesystem is untouched'
else
    bad '/ was emptied'
fi

afile="$run/a-file"
: >"$afile"
filelink="$run/link-to-file"
ln -s "$afile" "$filelink"
run_cap "$filelink" 0
if [ "$rc" != 0 ]; then
    ok 'a symlink to a file returns non-zero'
else
    bad 'a symlink to a file was accepted (rc '"$rc"')'
fi
check 'its report names what it found' \
    "build-pokoin-rust-release: refusing to wipe $filelink: $afile is not a directory" "$err"
if [ -f "$afile" ]; then
    ok 'the file it refused is still there'
else
    bad 'the file was removed'
fi

printf '\n== %s checks passed, %s failed\n' "$pass" "$fail"
if [ "$fail" -ne 0 ]; then
    exit 1
fi
printf 'PASS cap_target resolves the symlink, empties the directory behind it and leaves the link alone\n'
