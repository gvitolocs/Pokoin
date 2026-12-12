#!/usr/bin/env bash
# Activate the pokoin-web git hooks for THIS working tree only.
#
# Uses a per-worktree core.hooksPath (extensions.worktreeConfig), so the
# commit guard (.githooks/pre-commit: the staged secret scan, and the refusal of
# a commit made in the main checkout or a folder with no mark) and the pre-push
# guard (.githooks/pre-push: main takes only a commit whose required CI checks
# are already green, and every published commit is secret-scanned) apply exactly
# to the checkout where you run this script — normally the canonical checkout —
# and leave linked Paseo/git worktrees untouched (they keep default hooks and
# commit normally).
#
# It also writes the mark .githooks/pre-commit reads, pokoin.mainCheckout: true
# in the main checkout, false in another clone of this repository on this host,
# and no mark where the main checkout is not here, so commits stay refused until
# someone says otherwise. POKOIN_CANONICAL_CHECKOUT names the main checkout, and
# the default is the one scripts/require-ci-green.sh warns about. A mark that is
# already there stays, whatever it says.
#
# Run once per clone:   scripts/setup-git-hooks.sh
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"
git config extensions.worktreeConfig true
git config --worktree core.hooksPath .githooks
echo "pokoin-web hooks active for $(pwd -P) (per-worktree core.hooksPath=.githooks): pre-commit (staged secrets, canonical checkout) and pre-push (secret scan of what is published, CI gate on refs/heads/main)"
echo "Linked worktrees are unaffected. Escape hatch: POKOIN_ALLOW_CANONICAL_COMMIT=1 git commit. git push --no-verify skips pre-push, but the deploy entry points run scripts/require-ci-green.sh again."

# The mark .githooks/pre-commit reads. A linked work tree gets none of its own
# and commits normally whatever the main folder is marked; every other folder is
# told here which of the four answers it is.
git_dir="$(git rev-parse --absolute-git-dir)"
common_dir="$(git rev-parse --git-common-dir)"
common_dir="$(cd "$common_dir" && pwd -P)"
if [[ "$git_dir" != "$common_dir" ]]; then
  echo "Linked work tree: no pokoin.mainCheckout mark of its own, and the mark of the main folder is left alone."
else
  main_checkout="${POKOIN_CANONICAL_CHECKOUT:-/home/nez/Projects/Startup/Pokoin/pokoin-web}"
  mark="$(git config --worktree --type=bool --get pokoin.mainCheckout 2>/dev/null)" || mark=
  if [[ -n "$mark" ]]; then
    echo "pokoin.mainCheckout stays $mark in $(pwd -P)."
  elif [[ ! -d "$main_checkout" ]]; then
    echo "No main checkout on this host ($main_checkout), so no pokoin.mainCheckout mark: commits here stay refused."
  elif [[ "$(pwd -P)" -ef "$main_checkout" ]]; then
    git config --worktree pokoin.mainCheckout true
    echo "$(pwd -P) is the main checkout: pokoin.mainCheckout=true, so commits here are refused."
  else
    git config --worktree pokoin.mainCheckout false
    echo "The main checkout is $main_checkout, so this folder is another clone: pokoin.mainCheckout=false, commits here are allowed."
  fi
fi
