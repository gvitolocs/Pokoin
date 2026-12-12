#!/usr/bin/env bash
# Runs every database-backed test of the Rust workspace, each one in its own throwaway Postgres database, and ends
# with one table. Two kinds of row, both discovered from the tree: the `*_flow` test binaries of
# `pokoin-rust/crates/*/tests/`, and every `src` test module whose name ends in `_db_tests`.
# docs/CI.md ("flow-db"), PK-R003 (PKN-03, PKN-04, PKN-05).
#
# Usage: POKOIN_FLOW_ADMIN_URL=postgres://postgres:test@127.0.0.1:5432/postgres scripts/run-flow-tests.sh [--list]
#   --list   print the discovered <name> <package> <database> triples and exit 0, without touching a database
#
# POKOIN_FLOW_ADMIN_URL is the only database this script connects to: a Postgres whose user may create and drop
# databases. Its host must be 127.0.0.1, localhost or ::1, so a wrong variable can never point the run at a real
# server. Each row gets a fresh database named after it (dropped first if an older run left one); the created
# databases are kept afterwards, so a red one can be inspected by hand. PSQL and CARGO name the binaries to call,
# which is what scripts/run-flow-tests.test.sh fakes.
#
# A race test that needs private functions cannot live in tests/, so it lives in the crate's src. That makes it
# invisible to the first discovery, and a `src` database test that nothing runs is worse than none: it prints
# `skipped:` in the `test` job and counts as green. So every tracked `pokoin-rust/crates/<crate>/src/**/*.rs` that
# names POKOIN_TEST_DATABASE_URL must declare its tests in exactly one `mod <name>_db_tests {` module, and each such
# module is one more row: database `flow_lib_<crate>_<module>` (crate dashes become underscores, refused above 63
# characters), run as `cargo test -p <package> --locked --lib -- <module>:: --nocapture`. A file that names the
# variable with no such module or with two, or a crate that declares one module name twice, is refused (exit 1, also
# with --list), so a database unit test can never be left out silently. Its table row and --list line are `lib:<module>`.
#
# A row is NOT ok when `cargo test` exits non-zero, when its output has a line starting with `skipped:` (a guard
# returned early, so nothing was asserted), or when its output has no `test result: ok.` line with at least one
# passed test. That last rule is what stops a row whose own database variable is unset from counting as green.
# Both database variables are exported for every call, so `price_export_flow` really runs instead of skipping.
# Every row runs even after one is not ok.
# Exit: 0 every row ok, 1 a row is not ok, the tree has no flow test, or a _db_tests rule is broken,
#       2 refused to start.
set -euo pipefail

die() { echo "run-flow-tests: $*" >&2; exit 2; }
refuse() { echo "run-flow-tests: $*" >&2; exit 1; }
usage() { echo "usage: POKOIN_FLOW_ADMIN_URL=<localhost postgres URL> $0 [--list]" >&2; exit "${1:-2}"; }

list_only=0
while [ $# -gt 0 ]; do
    case "$1" in
        --list) list_only=1; shift ;;
        -h | --help) usage 0 ;;
        *) echo "run-flow-tests: unknown argument: $1" >&2; usage ;;
    esac
done

root=$(git -C "$(dirname "$0")/.." rev-parse --show-toplevel 2>/dev/null) || die "not inside a git checkout"
rust_dir=$root/pokoin-rust

# ---- discovery: the flow binaries come from the tree, never from a list written in this script ---------------
BINARIES=()
PACKAGES=()
SHORTS=()

# The cargo package of a crate is the [package] name of its Cargo.toml, not a guess from the directory name
# (pokoin-rust/crates/commerce is the package pokoin-commerce).
package_of() { # package_of <crate directory, relative to the repository root>
    local manifest=$root/$1/Cargo.toml
    [ -f "$manifest" ] || die "no Cargo.toml for $1"
    awk '
        /^\[package\]/ { inpkg = 1; next }
        /^\[/ { inpkg = 0 }
        inpkg && /^name[ \t]*=/ {
            sub(/^[^=]*=[ \t]*/, "")
            gsub(/^"|"$/, "")
            print
            exit
        }' "$manifest"
}

discover() {
    local file crate binary short pkg
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        # git's glob * also spans '/', so the shape is checked here rather than trusted: exactly one crate
        # directory, the tests/ directory, a bare <name>_flow.rs in it.
        [[ $file =~ ^pokoin-rust/crates/([^/]+)/tests/([^/]+)_flow\.rs$ ]] \
            || die "unexpected flow test file path: $file"
        crate=pokoin-rust/crates/${BASH_REMATCH[1]}
        binary=${BASH_REMATCH[2]}_flow
        short=${BASH_REMATCH[2]}
        [[ $short =~ ^[a-z0-9_]+$ ]] || die "unexpected flow test file name: $file"
        pkg=$(package_of "$crate")
        [ -n "$pkg" ] || die "no [package] name in $crate/Cargo.toml"
        BINARIES+=("$binary")
        PACKAGES+=("$pkg")
        SHORTS+=("$short")
    done < <(git -C "$root" ls-files 'pokoin-rust/crates/*/tests/*_flow.rs' | LC_ALL=C sort)
}

# ---- second discovery: the database unit tests that live in a crate's src ------------------------------------
# Never a list written in this script either: every tracked src file that names the test database variable owes this
# run one `_db_tests` module, which is what makes a database unit test impossible to leave out silently.
LIB_KEYS=()
LIB_MODULES=()
LIB_PACKAGES=()
LIB_DBS=()

discover_lib() {
    local file crate db key m mod_re pkg
    mod_re='^[[:space:]]*(pub\(crate\)[[:space:]]+)?mod[[:space:]]+([A-Za-z0-9_]*_db_tests)[[:space:]]*[{]'
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        # git's glob * spans '/' and can reach a nested crate, so a path outside <crate>/src/ is not one of ours.
        [[ $file =~ ^pokoin-rust/crates/([^/]+)/src/.+\.rs$ ]] || continue
        crate=pokoin-rust/crates/${BASH_REMATCH[1]}
        [[ $crate =~ ^pokoin-rust/crates/[a-z0-9][a-z0-9_-]*$ ]] || die "unexpected crate directory name: $file"
        [ -f "$root/$file" ] || continue
        grep -qF 'POKOIN_TEST_DATABASE_URL' "$root/$file" || continue
        local -a mods=()
        while IFS= read -r m; do
            [ -n "$m" ] && mods+=("$m")
        done < <(sed -nE "s/${mod_re}.*/\\2/p" "$root/$file")
        if [ "${#mods[@]}" = 0 ]; then
            refuse "$file names POKOIN_TEST_DATABASE_URL but has no \`mod <name>_db_tests {\` line: src that reads the \
test database keeps those tests in exactly one module whose name ends in _db_tests, so this run can never miss one"
        fi
        if [ "${#mods[@]}" -gt 1 ]; then
            refuse "$file names POKOIN_TEST_DATABASE_URL but has ${#mods[@]} modules whose name ends in _db_tests \
(${mods[*]}): exactly one per file, or nothing says which one this run was supposed to cover"
        fi
        m=${mods[0]}
        key=$crate/$m
        local i
        i=0
        while [ "$i" -lt "${#LIB_KEYS[@]}" ]; do
            if [ "${LIB_KEYS[$i]}" = "$key" ]; then
                refuse "$crate declares \`mod $m\` in more than one src file, one of them $file: the filter '$m::' \
cannot tell the two apart, so the rows of one crate would be indistinguishable"
            fi
            i=$((i + 1))
        done
        pkg=$(package_of "$crate")
        [ -n "$pkg" ] || die "no [package] name in $crate/Cargo.toml"
        db=flow_lib_${crate##*/}_${m}
        db=${db//-/_}
        [ "${#db}" -le 63 ] || die "the database name '$db' of $file is ${#db} characters: Postgres truncates a name \
longer than 63, so two rows would share a database; shorten the crate or the module name"
        LIB_KEYS+=("$key")
        LIB_MODULES+=("$m")
        LIB_PACKAGES+=("$pkg")
        LIB_DBS+=("$db")
    done < <(git -C "$root" ls-files 'pokoin-rust/crates/*/src/*.rs' | LC_ALL=C sort)
}

discover
if [ "${#BINARIES[@]}" -eq 0 ]; then
    echo "run-flow-tests: the tree has no pokoin-rust/crates/*/tests/*_flow.rs file; finding zero binaries is a failure" >&2
    exit 1
fi
discover_lib

# ---- the rows of this run: the binaries first, then one per _db_tests module ---------------------------------
NAMES=()
PKGS=()
DBS=()
IS_LIB=()
i=0
while [ "$i" -lt "${#BINARIES[@]}" ]; do
    NAMES+=("${BINARIES[$i]}")
    PKGS+=("${PACKAGES[$i]}")
    DBS+=("flow_${SHORTS[$i]}")
    IS_LIB+=(0)
    i=$((i + 1))
done
i=0
while [ "$i" -lt "${#LIB_MODULES[@]}" ]; do
    NAMES+=("lib:${LIB_MODULES[$i]}")
    PKGS+=("${LIB_PACKAGES[$i]}")
    DBS+=("${LIB_DBS[$i]}")
    IS_LIB+=(1)
    i=$((i + 1))
done

if [ "$list_only" = 1 ]; then
    n=0
    while [ "$n" -lt "${#NAMES[@]}" ]; do
        printf '%s\t%s\t%s\n' "${NAMES[$n]}" "${PKGS[$n]}" "${DBS[$n]}"
        n=$((n + 1))
    done
    exit 0
fi

# ---- the admin URL: required, and only ever a throwaway Postgres on this machine -----------------------------
admin_url=${POKOIN_FLOW_ADMIN_URL:-}
if [ -z "$admin_url" ]; then
    die "POKOIN_FLOW_ADMIN_URL is not set; it must be a Postgres URL whose user may create databases, e.g. postgres://postgres:test@127.0.0.1:5432/postgres (scripts/check-fast --db starts one)"
fi
if [[ $admin_url != *"://"* ]]; then
    die "POKOIN_FLOW_ADMIN_URL has no scheme://; it is not a database URL"
fi
scheme=${admin_url%%://*}
rest=${admin_url#*://}
if [[ $rest == */* ]]; then
    authority=${rest%%/*}
    path_and_query=${rest#*/}
else
    authority=$rest
    path_and_query=""
fi
hostport=${authority##*@}
if [[ $hostport == \[*\]* ]]; then
    host=${hostport%%]*}          # [::1] or [::1]:5432
    host=${host#\[}
elif [[ $hostport == *:*:* ]]; then
    host=$hostport               # a bare IPv6 address, which cannot carry a plain :port
else
    host=${hostport%%:*}         # hostname or IPv4, with or without :port
fi
if [ -z "$host" ]; then
    die "POKOIN_FLOW_ADMIN_URL has no host this script can read ('$admin_url'); the URL of a throwaway Postgres looks like postgres://postgres:test@127.0.0.1:5432/postgres"
fi
case $host in
    127.0.0.1 | localhost | ::1) ;;
    *) die "POKOIN_FLOW_ADMIN_URL has host '$host': this script creates and drops databases, so it refuses any host but 127.0.0.1, localhost or ::1" ;;
esac

# The admin URL with only its database name replaced: credentials, port and options are kept.
db_url() {
    local db=$1 opts=""
    if [[ $path_and_query == *\?* ]]; then opts="?${path_and_query#*\?}"; fi
    printf '%s://%s/%s%s\n' "$scheme" "$authority" "$db" "$opts"
}

psql_bin=${PSQL:-psql}
cargo_bin=${CARGO:-cargo}
command -v "$psql_bin" >/dev/null 2>&1 || die "psql not found ($psql_bin): this is a failure, never a skip"
command -v "$cargo_bin" >/dev/null 2>&1 || die "cargo not found ($cargo_bin): this is a failure, never a skip"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/run-flow-tests.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# ---- one fresh database and one cargo call per row, in sorted order -----------------------------------------
VERDICTS=()
PASSED_COUNTS=()
DURATIONS=()
ok_count=0
i=0
while [ "$i" -lt "${#NAMES[@]}" ]; do
    name=${NAMES[$i]}
    pkg=${PKGS[$i]}
    db=${DBS[$i]}
    url=$(db_url "$db")
    log=$tmp/row-$i.log
    started=$SECONDS
    echo "=== $name ($pkg) in $db"

    rc=0
    "$psql_bin" "$admin_url" -v ON_ERROR_STOP=1 \
        -c "drop database if exists \"$db\"" \
        -c "create database \"$db\"" >>"$log" 2>&1 || rc=$?
    if [ "$rc" = 0 ]; then
        (
            cd "$rust_dir" || exit 97
            export POKOIN_TEST_DATABASE_URL="$url"
            export POKOIN_PRICE_EXPORT_TEST_DATABASE_URL="$url"
            if [ "${IS_LIB[$i]}" = 1 ]; then
                "$cargo_bin" test -p "$pkg" --locked --lib -- "${name#lib:}::" --nocapture
            else
                "$cargo_bin" test -p "$pkg" --locked --test "$name" -- --nocapture
            fi
        ) >>"$log" 2>&1 || rc=$?
    else
        echo "run-flow-tests: creating $db failed, so $name was not run" >>"$log"
    fi
    DURATIONS[i]=$((SECONDS - started))
    cat "$log"
    passed=$(sed -n 's/^test result: ok\. \([0-9]\{1,\}\) passed.*/\1/p' "$log" | awk '{ s += $1 } END { print s + 0 }')
    if [ "$rc" != 0 ]; then
        verdict=FAILED
    elif grep -qE '^skipped:' "$log"; then
        verdict=SKIPPED-INSIDE
    elif [ "$passed" -gt 0 ]; then
        verdict=ok
    else
        verdict=NO-TESTS
    fi
    if [ "$verdict" = ok ]; then ok_count=$((ok_count + 1)); fi
    VERDICTS[i]=$verdict
    PASSED_COUNTS[i]=$passed
    i=$((i + 1))
done

# ---- one table for the whole run ---------------------------------------------------------------------------
printf '\n%-28s %-22s %-15s %7s %9s\n' binary package result passed seconds
i=0
while [ "$i" -lt "${#NAMES[@]}" ]; do
    printf '%-28s %-22s %-15s %7s %8ss\n' "${NAMES[$i]}" "${PKGS[$i]}" "${VERDICTS[$i]}" "${PASSED_COUNTS[$i]}" "${DURATIONS[$i]}"
    i=$((i + 1))
done
# A tree with no _db_tests module says what it always said; the count covers both kinds once there is one.
unit=binaries
if [ "${#LIB_MODULES[@]}" -gt 0 ]; then unit=rows; fi
echo "run-flow-tests: $ok_count of ${#NAMES[@]} $unit ok"
[ "$ok_count" -eq "${#NAMES[@]}" ] || exit 1
