#!/usr/bin/env bash
# Run: bash scripts/pre-commit-hook.test.sh
#
# Tests .githooks/pre-commit and scripts/setup-git-hooks.sh with real `git commit` commands in throwaway repositories
# whose core.hooksPath is set, so the hook runs in the environment git hands it and not in a hand-made imitation of it.
# Every case that scans runs the real gitleaks of this host and assembles its secret-shaped string at run time, so the
# clean fixtures scan clean. HOME, GITLEAKS and POKOIN_CANONICAL_CHECKOUT are set here, so no folder of the real host
# plays a part: HOME is a directory of the test's own, and so is the main checkout the setup script looks for. After
# every refusal HEAD is read back and has not moved.
#
# Both files run from a copy inside the throwaway repository — .githooks/pre-commit as the hook git runs, and
# scripts/setup-git-hooks.sh from the repository it configures — and new_repo compares the two copies with the files of
# this checkout, so no case can pass against something else.
# Exit 2 when gitleaks is missing: no case may be skipped into a pass.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
hook="$root/.githooks/pre-commit"
setup="$root/scripts/setup-git-hooks.sh"
t="$(mktemp -d "${TMPDIR:-/tmp}/pre-commit-hook-test.XXXXXX")"
trap 'rm -rf "$t"' EXIT

# ---- the real gitleaks of this host, and a copy of it that says when it was used ---------------------------------
gl="${GITLEAKS:-gitleaks}"
if ! command -v "$gl" > /dev/null 2>&1; then
  if [ -f "$HOME/.local/bin/gitleaks" ] && [ -x "$HOME/.local/bin/gitleaks" ]; then
    gl="$HOME/.local/bin/gitleaks"
  else
    echo "pre-commit-hook.test: gitleaks is not installed; the secret-scan cases cannot run" >&2
    exit 2
  fi
fi
if [[ "$gl" == */* ]]; then
  gl_real="$gl"
else
  gl_real="$(command -v "$gl")"
fi
# The gitleaks of the case that has it in $HOME/.local/bin only: this host's gitleaks behind a wrapper that records
# every call, so that case can say the hook really ran the binary of that folder.
mkdir -p "$t/home-local/.local/bin"
cat > "$t/home-local/.local/bin/gitleaks" << WRAP
#!/bin/sh
echo used >> "$t/wrapper-calls"
exec "$gl_real" "\$@"
WRAP
chmod +x "$t/home-local/.local/bin/gitleaks"
: > "$t/wrapper-calls"

# path_nogl: the PATH of this run with gitleaks taken out of every directory that holds it, so the binary is not on
# PATH at all. Such a directory is replaced by one of symlinks to everything it holds but gitleaks, so the git, env and
# bash of that directory are still there for the commit and for the hook's own #!/usr/bin/env bash.
path_nogl() {
  local kept="" d n=0 mirror f base
  local IFS=:
  # shellcheck disable=SC2086
  for d in $PATH; do
    [ -n "$d" ] || continue
    if [ -x "$d/gitleaks" ]; then
      n=$((n + 1))
      mirror="$t/nogl-bin/$n"
      mkdir -p "$mirror"
      for f in "$d"/*; do
        [ -e "$f" ] || continue
        base="${f##*/}"
        if [ "$base" != gitleaks ]; then ln -sf "$f" "$mirror/$base"; fi
      done
      d="$mirror"
    fi
    kept="${kept:+$kept:}$d"
  done
  printf '%s' "$kept"
}

fail() {
  echo "FAIL: $*" >&2
  if [ -f "$t/out" ]; then sed 's/^/  | /' "$t/out" >&2; fi
  exit 1
}
ok() { echo "ok: $*"; }

# core.hooksPath is forced empty on the fixture commits: the hook is not meant to run there, and a host that sets
# core.hooksPath globally would run its own guard inside every fixture below.
gitq() { git -c user.name=t -c user.email=t@example.invalid -c core.hooksPath= "$@"; }

# A GitHub-token-shaped string, assembled at run time so that this file scans clean.
mk_secret() {
  local s="" i chars=abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789
  for i in $(seq 0 35); do s+=${chars:$(((i * 7 + $1) % 62)):1}; done
  printf '%s_%s' ghp "$s"
}

# ---- the throwaway repository ------------------------------------------------------------------------------------
# new_repo <directory>: a repository on main with one commit, carrying a copy of the hook and of the setup script, and
# with core.hooksPath set so that the commits of the cases below run the hook.
new_repo() {
  rm -rf "$1"
  mkdir -p "$1"
  gitq init -q -b main "$1"
  mkdir -p "$1/.githooks" "$1/scripts"
  cp "$hook" "$1/.githooks/pre-commit"
  cp "$setup" "$1/scripts/setup-git-hooks.sh"
  cp "$root/.gitleaks.toml" "$1/.gitleaks.toml"
  chmod +x "$1/.githooks/pre-commit" "$1/scripts/setup-git-hooks.sh"
  cmp -s "$hook" "$1/.githooks/pre-commit" || fail "the hook copy in $1 is not the .githooks/pre-commit of this checkout"
  cmp -s "$setup" "$1/scripts/setup-git-hooks.sh" || fail "the setup-script copy in $1 is not scripts/setup-git-hooks.sh"
  printf 'base\n' > "$1/f.txt"
  gitq -C "$1" add -A
  gitq -C "$1" commit -q -m base
  git -C "$1" config core.hooksPath .githooks
}
set_mark() { # set_mark <repository> <value>: the mark, written the way scripts/setup-git-hooks.sh writes it
  git -C "$1" config extensions.worktreeConfig true
  git -C "$1" config --worktree pokoin.mainCheckout "$2"
}
read_mark() { # read_mark <repository>: the mark of that folder, empty when there is none
  git -C "$1" config --worktree --type=bool --get pokoin.mainCheckout 2>/dev/null || true
}
stage() { # stage <directory> <name> <content>: one staged file, so the commit has something to commit
  printf '%s\n' "$3" > "$1/$2"
  gitq -C "$1" add "$2"
}

# The environment every case starts from: a HOME of its own, the real gitleaks, and a main checkout that is not here,
# so neither the hook nor the setup script ever looks at a folder of the real host.
mkdir -p "$t/home"
BASE_ENV=("HOME=$t/home" "GITLEAKS=$gl_real" "POKOIN_CANONICAL_CHECKOUT=$t/no-main-checkout")
GIT_EXTRA=(-c user.name=t -c user.email=t@example.invalid)
CE=("${BASE_ENV[@]}")

commit_here() { # commit_here <directory> <message>: a real git commit with CE as its environment and GIT_EXTRA as git's
  HEAD_BEFORE="$(git -C "$1" rev-parse HEAD)"
  : > "$t/out"
  rc=0
  env "${CE[@]}" git "${GIT_EXTRA[@]}" -C "$1" commit -m "$2" > "$t/out" 2>&1 || rc=$?
  HEAD_AFTER="$(git -C "$1" rev-parse HEAD)"
}
allowed() { # allowed <label>: the commit went through and HEAD moved
  [ "$rc" = 0 ] || fail "$1: expected exit 0, got $rc"
  [ "$HEAD_BEFORE" != "$HEAD_AFTER" ] || fail "$1: HEAD did not move, so nothing was committed"
}
refused() { # refused <label>: the commit was refused and HEAD has not moved
  [ "$rc" = 1 ] || fail "$1: expected exit 1, got $rc"
  [ "$HEAD_BEFORE" = "$HEAD_AFTER" ] || fail "$1: HEAD moved from $HEAD_BEFORE to $HEAD_AFTER although the commit was refused"
}
want_rc() { [ "$rc" = "$1" ] || fail "$2: expected exit $1, got $rc"; }
has() { grep -qF -- "$1" "$t/out" || fail "$2: output lacks '$1'"; }
hasnt() { if grep -qF -- "$1" "$t/out"; then fail "$2: output has '$1'"; fi; }
SCAN_TEXT='pokoin-web: commit rejected, gitleaks found a secret in the staged content.'
MARK_TEXT='commit rejected in the CANONICAL checkout'
NOGL_TEXT='was NOT secret-scanned'

# ---- 1. gitleaks in $HOME/.local/bin and not on PATH: a staged secret is refused, clean content passes -----------
new_repo "$t/repo-local-bin"
set_mark "$t/repo-local-bin" false
stage "$t/repo-local-bin" f.txt "still clean"
CE=("${BASE_ENV[@]}" "HOME=$t/home-local" "GITLEAKS=$t/no-such-gitleaks" "PATH=$(path_nogl)")
commit_here "$t/repo-local-bin" "clean content, the binary of ~/.local/bin"
allowed "1 clean content"
hasnt "$NOGL_TEXT" "1 clean content"
if [ ! -s "$t/wrapper-calls" ]; then fail "1: the binary that ran was not \$HOME/.local/bin/gitleaks"; fi
stage "$t/repo-local-bin" cfg.txt "$(mk_secret 1)"
commit_here "$t/repo-local-bin" "a staged secret"
refused "1 staged secret"
has "$SCAN_TEXT" "1 staged secret"
ok "1: gitleaks in \$HOME/.local/bin and not on PATH -> that binary ran, a staged secret is refused, clean content passes without a warning"

# ---- 2. no gitleaks anywhere: one warning, and a commit that is allowed passes ----------------------------------
new_repo "$t/repo-no-gl"
set_mark "$t/repo-no-gl" false
stage "$t/repo-no-gl" f.txt "still clean"
CE=("${BASE_ENV[@]}" "GITLEAKS=$t/no-such-gitleaks" "PATH=$(path_nogl)")
commit_here "$t/repo-no-gl" "clean content without gitleaks"
allowed "2 clean content"
has "$NOGL_TEXT" "2 clean content"
ok "2: no gitleaks and no ~/.local/bin/gitleaks -> 0 with the warning that the staged content was not scanned"

# ---- 3. the same host without gitleaks, in a folder that is the main checkout: the warning and the refusal ------
new_repo "$t/repo-no-gl-main"
set_mark "$t/repo-no-gl-main" true
stage "$t/repo-no-gl-main" f.txt "still clean"
CE=("${BASE_ENV[@]}" "GITLEAKS=$t/no-such-gitleaks" "PATH=$(path_nogl)")
commit_here "$t/repo-no-gl-main" "clean content without gitleaks, in the main checkout"
refused "3 without gitleaks"
has "$NOGL_TEXT" "3 without gitleaks"
has "$MARK_TEXT" "3 without gitleaks"
ok "3: no gitleaks anywhere and the mark true -> the warning is printed and the commit is still refused"

# ---- 4 and 5. a linked work tree commits, whatever the main folder is marked ------------------------------------
new_repo "$t/main-co"
git -C "$t/main-co" worktree add -q --detach "$t/wt" HEAD
stage "$t/wt" f.txt "work tree commit"
CE=("${BASE_ENV[@]}")
commit_here "$t/wt" "in a linked work tree with no mark anywhere"
allowed "4 linked work tree"
hasnt "$MARK_TEXT" "4 linked work tree"
set_mark "$t/main-co" true
stage "$t/wt" f.txt "work tree commit, marked main"
commit_here "$t/wt" "in a linked work tree whose main folder is marked true"
allowed "5 linked work tree"
hasnt "$MARK_TEXT" "5 linked work tree"
ok "4/5: a linked work tree commits with and without a mark in the main folder, and says nothing about it"

# ---- 6. no mark, the mark true, and a mark that is neither true nor false: all three refuse the commit ----------
for m in none true notabool; do
  new_repo "$t/repo-mark"
  if [ "$m" != none ]; then set_mark "$t/repo-mark" "$m"; fi
  stage "$t/repo-mark" f.txt "still clean"
  CE=("${BASE_ENV[@]}")
  commit_here "$t/repo-mark" "refused for the mark $m"
  refused "6 mark $m"
  has "$MARK_TEXT" "6 mark $m"
done
ok "6: no mark, the mark true and a mark that is neither -> 1 with the refusal, and HEAD has not moved"

# ---- 7. the mark false: the commit passes, and a staged secret is still refused ---------------------------------
new_repo "$t/repo-false"
set_mark "$t/repo-false" false
stage "$t/repo-false" f.txt "still clean"
CE=("${BASE_ENV[@]}")
commit_here "$t/repo-false" "marked false"
allowed "7 marked false"
stage "$t/repo-false" cfg.txt "$(mk_secret 3)"
commit_here "$t/repo-false" "a staged secret, marked false"
refused "7 staged secret"
has "$SCAN_TEXT" "7 staged secret"
ok "7: the mark false -> 0, and a staged secret is refused by the scan that runs before it"

# ---- 8. the mark false given only by `git -c`: not this folder's own setting, so the commit is refused ---------
new_repo "$t/repo-c-flag"
set_mark "$t/repo-c-flag" true
stage "$t/repo-c-flag" f.txt "still clean"
CE=("${BASE_ENV[@]}")
GIT_EXTRA=(-c user.name=t -c user.email=t@example.invalid -c pokoin.mainCheckout=false)
commit_here "$t/repo-c-flag" "false given by -c only"
refused "8 git -c"
has "$MARK_TEXT" "8 git -c"
GIT_EXTRA=(-c user.name=t -c user.email=t@example.invalid)
ok "8: pokoin.mainCheckout=false given by -c only -> 1, because the hook reads the folder's own git settings"

# ---- 9. the mark false given only by the global settings: the same -----------------------------------------------
new_repo "$t/repo-global"
set_mark "$t/repo-global" true
stage "$t/repo-global" f.txt "still clean"
mkdir -p "$t/home-global"
printf '[pokoin]\n\tmainCheckout = false\n' > "$t/home-global/.gitconfig"
CE=("${BASE_ENV[@]}" "HOME=$t/home-global")
commit_here "$t/repo-global" "false given by the global settings only"
refused "9 global settings"
has "$MARK_TEXT" "9 global settings"
ok "9: pokoin.mainCheckout=false in the global settings only -> 1, for the same reason"

# ---- 10. the escape hatch without a mark --------------------------------------------------------------------------
new_repo "$t/repo-allow"
stage "$t/repo-allow" f.txt "still clean"
CE=("${BASE_ENV[@]}" "POKOIN_ALLOW_CANONICAL_COMMIT=1")
commit_here "$t/repo-allow" "the escape hatch, no mark"
allowed "10 escape hatch"
hasnt "$MARK_TEXT" "10 escape hatch"
ok "10: POKOIN_ALLOW_CANONICAL_COMMIT=1 without a mark -> 0"

# ---- the setup script, run from the copy inside each throwaway repository ----------------------------------------
run_setup() { # run_setup <directory to run in> <main checkout>: the setup script of that repository, from inside it
  : > "$t/out"
  rc=0
  ( cd "$1" && env "HOME=$t/home" "GITLEAKS=$gl_real" "POKOIN_CANONICAL_CHECKOUT=$2" \
      bash scripts/setup-git-hooks.sh ) > "$t/out" 2>&1 || rc=$?
}
says() { grep -qF -- "$2" "$t/out" || fail "$1: the setup script said nothing about '$2': $(cat "$t/out")"; }
mark_is() { # mark_is <label> <repository> <value>: the mark of that folder, empty for none
  if [ "$(read_mark "$2")" != "$3" ]; then fail "$1: the mark is '$(read_mark "$2")', wanted '$3'"; fi
}

# 11. the folder is the main checkout: the mark is true
new_repo "$t/setup-main"
run_setup "$t/setup-main" "$t/setup-main"
want_rc 0 "11 setup in the main checkout"
says "11 setup in the main checkout" "is the main checkout"
mark_is "11 setup in the main checkout" "$t/setup-main" true
ok "11: scripts/setup-git-hooks.sh in the main checkout -> pokoin.mainCheckout=true"

# 12. the same folder reached through a link: -ef says it is the same folder, so the mark is true
mkdir -p "$t/links"
new_repo "$t/setup-linked"
ln -s "$t/setup-linked" "$t/links/linked"
run_setup "$t/links/linked" "$t/links/linked"
want_rc 0 "12 setup through a link"
says "12 setup through a link" "is the main checkout"
mark_is "12 setup through a link" "$t/setup-linked" true
ok "12: the main checkout reached through a link -> pokoin.mainCheckout=true, because -ef says it is one folder"

# 13. another clone while the main checkout is on this host: the mark is false
new_repo "$t/setup-other"
run_setup "$t/setup-other" "$t/setup-main"
want_rc 0 "13 setup in another clone"
says "13 setup in another clone" "another clone"
mark_is "13 setup in another clone" "$t/setup-other" false
ok "13: another clone while the main checkout is here -> pokoin.mainCheckout=false"

# 14. the main checkout is not on this host: no mark, so commits stay refused
new_repo "$t/setup-absent"
run_setup "$t/setup-absent" "$t/no-main-checkout"
want_rc 0 "14 setup without a main checkout"
says "14 setup without a main checkout" "No main checkout on this host"
mark_is "14 setup without a main checkout" "$t/setup-absent" ""
ok "14: the main checkout is not on this host -> no mark, so commits here stay refused"

# 15. a mark that is already there stays, whatever it says, in a folder that is not the main checkout
new_repo "$t/setup-keep"
set_mark "$t/setup-keep" true
run_setup "$t/setup-keep" "$t/setup-main"
want_rc 0 "15 setup with a mark already there"
says "15 setup with a mark already there" "stays true"
mark_is "15 setup with a mark already there" "$t/setup-keep" true
ok "15: a mark that is already there stays true in a folder that is not the main checkout"

# 16. a linked work tree gets no mark of its own, and the one of the main folder is left alone
set_mark "$t/main-co" false
run_setup "$t/wt" "$t/main-co"
want_rc 0 "16 setup in a linked work tree"
says "16 setup in a linked work tree" "Linked work tree"
mark_is "16 setup in a linked work tree" "$t/wt" ""
mark_is "16 setup in a linked work tree" "$t/main-co" false
ok "16: a linked work tree gets no mark of its own and leaves the mark of the main folder alone"

# ---- 17. the two hooks find the same binary ------------------------------------------------------------------------
fn_of() { awk '/^gitleaks_binary\(\) \{/ { f = 1 } f { print } f && /^\}/ { exit }' "$1"; }
pre_commit_fn="$(fn_of "$hook")"
push_hook_fn="$(fn_of "$root/.githooks/pre-push")"
if [ -z "$pre_commit_fn" ]; then fail "17: .githooks/pre-commit carries no gitleaks_binary function"; fi
if [ -z "$push_hook_fn" ]; then fail "17: .githooks/pre-push carries no gitleaks_binary function"; fi
if [ "$pre_commit_fn" != "$push_hook_fn" ]; then fail "17: the two hooks do not carry the same gitleaks_binary function"; fi
ok "17: gitleaks_binary is the same in .githooks/pre-commit and .githooks/pre-push, and not empty"

echo "pre-commit-hook.test: all cases passed"
