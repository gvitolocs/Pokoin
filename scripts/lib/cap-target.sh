# shellcheck shell=bash
# Sourced by scripts/build-pokoin-rust-release.sh. Sourcing this file only defines cap_target: it runs
# nothing, reads nothing and prints nothing.
#
#   cap_target <dir> [<max_gb>]
#
# Keeps a shared cargo target from outgrowing the disk it lives on.
#
# - <dir> that does not exist, or that is a symlink pointing at nothing, returns 0 and touches nothing.
# - <dir> is resolved with `readlink -f` before it is measured or wiped: on nezopt
#   $POKOIN_DEPLOY_DIR/target-x86 is a symlink to a directory on another disk, and `du` of a symlink
#   without a trailing slash reports the link's own size, so the cap never fired. The measure is
#   `du -xsk -- "$real/"`, and the trailing slash is what keeps -x on the target's own filesystem.
# - Over the cap it prints its report naming both <dir> and $real, then empties $real in place: every
#   entry inside it is removed, the directory itself is not. <dir> stays exactly where it was, symlink
#   included, so cargo writes the next build onto the same other disk instead of recreating a real
#   target-x86 on the root one.
# - The cap is the second argument when it is given, which is how scripts/build-pokoin-rust-release.sh
#   hands it: that script owns POKOIN_DEPLOY_TARGET_MAX_GB -> $MAX_GB, and this function never reads the
#   environment variable itself. Without the argument it falls back to the caller's $MAX_GB, then to 40.
# - The limit is exact rather than truncated: a target over <max_gb> * 1024 * 1024 KiB is wiped, so 0
#   empties any non-empty directory. The report prints the truncated GiB count, as it always did.
# - It refuses, wipes nothing and returns non-zero when $real is "/", $HOME or not a directory. Under
#   the build script's `set -e` that stops the build, which is the point: the alternative is an
#   empty $HOME or an empty / on the way to a cargo build.
# - Everything it prints goes to stderr under the build script's own `build-pokoin-rust-release:` prefix,
#   so one grep still catches every line the release build emits.

cap_target() {
  local dir="$1" cap real home_real kb gb
  cap="${2:-${MAX_GB:-40}}"
  # -e follows the link, so a dangling one lands here and returns 0 like a missing path does.
  [[ -e "$dir" ]] || return 0
  real="$(readlink -f -- "$dir")" || {
    echo "build-pokoin-rust-release: cannot resolve $dir" >&2
    return 1
  }
  if [[ ! -d "$real" ]]; then
    echo "build-pokoin-rust-release: refusing to wipe $dir: $real is not a directory" >&2
    return 1
  fi
  if [[ "$real" == "/" ]]; then
    echo "build-pokoin-rust-release: refusing to wipe $dir: $real is the filesystem root" >&2
    return 1
  fi
  if [[ -n "${HOME:-}" ]]; then
    home_real="$(readlink -f -- "$HOME" 2>/dev/null)" || home_real="$HOME"
    if [[ "$real" == "$HOME" || "$real" == "$home_real" ]]; then
      echo "build-pokoin-rust-release: refusing to wipe $dir: $real is the home directory" >&2
      return 1
    fi
  fi
  kb="$(du -xsk -- "$real/" | cut -f1)" || return 1
  gb=$((kb / 1024 / 1024))
  if ((kb > cap * 1024 * 1024)); then
    echo "build-pokoin-rust-release: $dir ($real) is ${gb} GB (> ${cap}); wiping it" >&2
    if ! find "$real" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +; then
      echo "build-pokoin-rust-release: failed to empty $real" >&2
      return 1
    fi
  fi
  return 0
}
