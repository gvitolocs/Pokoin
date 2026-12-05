-- scripts/sql-reverts/154_newset_writer_role.revert.sql
-- reverts: scripts/sql/154_newset_writer_role.sql
-- db: writer
-- destructive: removes the role pokoin_newset_writer and every grant 154 made it. It drops no
--   table, no column and no row: the role owns nothing and is granted nothing, so what disappears is
--   the login, and the nightly goes back to the URL it used before.

-- Takes the nightly's login away again. Run it to move `pokoin-newset` back onto
-- MARKETPLACE_WRITER_DATABASE_URL as pokoin_marketplace — before changing that env file, not after:
-- once the role is gone its URL fails to authenticate and the nightly reports a connection error
-- instead of doing its work. 154 granted rights only, never ownership, so `reassign owned by` has
-- nothing to move; it is there because PostgreSQL's own role-removal recipe requires it before
-- `drop owned by`, and because a later stage may well have given the role something to own.
--
-- 154 changed no ALTER DEFAULT PRIVILEGES entry and revoked nothing from PUBLIC, so there is nothing
-- to restore beyond the role's own grants, which `drop owned by` unwinds — including the database
-- CONNECT it set on the shared object. The one function grant 154 made (EXECUTE on
-- refresh_marketplace_artist_card_counts) is taken back explicitly below as well, so the function ACL
-- does not depend on `drop owned by` having done that part of the cleanup.
--
-- Run it on the nezopt writer database pokoin_marketplace, as pokoin_marketplace. Any other database
-- prints the skip line and changes nothing. Idempotent and safe to run twice: every step checks
-- whether the role is still there, and the last query reports it.
--
--   docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d pokoin_marketplace \
--     -v ON_ERROR_STOP=1 < scripts/sql-reverts/154_newset_writer_role.revert.sql

\set ON_ERROR_STOP on
set lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

select current_database() = 'pokoin_marketplace' as in_scope \gset
\if :in_scope

do $$ begin
  if not exists (select 1 from pg_roles where rolname = 'pokoin_newset_writer') then
    raise notice 'pokoin_newset_writer does not exist: 154 never ran here, or it is already reverted';
  else
    raise notice 'reassigning and dropping the grants of pokoin_newset_writer in %', current_database();
  end if;
end $$;

select exists (select 1 from pg_roles where rolname = 'pokoin_newset_writer') as have_role,
       to_regprocedure('public.refresh_marketplace_artist_card_counts()') is not null as have_refresh
\gset
\if :have_role
-- The counts refresh is the one function 154 granted. Taking it back explicitly is a no-op when the
-- grant is not there, and the line is skipped entirely when the function is not in this database.
\if :have_refresh
revoke execute on function public.refresh_marketplace_artist_card_counts() from pokoin_newset_writer;
\endif
-- Top-level, as in 124's revert: these are the two statements of the PostgreSQL recipe for removing
-- a role, in that order, run in the database the role was granted in.
reassign owned by pokoin_newset_writer to pokoin_marketplace;
drop owned by pokoin_newset_writer;
-- The role itself is cluster-wide, and 154 created it for this database only, so one run does it all.
drop role if exists pokoin_newset_writer;
\else
\echo pokoin_newset_writer is already gone
\endif

\else
\echo skipped: :DBNAME is not pokoin_marketplace
\endif

-- What is left. Expect one row, `gone`, and 154 re-applies the whole thing at any time.
select case when exists (select 1 from pg_roles where rolname = 'pokoin_newset_writer')
            then 'STILL PRESENT' else 'gone' end as pokoin_newset_writer;
