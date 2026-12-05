-- scripts/sql-reverts/125_migrator_ownership.revert.sql
-- reverts: scripts/sql/125_migrator_ownership.sql
-- db: every-game
-- destructive: nothing is dropped and no privilege changes; every application object in this
--   database, and the database itself, goes back from pokoin_migrator to pokoin_marketplace, which
--   is the owner production used before 125 and the login every client used before 124.

-- Hands the objects 125 moved back to the superuser. This is exactly the rollback 125 documents for
-- itself — the same file with the two roles swapped:
--
--   ... -v from_role=pokoin_migrator -v to_role=pokoin_marketplace < scripts/sql/125_migrator_ownership.sql
--
-- — written out as a revert so the undo does not depend on reading a variable pair in a migration
-- header, and extended to report what is left. `reassign owned by pokoin_migrator to
-- pokoin_marketplace` does it in one statement per database: per the PostgreSQL docs it moves "all
-- the objects within the current database, and of all shared objects (databases, tablespaces)", so
-- the `alter database … owner` hop back is included and nothing has to be walked object by object.
--
-- Run it once per database in scope (pokoin_marketplace and every pokoin_<game>), as
-- pokoin_marketplace, BEFORE scripts/sql-reverts/124_least_privilege_roles.revert.sql: revert 124
-- drops the roles, and `reassign owned by` needs pokoin_migrator to exist. It is idempotent: the
-- second run finds nothing owned by pokoin_migrator, reports the zero count and changes nothing.
-- Extension members (pg_trgm, unaccent, pgcrypto, citext) and sequences owned by a column were left
-- with the superuser by 125 and are not touched here either.
--
-- Like 125, each statement is its own transaction, because `ALTER … OWNER` takes an ACCESS EXCLUSIVE
-- lock and the Pi standby replays it: lock_timeout makes a statement that would queue behind a long
-- query fail instead of stalling readers, and a rerun continues where it stopped.

\set ON_ERROR_STOP on
set lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

select current_database() like 'pokoin\_%' and current_database() <> 'pokoin_scan_language' as in_scope \gset
\if :in_scope

select exists (select 1 from pg_roles where rolname = 'pokoin_migrator') as have_migrator \gset
\if :have_migrator
reassign owned by pokoin_migrator to pokoin_marketplace;
\else
\echo pokoin_migrator does not exist: 125 never ran here, or revert 124 already dropped the role
\endif

\else
\echo skipped: :DBNAME is not a Pokoin catalog database
\endif

-- What is left. Expect a row of zeros: this database holds no pokoin_migrator object anymore and the
-- database itself is owned by the superuser. In another database the count is that database's own,
-- which is why the file runs once per database.
select 'table, view, materialized view, sequence, foreign table' as kind, count(*) as still_owned_by_pokoin_migrator
  from pg_class c join pg_namespace n on n.oid = c.relnamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace\_%')
   and pg_get_userbyid(c.relowner) = 'pokoin_migrator'
union all
select 'schema', count(*)
  from pg_namespace
 where (nspname = 'public' or nspname like 'marketplace\_%')
   and pg_get_userbyid(nspowner) = 'pokoin_migrator'
union all
select 'function, procedure, aggregate', count(*)
  from pg_proc p join pg_namespace n on n.oid = p.pronamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace\_%')
   and pg_get_userbyid(p.proowner) = 'pokoin_migrator'
union all
select 'type, domain', count(*)
  from pg_type t join pg_namespace n on n.oid = t.typnamespace
 where (n.nspname = 'public' or n.nspname like 'marketplace\_%')
   and pg_get_userbyid(t.typowner) = 'pokoin_migrator'
   and t.typtype in ('e', 'd', 'r', 'c')
   and (t.typrelid = 0 or (select relkind from pg_class where oid = t.typrelid) = 'c')
union all
select 'database (shared, this cluster)', count(*)
  from pg_database where pg_get_userbyid(datdba) = 'pokoin_migrator';
