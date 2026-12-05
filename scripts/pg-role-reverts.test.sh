#!/usr/bin/env bash
# scripts/pg-role-reverts.test.sh — proves that migrations 120-125 and 154 and their reverts in
# scripts/sql-reverts/ round-trip a database, on a throwaway Postgres and against nothing else.
#
# What it does: starts one postgres:17-alpine container with no network and a memory and CPU cap,
# builds a small stand-in of the catalog in it (these migrations reference tables that only
# production's long history has), applies 120 to 123 and snapshots the privileges, then applies 124,
# 125 and 154 and every revert, and requires the privilege snapshot to be the one taken before. The
# baseline sits after 120 to 123 because those four reverts keep the objects they adopted on purpose;
# they are checked instead by counting the objects still present. It then runs every revert a second
# time, because each of them claims to be idempotent.
#
# It never opens a connection to a real database: every statement goes through `docker exec` into a
# container this script created and removes, named pk-c075-*, over the local socket only. The
# container is removed by the EXIT trap on success, on failure and on Ctrl-C. A Docker daemon that is
# not reachable is reported and exits 77: a run that could not test anything is never called green.
#
# The fixture's functions are stand-ins, not copies: the two artists trigger functions and the counts
# refresh carry the SECURITY DEFINER and `set search_path = public` of 068, 073 and the live writer,
# and each of them writes something the test can read back. Migration 154 grants nothing for the
# trigger functions — firing a trigger needs EXECUTE only when the trigger is created — so what proves
# they ran is their writes.
#
# Usage: bash scripts/pg-role-reverts.test.sh
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/.." && pwd)
image=postgres:17-alpine
ctr=pk-c075-pg-reverts-$$
tmpbase=${TMPDIR:-$HOME/scratch/tmp}
mkdir -p "$tmpbase"
run=$(mktemp -d "$tmpbase/pk-c075-pg-reverts.XXXXXX")
started=''
pass=0
fail=0

# pokoin_marketplace plus two game databases stand for the whole scope of 121-125: pokoin_magic is a
# satellite with a 123 block of its own, and pokoin_scan_language stays out of scope on purpose so the
# \if guard of 124 and 154 is exercised as well as the grants.
games=(pokoin_marketplace pokoin_magic pokoin_yugioh)

cleanup() {
    local rc=$?
    if [ -n "$started" ]; then
        # -v: the image declares a VOLUME for the data directory, so the run left an anonymous volume
        # behind, and rm without -v keeps it on the host forever.
        docker rm -f -v "$ctr" >/dev/null 2>&1 || true
    fi
    rm -rf "$run"
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 77 ]; then
        printf 'FAIL the test stopped early with exit %s; the container %s is removed either way\n' \
            "$rc" "$ctr" >&2
    fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT TERM

ok() {
    printf 'ok   %s\n' "$1"
    pass=$((pass + 1))
}
bad() {
    printf 'FAIL %s\n' "$1" >&2
    fail=$((fail + 1))
}
check() { # check <description> <expected> <actual>
    if [ "$2" = "$3" ]; then
        ok "$1"
    else
        bad "$1: expected [$2] got [$3]"
    fi
}
say() { printf '\n== %s\n' "$1"; }

q() { # q <database> <sql>: the rows, unaligned, on stdout
    local db=$1 sql=$2 out
    if ! out=$(printf '%s\n' "$sql" |
        docker exec -i "$ctr" psql -U pokoin_marketplace -d "$db" -XAtq -v ON_ERROR_STOP=1 2>&1); then
        bad "$db: this query failed: $out"
        return 1
    fi
    printf '%s\n' "$out"
}

# No -q: three assertions below grep this output for a `\echo` skip line and for a NOTICE, and -q
# suppresses non-query output. The callers either discard it or search it, so the noise costs nothing.
run_sql() { # run_sql <database> <file> [extra psql argument]: apply one migration or revert file
    local db=$1 file=$2 extra=${3-} out
    if [ -n "$extra" ]; then
        if ! out=$(docker exec -i "$ctr" psql -U pokoin_marketplace -d "$db" -X -v ON_ERROR_STOP=1 \
            -v "$extra" -f - <"$file" 2>&1); then
            bad "$(basename "$file") on $db exited non-zero: $out"
            return 1
        fi
    else
        if ! out=$(docker exec -i "$ctr" psql -U pokoin_marketplace -d "$db" -X -v ON_ERROR_STOP=1 \
            -f - <"$file" 2>&1); then
            bad "$(basename "$file") on $db exited non-zero: $out"
            return 1
        fi
    fi
    printf '%s\n' "$out"
}

expect_denied() { # expect_denied <description> <database> <sql>: it must fail on a privilege
    local what=$1 db=$2 sql=$3 out
    if out=$(printf '%s\n' "$sql" |
        docker exec -i "$ctr" psql -U pokoin_marketplace -d "$db" -XAtq -v ON_ERROR_STOP=1 2>&1); then
        bad "$what: it ran, and it must not have"
        return 0
    fi
    case $out in
    *permission*"denied"*) ok "$what" ;;
    *) bad "$what: it failed, but not on a privilege: $out" ;;
    esac
}

# ---- the throwaway Postgres ------------------------------------------------------------------------------

if ! command -v docker >/dev/null 2>&1; then
    printf 'skipped: docker is not installed, so no scratch Postgres can be started\n'
    exit 77
fi
if ! docker info >/dev/null 2>&1; then
    printf 'skipped: no reachable Docker daemon, so no scratch Postgres can be started\n'
    exit 77
fi

say 'starting the scratch Postgres'
# trust, because the image refuses to initialise without a password: this container has --network
# none, so the unix socket inside it is the only way in and no credential adds anything to test.
docker run -d --name "$ctr" --memory 1g --cpus 1 --network none \
    -e POSTGRES_HOST_AUTH_METHOD=trust \
    -e POSTGRES_USER=pokoin_marketplace \
    -e POSTGRES_DB=pokoin_marketplace \
    "$image" >/dev/null
started=1

# Not pg_isready, and not the unix socket: the image runs a temporary server while it initialises the
# cluster and stops it again, so pg_isready and any socket query answer ready during init — the first
# statement of the run then lands in the gap and dies on "FATAL: terminating connection due to
# administrator command". That temporary server listens on no TCP address (listen_addresses=''), while
# the real one listens on 127.0.0.1 inside the container even with --network none, so this probe goes
# over TCP: a TCP answer means init is over. A query is still the only honest readiness probe.
ready=''
for _ in $(seq 1 120); do
    if printf 'select 1\n' |
        docker exec -i "$ctr" psql -h 127.0.0.1 -U pokoin_marketplace -d postgres -XAtq >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 1
done
if [ -z "$ready" ]; then
    printf 'FAIL the scratch Postgres never became ready; its log follows\n' >&2
    docker logs "$ctr" >&2 || true
    exit 1
fi
ok 'postgres:17-alpine is up, no network, 1g memory, 1 cpu'

for db in pokoin_magic pokoin_yugioh pokoin_scan_language; do
    q postgres "create database $db owner pokoin_marketplace" >/dev/null
done
for db in "${games[@]}"; do
    check "database $db is there" "$db" "$(q "$db" 'select current_database()')"
done

# ---- the stand-in catalog --------------------------------------------------------------------------------

say 'building the stand-in catalog'
cat >"$run/fixture.sql" <<'SQL'
-- The tables 120 to 125 and 154 reference. The names are real, the columns are only what these
-- migrations and the newset role's grants touch.
create table if not exists public.cardtrader_pokemon_blueprints (id bigint primary key, name text);
create table if not exists public.marketplace_list_snapshots (id bigint primary key, blueprint_id bigint, price numeric);
create table if not exists public.marketplace_cards (card_id text primary key, name text);

-- 093: what the nightly's ocr step stores. No sequence, no trigger.
create table if not exists public.marketplace_card_ocr (
    card_id text primary key,
    leftover_id bigint,
    name text,
    set_name text,
    card_number text,
    ocr_text text,
    junk boolean not null default false,
    ok boolean not null default true,
    engine text,
    crop text,
    line_count integer,
    updated_at timestamptz not null default now());

-- The artists table (its own DDL lives in the CardVault schema) with the generated card_id of
-- D00003K, and the candidates its triggers write as their owner.
create table if not exists public.marketplace_blueprint_artists (
    blueprint_id bigint primary key,
    card_id bigint generated always as (blueprint_id * 2) stored,
    artist text,
    illustrator text,
    source text,
    updated_at timestamptz not null default now());
create table if not exists public.marketplace_search_candidates (
    card_id bigint primary key,
    version text,
    card_name text,
    artist text,
    illustrator text);
insert into public.marketplace_search_candidates (card_id, version, card_name, artist)
values (7, 'v0', 'Test Card', 'Someone')
on conflict (card_id) do nothing;
-- The row the artists triggers reach for: blueprint 11 has the generated card_id 22 of D00003K.
insert into public.marketplace_search_candidates (card_id, version, card_name, artist, illustrator)
values (22, 'v1', 'Test Card', '', '')
on conflict (card_id) do nothing;
-- The same artwork group, two rows wide: blueprint 12 is card_id 24 and its sibling printing of that
-- version is 26. Both start with an empty artist, so every write an artists trigger makes is one the
-- inserting role could not have made itself.
insert into public.marketplace_search_candidates (card_id, version, card_name, artist, illustrator)
values (24, 'v2', 'Test Card 2', '', ''), (26, 'v2', 'Same Art Sibling', '', '')
on conflict (card_id) do nothing;

-- 152, the table the nightly's note-recording path writes. The real one has a foreign key to
-- pokoin_pokemon_blueprints, which this stand-in catalog does not have.
create table if not exists public.marketplace_card_pipeline_notes (
    blueprint_id bigint not null,
    facet text not null check (facet in ('ocr', 'artist', 'layout', 'cm_link')),
    reason text not null,
    detail text not null default '',
    noted_at timestamptz not null default now(),
    primary key (blueprint_id, facet));

-- 068's copy, in miniature: the same artwork group is the candidate's version, and every other
-- printing of that group gets this artist as its own same_artwork row. The nested insert of that row
-- returns at once on the depth guard, exactly as in 068.
create or replace function public.marketplace_blueprint_artists_copy_same_art() returns trigger
language plpgsql security definer set search_path = public
as $trig$
declare
    grp text;
begin
    if new.source = 'same_artwork' or pg_trigger_depth() > 1 then
        return new;
    end if;
    select c.version into grp from public.marketplace_search_candidates c where c.card_id = new.card_id;
    if coalesce(grp, '') <> '' then
        insert into public.marketplace_blueprint_artists (blueprint_id, artist, illustrator, source)
        select div(c.card_id, 2), new.artist, new.illustrator, 'same_artwork'
          from public.marketplace_search_candidates c
         where c.version = grp and c.card_id <> new.card_id
        on conflict (blueprint_id) do nothing;
    end if;
    return new;
end;
$trig$;

-- 073's denormalisation: the candidate row of this printing gets its artist, written as the function
-- owner. The nightly role holds no UPDATE on marketplace_search_candidates, so this write only happens
-- because the trigger runs as its owner.
create or replace function public.marketplace_candidates_sync_artist() returns trigger
language plpgsql security definer set search_path = public
as $trig$
begin
    update public.marketplace_search_candidates
       set artist = new.artist, illustrator = new.illustrator
     where card_id = new.card_id;
    return new;
end;
$trig$;

drop trigger if exists marketplace_blueprint_artists_copy_same_art on public.marketplace_blueprint_artists;
create trigger marketplace_blueprint_artists_copy_same_art after insert
    on public.marketplace_blueprint_artists for each row
    execute function public.marketplace_blueprint_artists_copy_same_art();

drop trigger if exists marketplace_blueprint_artists_sync_candidate on public.marketplace_blueprint_artists;
create trigger marketplace_blueprint_artists_sync_candidate
    after insert or update of artist, illustrator or delete
    on public.marketplace_blueprint_artists for each row
    execute function public.marketplace_candidates_sync_artist();

-- One definer and one invoker function, so 124's revoke from PUBLIC and its revert's restore of the
-- one and the untouched state of the other are both visible in the snapshot.
create or replace function public.probe_definer() returns int language sql security definer
set search_path = public as $fn$ select 1 $fn$;
create or replace function public.probe_invoker() returns int language sql as $fn$ select 1 $fn$;

-- public.refresh_marketplace_artist_card_counts(), the function the artists step calls and 154 decides
-- on. As on the live writer: SECURITY DEFINER, search_path = public, owned by the superuser, defined
-- outside this repository. The stamp it leaves is what proves a call by the nightly role really ran:
-- that table's UPDATE is not one of the role's rights.
create or replace function public.refresh_marketplace_artist_card_counts() returns text
language plpgsql security definer set search_path = public
as $fn$
begin
    update public.marketplace_blueprint_artists
       set updated_at = '2000-01-01T00:00:00Z'
     where blueprint_id = 11;
    return 'stamped';
end;
$fn$;

insert into public.cardtrader_pokemon_blueprints (id, name) values (11, 'base'), (12, 'ex')
on conflict (id) do nothing;
insert into public.marketplace_cards (card_id, name) values ('c11', 'base card')
on conflict (card_id) do nothing;
SQL
for db in "${games[@]}"; do
    run_sql "$db" "$run/fixture.sql" >/dev/null
done
ok 'stand-in catalog in'" ${games[*]}"

# The snapshot is behavioural, not raw ACLs: revoking from PUBLIC and granting it back leaves an
# explicit ACL where there was none, which means exactly the same thing and would otherwise read as
# drift. Every row is something a client can observe.
cat >"$run/snapshot.sql" <<'SQL'
select 'db-owner|' || current_database() || '|' || pg_get_userbyid(datdba)
  from pg_database where datname = current_database()
union all
select 'db-public|' || has_database_privilege('public', current_database(), 'CONNECT') || '|' ||
                   has_database_privilege('public', current_database(), 'TEMPORARY')
union all
-- no coalesce: NULL is the default ACL (owner and PUBLIC, both filtered below), and aclexplode errors on '{}'[]
select 'db-grants|' || count(*)
  from pg_database d cross join aclexplode(d.datacl) as x
 where d.datname = current_database()
   and x.grantee <> 0 and x.grantee <> d.datdba
union all
select 'nsp|' || nspname || '|' || pg_get_userbyid(nspowner) || '|' ||
       has_schema_privilege('public', nspname, 'USAGE') || '|' ||
       has_schema_privilege('public', nspname, 'CREATE')
  from pg_namespace
 where nspname = 'public' or nspname like 'marketplace%'
union all
select 'rel|' || c.oid::regclass::text || '|' || pg_get_userbyid(relowner) || '|' ||
       has_table_privilege('public', c.oid, 'SELECT') || '|' ||
       has_table_privilege('public', c.oid, 'INSERT')
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace%')
   and c.relkind in ('r', 'p', 'v', 'm', 'f')
union all
select 'seq|' || c.oid::regclass::text || '|' || pg_get_userbyid(relowner) || '|' ||
       has_sequence_privilege('public', c.oid, 'USAGE')
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace%') and c.relkind = 'S'
union all
select 'rel-grants|' || count(*)
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 cross join aclexplode(c.relacl) as x
 where (n.nspname = 'public' or n.nspname like 'marketplace%')
   and x.grantee <> 0 and x.grantee <> c.relowner
union all
select 'fn|' || p.oid::regprocedure::text || '|' || pg_get_userbyid(proowner) || '|' ||
       p.prosecdef || '|' || has_function_privilege('public', p.oid, 'EXECUTE')
  from pg_proc p join pg_namespace n on n.oid = p.pronamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace%')
   and not exists (select 1 from pg_depend d
                    where d.classid = 'pg_proc'::regclass and d.objid = p.oid and d.deptype = 'e')
union all
select 'fn-grants|' || count(*)
  from pg_proc p join pg_namespace n on n.oid = p.pronamespace
 cross join aclexplode(p.proacl) as x
 where (n.nspname = 'public' or n.nspname like 'marketplace%')
   and x.grantee <> 0 and x.grantee <> p.proowner
union all
select 'defacl|' || count(*)
  from pg_default_acl d join pg_namespace n on n.oid = d.defaclnamespace
 where coalesce(array_to_string(d.defaclacl, ','), '') <> ''
union all
select 'role-setting|' || count(*)
  from pg_db_role_setting s join pg_roles r on r.oid = s.setrole
 where r.rolname like 'pokoin%'
union all
select 'role|' || rolname || '|' || rolsuper || '|' || rolconnlimit
  from pg_roles where rolname like 'pokoin%'
order by 1;
SQL

snapshot() { # snapshot <database> <file>
    if ! docker exec -i "$ctr" psql -U pokoin_marketplace -d "$1" -XAtq -v ON_ERROR_STOP=1 \
        -f - <"$run/snapshot.sql" >"$2" 2>"$2.err"; then
        bad "the privilege snapshot of $1 failed: $(cat "$2.err")"
        return 1
    fi
}

say 'the state before any of these migrations'
for db in "${games[@]}"; do
    snapshot "$db" "$run/plain.$db.txt"
done
for db in "${games[@]}"; do
    if grep -q '^role|pokoin_api_read|' "$run/plain.$db.txt"; then
        bad "$db: a least-privilege role already exists in the scratch database"
    else
        ok "$db: no least-privilege role exists yet ($(wc -l <"$run/plain.$db.txt") rows snapshotted)"
    fi
done

# ---- apply ---------------------------------------------------------------------------------------------

say 'applying 120 to 123'
run_sql pokoin_marketplace "$repo/scripts/sql/120_admin_debug_tables.sql" >/dev/null
ok '120 applied on the writer database'
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql/121_list_snapshot_formats.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql/122_cardtrader_listing_cache.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql/123_satellite_ingest_schemas.sql" >/dev/null
done
ok '121, 122 and 123 applied in every database in scope'

check '120 made its five tables' 5 "$(q pokoin_marketplace "
select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname in
   ('marketplace_blueprint_classification_overrides', 'marketplace_artist_debug_skips',
    'marketplace_cm_scrape_observations', 'marketplace_cm_refinement_log',
    'marketplace_cm_verified_links') and c.relkind = 'r'")"
check '121 made its six columns' 6 "$(q pokoin_marketplace "
select count(distinct a.attname) from pg_attribute a join pg_class c on c.oid = a.attrelid
 join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname = 'marketplace_list_snapshots'
   and a.attname in ('c1v2', 'br_json', 'br_c1', 'br_c1v2', 'dcb_c1v2', 'dcb_dict')")"
check '122 made its table and its view' 'table|view' "$(q pokoin_marketplace "
select string_agg(case relkind when 'r' then 'table' when 'v' then 'view' end, '|' order by relname)
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname in ('cardtrader_blueprint_listing_cache',
                                              'cheapest_homepage_cache_blueprint')")"
check '123 made the satellite schema where its block ran' '1|1|3' "$(q pokoin_magic "
select (select count(*) from pg_namespace where nspname = 'marketplace_magic') || '|' ||
       (select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'marketplace_magic' and c.relkind = 'r') || '|' ||
       (select count(*) from pg_index i join pg_class c on c.oid = i.indrelid
         join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'marketplace_magic')")"
check '123 made nothing in a database with no block for it' 0 "$(q pokoin_marketplace "
select count(*) from pg_namespace where nspname like 'marketplace%'")"

# The round-trip baseline is taken here and not before 120 to 123: those four reverts keep their
# objects on purpose, so the inventory they produced is part of the state the role reverts return to.
say 'the state the role reverts must return'
for db in "${games[@]}"; do
    snapshot "$db" "$run/before.$db.txt"
done
if diff -q "$run/plain.pokoin_marketplace.txt" "$run/before.pokoin_marketplace.txt" >/dev/null; then
    bad '120 to 123 changed nothing in the snapshot, so this baseline proves nothing'
else
    ok '120 to 123 added their objects to the baseline, which is what their reverts keep'
fi

say 'applying 124'
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql/124_least_privilege_roles.sql" >/dev/null
done
ok '124 applied in every database in scope'
check 'the four roles exist and none is superuser' 4 "$(q pokoin_marketplace "
select count(*) from pg_roles where rolname in
  ('pokoin_api_read', 'pokoin_api_write', 'pokoin_jobs', 'pokoin_migrator') and not rolsuper")"
check 'the connection limits are the ones 124 set' '100|120|50|3' "$(q pokoin_marketplace "
select (select rolconnlimit from pg_roles where rolname = 'pokoin_api_read') || '|' ||
       (select rolconnlimit from pg_roles where rolname = 'pokoin_api_write') || '|' ||
       (select rolconnlimit from pg_roles where rolname = 'pokoin_jobs') || '|' ||
       (select rolconnlimit from pg_roles where rolname = 'pokoin_migrator')")"
check 'a read session is forced read-only' 1 "$(q pokoin_marketplace "
select count(*) from pg_db_role_setting s join pg_roles r on r.oid = s.setrole
 where r.rolname = 'pokoin_api_read'")"
check 'PUBLIC cannot connect to the database any more' f "$(q pokoin_marketplace "
select has_database_privilege('public', current_database(), 'CONNECT')")"
check 'PUBLIC cannot execute a SECURITY DEFINER function any more' f "$(q pokoin_marketplace "
select has_function_privilege('public', 'public.probe_definer()', 'EXECUTE')")"
check 'PUBLIC keeps an invoker function' t "$(q pokoin_marketplace "
select has_function_privilege('public', 'public.probe_invoker()', 'EXECUTE')")"
check 'pokoin_jobs kept execute on the definer function' t "$(q pokoin_marketplace "
select has_function_privilege('pokoin_jobs', 'public.probe_definer()', 'EXECUTE')")"
check 'pokoin_api_write cannot write a table outside its list' f "$(q pokoin_marketplace "
select has_table_privilege('pokoin_api_write', 'public.marketplace_card_ocr', 'INSERT')")"
if [ "$(q pokoin_marketplace 'select count(*) > 0 from pg_default_acl')" = t ]; then
    ok '124 wrote ALTER DEFAULT PRIVILEGES entries'
else
    bad '124 wrote no default privileges at all'
fi

say 'applying 125'
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql/125_migrator_ownership.sql" >/dev/null
done
ok '125 applied: the schema belongs to pokoin_migrator'
check 'a public table is owned by pokoin_migrator now' pokoin_migrator "$(q pokoin_marketplace "
select pg_get_userbyid(relowner) from pg_class where oid = 'public.marketplace_cards'::regclass")"
check 'the database itself is owned by pokoin_migrator now' pokoin_migrator "$(q pokoin_marketplace "
select pg_get_userbyid(datdba) from pg_database where datname = current_database()")"

say 'applying 154'
run_sql pokoin_marketplace "$repo/scripts/sql/154_newset_writer_role.sql" >/dev/null
ok '154 applied on pokoin_marketplace'
# The two catalog columns the checks below read are the ones people get wrong: a boolean concatenated
# into a string is true/false, not t/f, and pg_roles.rolpassword is always the mask '********', so only
# pg_authid (readable by the container superuser, not by the migrator that runs 154) shows that no
# password has been set yet.
check 'the nightly role is not superuser and may open two connections' 'f|2' "$(q pokoin_marketplace "
select (case when rolsuper then 't' else 'f' end) || '|' || rolconnlimit
  from pg_roles where rolname = 'pokoin_newset_writer'")"
check 'the nightly role has no password yet' t "$(q pokoin_marketplace "
select rolpassword is null from pg_authid where rolname = 'pokoin_newset_writer'")"
check 'it may read the candidates table' t "$(q pokoin_marketplace "
select has_table_privilege('pokoin_newset_writer', 'public.marketplace_search_candidates', 'SELECT')")"
check 'it may insert an artist row' t "$(q pokoin_marketplace "
select has_table_privilege('pokoin_newset_writer', 'public.marketplace_blueprint_artists', 'INSERT')")"
check 'it may insert and update an ocr row' t "$(q pokoin_marketplace "
select has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_ocr', 'INSERT') and
       has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_ocr', 'UPDATE')")"
check 'it may insert, update and delete a pipeline note' t "$(q pokoin_marketplace "
select has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_pipeline_notes', 'INSERT') and
       has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_pipeline_notes', 'UPDATE') and
       has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_pipeline_notes', 'DELETE')")"
check 'it may delete nothing' f "$(q pokoin_marketplace "
select has_table_privilege('pokoin_newset_writer', 'public.marketplace_card_ocr', 'DELETE') or
       has_table_privilege('pokoin_newset_writer', 'public.marketplace_blueprint_artists', 'DELETE') or
       has_table_privilege('pokoin_newset_writer', 'public.marketplace_search_candidates', 'DELETE')")"
check 'it may write no other table' f "$(q pokoin_marketplace "
select coalesce(bool_or(has_table_privilege('pokoin_newset_writer', c.oid, 'INSERT')), false)
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relkind in ('r', 'p')
   and c.relname not in ('marketplace_card_ocr', 'marketplace_blueprint_artists',
                         'marketplace_card_pipeline_notes')")"
check 'it may not create temporary tables' f "$(q pokoin_marketplace "
select has_database_privilege('pokoin_newset_writer', current_database(), 'TEMPORARY')")"
check 'it may not connect to a game database' f "$(q pokoin_magic "
select has_database_privilege('pokoin_newset_writer', current_database(), 'CONNECT')")"
# PostgreSQL checks EXECUTE on a trigger function when the trigger is created, never when it fires, and
# both artists triggers are SECURITY DEFINER: 154 grants nothing for them and their writes still
# happen, which the next section shows by running one.
check 'it holds no execute on the two trigger functions' 0 "$(q pokoin_marketplace "
select count(*) from (values ('public.marketplace_blueprint_artists_copy_same_art()'),
                             ('public.marketplace_candidates_sync_artist()')) v(sig)
 where has_function_privilege('pokoin_newset_writer', v.sig, 'EXECUTE')")"
# 124 took PUBLIC's EXECUTE on every SECURITY DEFINER function away, so this grant is the whole right
# the nightly has on the counts refresh; the fixture's body writes as its owner, so it needs no table.
check 'it may execute the artists counts refresh, by that grant alone' 't|1' "$(q pokoin_marketplace "
select (case when has_function_privilege('pokoin_newset_writer',
                                         'public.refresh_marketplace_artist_card_counts()',
                                         'EXECUTE') then 't' else 'f' end) || '|' ||
       (select count(*)::text from pg_proc p cross join aclexplode(p.proacl) x
         where p.oid = 'public.refresh_marketplace_artist_card_counts()'::regprocedure
           and x.grantee = 'pokoin_newset_writer'::regrole)")"
check 'it owns nothing' 0 "$(q pokoin_marketplace "
select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and pg_get_userbyid(c.relowner) = 'pokoin_newset_writer'")"

say 'what the nightly role can actually do'
# Four rows: the two candidates of the artists rows plus the same artwork pair of blueprint 12.
check 'it reads a third table' 4 "$(q pokoin_marketplace "
set role pokoin_newset_writer;
select count(*) from public.marketplace_search_candidates")"
check 'it inserts an artist row and both triggers fire' '22|Kouki Saitou' "$(q pokoin_marketplace "
set role pokoin_newset_writer;
insert into public.marketplace_blueprint_artists (blueprint_id, artist, illustrator, source)
values (11, 'Kouki Saitou', 'Kouki Saitou', 'ocr');
select card_id || '|' || artist from public.marketplace_search_candidates where card_id = 22")"
check 'it inserts and updates an ocr row' 3 "$(q pokoin_marketplace "
set role pokoin_newset_writer;
insert into public.marketplace_card_ocr (card_id, leftover_id, name, engine)
values ('c11', 11, 'base card', 'pp-ocrv5');
update public.marketplace_card_ocr set line_count = 3 where card_id = 'c11';
select line_count from public.marketplace_card_ocr where card_id = 'c11'")"
# notes.rs: a card that is not ready gets a note, the note is refreshed when the reason changes and the
# row is deleted once the condition is gone. This is the only table 154 gives a delete on.
check 'it records, refreshes and removes a pipeline note' '1|no_picture/no scan' "$(q pokoin_marketplace "
set role pokoin_newset_writer;
insert into public.marketplace_card_pipeline_notes (blueprint_id, facet, reason)
values (11, 'ocr', 'no_ocr'), (12, 'artist', 'unknown_name');
update public.marketplace_card_pipeline_notes
   set reason = 'no_picture', detail = 'no scan'
 where blueprint_id = 11 and facet = 'ocr';
delete from public.marketplace_card_pipeline_notes where blueprint_id = 12 and facet = 'artist';
select count(*) || '|' ||
       (select reason || '/' || detail from public.marketplace_card_pipeline_notes
         where blueprint_id = 11)
  from public.marketplace_card_pipeline_notes")"
expect_denied 'it cannot delete an ocr row' pokoin_marketplace "
set role pokoin_newset_writer;
delete from public.marketplace_card_ocr where card_id = 'c11';"
expect_denied 'it cannot delete an artist row' pokoin_marketplace "
set role pokoin_newset_writer;
delete from public.marketplace_blueprint_artists where blueprint_id = 11;"
expect_denied 'it cannot insert into any other table' pokoin_marketplace "
set role pokoin_newset_writer;
insert into public.marketplace_cards (card_id, name) values ('nope', 'nope');"
expect_denied 'it cannot run DDL' pokoin_marketplace "
set role pokoin_newset_writer;
create table public.nightly_may_not_do_this (x int);"
expect_denied 'it cannot truncate' pokoin_marketplace "
set role pokoin_newset_writer;
truncate public.marketplace_card_ocr;"

# Firing a trigger needs EXECUTE on its function only when the trigger is created, never when it fires,
# and 154 grants nothing for the two artists triggers. An insert by the nightly role still runs both of
# them, and both of their writes land: 24 is the candidate of blueprint 12 (073's denormalisation) and
# 26 is the sibling printing of its version, which only exists as an artists row because 068's copy
# inserted it. Neither table is one this role may write.
check 'the artists insert fires both triggers without any execute grant' \
    'Someone Else|Someone Else|same_artwork' "$(q pokoin_marketplace "
set role pokoin_newset_writer;
insert into public.marketplace_blueprint_artists (blueprint_id, artist, illustrator, source)
values (12, 'Someone Else', 'Someone Else', 'ocr') on conflict (blueprint_id) do nothing;
select (select artist from public.marketplace_search_candidates where card_id = 24) || '|' ||
       (select artist from public.marketplace_search_candidates where card_id = 26) || '|' ||
       (select source from public.marketplace_blueprint_artists where blueprint_id = 13)")"
expect_denied 'it cannot update an artist row itself, which is why a definer write needs no table right' \
    pokoin_marketplace "
set role pokoin_newset_writer;
update public.marketplace_blueprint_artists set updated_at = now() where blueprint_id = 11;"
# The one function 154 grants. The call runs in its own statement, and the row it stamps is one the
# caller cannot write: the function's own rights, not the role's, are what makes the write happen.
check 'the counts refresh runs as its owner and stamps what the role cannot write' t "$(q pokoin_marketplace "
set role pokoin_newset_writer;
do \$\$ begin perform public.refresh_marketplace_artist_card_counts(); end \$\$;
select exists (select 1 from public.marketplace_blueprint_artists
                where blueprint_id = 11 and updated_at = '2000-01-01T00:00:00Z')")"

# 154 claims to be idempotent, and stage C re-runs it after every new table, so the second application
# must leave the privileges exactly where the first one did.
snapshot pokoin_marketplace "$run/idem1.txt"
out=$(run_sql pokoin_marketplace "$repo/scripts/sql/154_newset_writer_role.sql")
if printf '%s\n' "$out" | grep -q 'created role pokoin_newset_writer'; then
    bad 're-applying 154 created the role a second time'
else
    ok 're-applying 154 only re-asserted its attributes and grants'
fi
snapshot pokoin_marketplace "$run/idem2.txt"
if diff -u "$run/idem1.txt" "$run/idem2.txt" >"$run/diff-idem.txt" 2>&1; then
    ok 'applying 154 twice changes nothing in the privilege snapshot'
else
    bad 'applying 154 twice changed the privilege snapshot; the diff follows'
    sed 's/^/     /' "$run/diff-idem.txt" >&2
fi

# The other half of that decision: a counts refresh that runs as its invoker would write as the nightly
# role, and the DML rights that needs are not rights 154 may hand out. So it warns and grants nothing.
# The grant is taken back first because an earlier run of 154 already put it there.
cat >"$run/refresh-invoker.sql" <<'SQL'
revoke execute on function public.refresh_marketplace_artist_card_counts() from pokoin_newset_writer;
create or replace function public.refresh_marketplace_artist_card_counts() returns text
language plpgsql security invoker set search_path = public
as $fn$ begin return 'stamped'; end; $fn$;
SQL
run_sql pokoin_marketplace "$run/refresh-invoker.sql" >/dev/null
out=$(run_sql pokoin_marketplace "$repo/scripts/sql/154_newset_writer_role.sql")
if printf '%s\n' "$out" | grep -qi 'SECURITY INVOKER'; then
    ok '154 warns about an invoker counts refresh instead of granting it'
else
    bad "154 said nothing about the invoker counts refresh: $out"
fi
# The ACL, not has_function_privilege: an invoker function keeps PUBLIC's EXECUTE, which every role
# inherits, so only the explicit grant line can show that 154 granted nothing.
check 'and it left the invoker refresh ungranted' 0 "$(q pokoin_marketplace "
select count(*) from pg_proc p cross join aclexplode(p.proacl) x
 where p.oid = 'public.refresh_marketplace_artist_card_counts()'::regprocedure
   and x.grantee = 'pokoin_newset_writer'::regrole")"
# Back to the live shape, and 154 over it once more, so the revert round trip below starts from the
# state stage C ends in.
cat >"$run/refresh-definer.sql" <<'SQL'
create or replace function public.refresh_marketplace_artist_card_counts() returns text
language plpgsql security definer set search_path = public
as $fn$
begin
    update public.marketplace_blueprint_artists
       set updated_at = '2000-01-01T00:00:00Z'
     where blueprint_id = 11;
    return 'stamped';
end;
$fn$;
SQL
run_sql pokoin_marketplace "$run/refresh-definer.sql" >/dev/null
run_sql pokoin_marketplace "$repo/scripts/sql/154_newset_writer_role.sql" >/dev/null
check 'with the definer body 154 grants the counts refresh again' t "$(q pokoin_marketplace "
select has_function_privilege('pokoin_newset_writer',
                              'public.refresh_marketplace_artist_card_counts()', 'EXECUTE')")"

# ---- revert --------------------------------------------------------------------------------------------

say 'reverting 154 and 125'
run_sql pokoin_marketplace "$repo/scripts/sql-reverts/154_newset_writer_role.revert.sql" >/dev/null
check 'the nightly role is gone' 0 "$(q pokoin_marketplace "
select count(*) from pg_roles where rolname = 'pokoin_newset_writer'")"
# And so is its one function grant: the revert revokes it explicitly, then `drop owned by` clears the
# tables, the database and anything a later stage gave the role.
check 'the counts refresh carries no grant to the nightly role any more' 0 "$(q pokoin_marketplace "
select count(*) from pg_proc p cross join aclexplode(p.proacl) x
 where p.oid = 'public.refresh_marketplace_artist_card_counts()'::regprocedure
   and pg_get_userbyid(x.grantee) = 'pokoin_newset_writer'")"
check 'no privilege anywhere still names it' 0 "$(q pokoin_marketplace "
select (select count(*) from pg_database d cross join aclexplode(d.datacl) x
         where d.datname = current_database()
           and pg_get_userbyid(x.grantee) = 'pokoin_newset_writer') +
       (select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
         cross join aclexplode(c.relacl) x
         where (n.nspname = 'public' or n.nspname like 'marketplace%')
           and pg_get_userbyid(x.grantee) = 'pokoin_newset_writer') +
       (select count(*) from pg_proc p join pg_namespace n on n.oid = p.pronamespace
         cross join aclexplode(p.proacl) x
         where (n.nspname = 'public' or n.nspname like 'marketplace%')
           and pg_get_userbyid(x.grantee) = 'pokoin_newset_writer')")"
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql-reverts/125_migrator_ownership.revert.sql" >/dev/null
done
ok 'revert 125 applied in every database in scope'
check 'the public table is the superuser'\''s again' pokoin_marketplace "$(q pokoin_marketplace "
select pg_get_userbyid(relowner) from pg_class where oid = 'public.marketplace_cards'::regclass")"
check 'so is the database' pokoin_marketplace "$(q pokoin_marketplace "
select pg_get_userbyid(datdba) from pg_database where datname = current_database()")"
check 'nothing is left owned by pokoin_migrator' 0 "$(q pokoin_marketplace "
select (select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where (n.nspname = 'public' or n.nspname like 'marketplace%')
           and pg_get_userbyid(c.relowner) = 'pokoin_migrator') +
       (select count(*) from pg_proc p join pg_namespace n on n.oid = p.pronamespace
         where (n.nspname = 'public' or n.nspname like 'marketplace%')
           and pg_get_userbyid(p.proowner) = 'pokoin_migrator') +
       (select count(*) from pg_namespace
         where (nspname = 'public' or nspname like 'marketplace%')
           and pg_get_userbyid(nspowner) = 'pokoin_migrator') +
       (select count(*) from pg_database where pg_get_userbyid(datdba) = 'pokoin_migrator')")"

say 'reverting 124, database by database'
for db in "${games[@]}"; do
    out=$(run_sql "$db" "$repo/scripts/sql-reverts/124_least_privilege_roles.revert.sql")
    if printf '%s\n' "$out" | grep -q 'public execute restored'; then
        ok "revert 124 ran in $db"
    else
        bad "revert 124 in $db reported nothing about the function ACLs: $out"
    fi
done
check 'PUBLIC can connect again' t "$(q pokoin_marketplace "
select has_database_privilege('public', current_database(), 'CONNECT')")"
check 'PUBLIC can execute a SECURITY DEFINER function again' t "$(q pokoin_marketplace "
select has_function_privilege('public', 'public.probe_definer()', 'EXECUTE')")"
check 'PUBLIC can use temporary tables again' t "$(q pokoin_marketplace "
select has_database_privilege('public', current_database(), 'TEMPORARY')")"
check 'the default privileges of 124 are gone' 0 "$(q pokoin_marketplace "
select count(*) from pg_default_acl d join pg_namespace n on n.oid = d.defaclnamespace
 where coalesce(array_to_string(d.defaclacl, ','), '') <> ''")"
check 'the roles are still there until the cluster-wide pass' 4 "$(q pokoin_marketplace "
select count(*) from pg_roles where rolname in
  ('pokoin_api_read', 'pokoin_api_write', 'pokoin_jobs', 'pokoin_migrator')")"

say 'dropping the roles: once, cluster-wide, after every database was cleaned'
run_sql postgres "$repo/scripts/sql-reverts/124_least_privilege_roles.revert.sql" drop_roles=1 >/dev/null
check 'no Pokoin role is left but the superuser' 1 "$(q postgres "
select count(*) from pg_roles where rolname like 'pokoin%'")"

# 124 ends with `alter role pokoin_api_read set default_transaction_read_only = on`, and whether
# `drop owned by` or `drop role` unwinds that setting is a PostgreSQL detail. After the drop no
# setting may name a role that no longer exists, and that is the failure worth catching here.
check 'no session setting is left for a role that is gone' 0 "$(q pokoin_marketplace "
select count(*) from pg_db_role_setting s
 where not exists (select 1 from pg_roles r where r.oid = s.setrole)")"

say 'the databases out of scope were skipped, not changed'
out=$(run_sql pokoin_scan_language "$repo/scripts/sql/124_least_privilege_roles.sql")
if printf '%s\n' "$out" | grep -q 'skipped'; then
    ok '124 skips pokoin_scan_language'
else
    bad "124 did not skip pokoin_scan_language: $out"
fi
out=$(run_sql pokoin_scan_language "$repo/scripts/sql/154_newset_writer_role.sql")
if printf '%s\n' "$out" | grep -q 'skipped'; then
    ok '154 skips pokoin_scan_language'
else
    bad "154 did not skip pokoin_scan_language: $out"
fi
check 'and neither created a role there' 0 "$(q pokoin_scan_language "
select count(*) from pg_roles where rolname like 'pokoin%' and rolname <> 'pokoin_marketplace'")"

say 'reverting 120 to 123, which are documented no-ops'
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql-reverts/121_list_snapshot_formats.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/122_cardtrader_listing_cache.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/123_satellite_ingest_schemas.revert.sql" >/dev/null
done
run_sql pokoin_marketplace "$repo/scripts/sql-reverts/120_admin_debug_tables.revert.sql" >/dev/null
check '120'\''s five tables are still there' 5 "$(q pokoin_marketplace "
select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname in
   ('marketplace_blueprint_classification_overrides', 'marketplace_artist_debug_skips',
    'marketplace_cm_scrape_observations', 'marketplace_cm_refinement_log',
    'marketplace_cm_verified_links') and c.relkind = 'r'")"
check '121'\''s six columns are still there' 6 "$(q pokoin_marketplace "
select count(distinct a.attname) from pg_attribute a join pg_class c on c.oid = a.attrelid
 join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname = 'marketplace_list_snapshots'
   and a.attname in ('c1v2', 'br_json', 'br_c1', 'br_c1v2', 'dcb_c1v2', 'dcb_dict')")"
check '122'\''s table and view are still there' 2 "$(q pokoin_marketplace "
select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where n.nspname = 'public' and c.relname in ('cardtrader_blueprint_listing_cache',
                                             'cheapest_homepage_cache_blueprint')")"
check '123'\''s satellite schema, its table and its three indexes are still there' '1|1|3' "$(q pokoin_magic "
select (select count(*) from pg_namespace where nspname = 'marketplace_magic') || '|' ||
       (select count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'marketplace_magic' and c.relkind = 'r') || '|' ||
       (select count(*) from pg_index i join pg_class c on c.oid = i.indrelid
         join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'marketplace_magic')")"

say 'the privilege state is the one taken before the migrations'
for db in "${games[@]}"; do
    snapshot "$db" "$run/after.$db.txt"
    if diff -u "$run/before.$db.txt" "$run/after.$db.txt" >"$run/diff.$db.txt" 2>&1; then
        ok "$db: owners, PUBLIC privileges, function ACLs and default privileges match the before state"
    else
        bad "$db: the state differs from before; the diff follows"
        sed 's/^/     /' "$run/diff.$db.txt" >&2
    fi
done

say 'every revert runs a second time without failing or changing anything'
run_sql pokoin_marketplace "$repo/scripts/sql-reverts/154_newset_writer_role.revert.sql" >/dev/null
run_sql pokoin_marketplace "$repo/scripts/sql-reverts/120_admin_debug_tables.revert.sql" >/dev/null
for db in "${games[@]}"; do
    run_sql "$db" "$repo/scripts/sql-reverts/121_list_snapshot_formats.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/122_cardtrader_listing_cache.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/123_satellite_ingest_schemas.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/124_least_privilege_roles.revert.sql" >/dev/null
    run_sql "$db" "$repo/scripts/sql-reverts/125_migrator_ownership.revert.sql" >/dev/null
done
run_sql postgres "$repo/scripts/sql-reverts/124_least_privilege_roles.revert.sql" drop_roles=1 >/dev/null
for db in "${games[@]}"; do
    snapshot "$db" "$run/again.$db.txt"
    if diff -u "$run/after.$db.txt" "$run/again.$db.txt" >"$run/diff2.$db.txt" 2>&1; then
        ok "$db: the second run changed nothing"
    else
        bad "$db: the second run of a revert changed the state"
        sed 's/^/     /' "$run/diff2.$db.txt" >&2
    fi
done
ok 'all eight reverts ran twice'

printf '\n== %s checks passed, %s failed\n' "$pass" "$fail"
if [ "$fail" -ne 0 ]; then
    exit 1
fi
printf 'PASS migrations 120-125 and 154 round-trip against a scratch Postgres 17\n'
