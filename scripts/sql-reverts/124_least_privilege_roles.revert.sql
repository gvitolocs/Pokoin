-- scripts/sql-reverts/124_least_privilege_roles.revert.sql
-- reverts: scripts/sql/124_least_privilege_roles.sql
-- db: every-game
-- destructive: removes the four roles 124 created (pokoin_api_read, pokoin_api_write, pokoin_jobs,
--   pokoin_migrator) and every grant it made, and gives PUBLIC back its connect, temp and SECURITY
--   DEFINER EXECUTE. It drops no table, no column and no row: the objects stay, owned by
--   pokoin_marketplace, which is the login every client used before 124.

-- Puts the cluster back the way it was before migration 124: the four roles gone, every database
-- connectable by PUBLIC again, and the superuser `pokoin_marketplace` the only application login.
-- Read docs/SECURITY_HARDENING.md ("Least-privilege roles", Rollback) first: a client still pointing
-- at one of these roles fails to authenticate from the moment the role is gone, so move every client
-- back to `pokoin_marketplace` before running it. It does not undo 120-123, which adopted schema
-- production already had (their reverts say so), and it does not undo 125 — run
-- scripts/sql-reverts/125_migrator_ownership.revert.sql first, which hands the objects back to the
-- superuser while pokoin_migrator still exists to be asked.
--
-- Roles are cluster-wide but their grants and default privileges are per database, so this runs
-- twice: once per database in $DBS, then once more against `postgres` with `-v drop_roles=1` to
-- remove the roles themselves (docs/SECURITY_HARDENING.md, "Rollout", for the $DBS loop):
--
--   for db in $DBS; do
--     docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d "$db" \
--       -v ON_ERROR_STOP=1 < scripts/sql-reverts/124_least_privilege_roles.revert.sql
--   done
--   docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d postgres \
--     -v ON_ERROR_STOP=1 -v drop_roles=1 < scripts/sql-reverts/124_least_privilege_roles.revert.sql
--
-- Idempotent: each block is guarded by the role or the entry still being there, so the second run of
-- either pass reports "already gone" and changes nothing. `reassign owned by` and `drop owned by`
-- stay top-level statements, as in scripts/sql/rollback-124-125-least-privilege.sql.

\set ON_ERROR_STOP on
set lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

select current_database() like 'pokoin\_%' and current_database() <> 'pokoin_scan_language' as in_scope \gset
\if :in_scope

-- 1. Objects back to the superuser, and every privilege 124 granted in this database removed.
--    REASSIGN first: DROP OWNED on its own would DROP what the role owns, and after 125 that is the
--    whole schema. Then DROP OWNED revokes the grants — including the database-level connect/temp/
--    create ones, since it also unwinds privileges on shared objects — and the role's own default
--    privileges, which REASSIGN does not touch.

select exists (select 1 from pg_roles where rolname = 'pokoin_api_read') as have_api_read \gset
\if :have_api_read
reassign owned by pokoin_api_read to pokoin_marketplace;
drop owned by pokoin_api_read;
\else
\echo pokoin_api_read is already gone
\endif

select exists (select 1 from pg_roles where rolname = 'pokoin_api_write') as have_api_write \gset
\if :have_api_write
reassign owned by pokoin_api_write to pokoin_marketplace;
drop owned by pokoin_api_write;
\else
\echo pokoin_api_write is already gone
\endif

select exists (select 1 from pg_roles where rolname = 'pokoin_jobs') as have_jobs \gset
\if :have_jobs
reassign owned by pokoin_jobs to pokoin_marketplace;
drop owned by pokoin_jobs;
\else
\echo pokoin_jobs is already gone
\endif

-- pokoin_migrator is the owner 125 moved everything to, so this pair is also the undo of 125 for
-- this database: REASSIGN returns every application object, and the database itself, to the
-- superuser before DROP OWNED strips migrator's schema create and default privileges.
select exists (select 1 from pg_roles where rolname = 'pokoin_migrator') as have_migrator \gset
\if :have_migrator
reassign owned by pokoin_migrator to pokoin_marketplace;
drop owned by pokoin_migrator;
\else
\echo pokoin_migrator is already gone
\endif

-- 2. PUBLIC's rights on the database, which 124 revoked.
do $$ begin
  execute format('grant connect, temporary on database %I to public', current_database());
  raise notice 'public can connect to and use temp in % again', current_database();
end $$;

-- 3. The default privileges 124 wrote. The entries whose FOR ROLE was pokoin_migrator were removed
--    by step 1's DROP OWNED; the ones 124 wrote FOR ROLE pokoin_marketplace belong to the superuser
--    and survive it, so they are revoked here — `drop owned by pokoin_marketplace` would be the
--    other way and is never run: it would strip the superuser's own grants.
do $$
declare
  own text;
  s record;
begin
  foreach own in array array['pokoin_marketplace', 'pokoin_migrator'] loop
    if not exists (select 1 from pg_roles where rolname = own) then
      continue;
    end if;
    for s in select nspname from pg_namespace
              where nspname = 'public' or nspname like 'marketplace\_%' order by 1 loop
      begin
        execute format('alter default privileges for role %I in schema %I revoke all on tables from pokoin_api_read, pokoin_api_write, pokoin_jobs', own, s.nspname);
        execute format('alter default privileges for role %I in schema %I revoke all on sequences from pokoin_api_read, pokoin_api_write, pokoin_jobs', own, s.nspname);
        raise notice 'default privileges of % in schema %: the grants of 124 revoked', own, s.nspname;
      exception when insufficient_privilege or undefined_object then
        raise notice 'default privileges of % in schema % skipped: %', own, s.nspname, sqlerrm;
      end;
    end loop;
  end loop;
end $$;

-- 4. PUBLIC's EXECUTE back on every SECURITY DEFINER function 124 closed, on 124's own list (public
--    and marketplace_<game>, extension members excluded). Invoker functions were never touched.
do $$
declare
  f record;
  n int := 0;
begin
  for f in
    select p.oid::regprocedure as sig
      from pg_proc p join pg_namespace n on n.oid = p.pronamespace
     where p.prosecdef and (n.nspname = 'public' or n.nspname like 'marketplace\_%')
       and not exists (select 1 from pg_depend d
                        where d.classid = 'pg_proc'::regclass and d.objid = p.oid and d.deptype = 'e')
  loop
    execute format('grant execute on function %s to public', f.sig);
    n := n + 1;
  end loop;
  raise notice 'public execute restored on % SECURITY DEFINER function(s)', n;
end $$;

\else
\echo skipped: :DBNAME is not a Pokoin catalog database
\endif

-- 5. The roles themselves: cluster-wide, so once, after every database above has been done. A drop
--    here fails while the role still owns an object in a database this file did not visit — read
--    that error as "one more database to go", not as a broken revert.
\if :{?drop_roles}
drop role if exists pokoin_api_read;
drop role if exists pokoin_api_write;
drop role if exists pokoin_jobs;
drop role if exists pokoin_migrator;
\else
\echo note: roles are cluster-wide; run this file once more against postgres with -v drop_roles=1 to drop them
\endif

-- What is left. Expect a row naming no one: the only Pokoin roles after this revert are the
-- superuser and the streaming replicator.
select coalesce(string_agg(rolname, ', ' order by rolname), '(none)') as pokoin_roles_still_present
  from pg_roles
 where rolname like 'pokoin\_%'
   and rolname not in ('pokoin_marketplace', 'pokoin_replicator');
