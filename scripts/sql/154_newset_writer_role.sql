-- scripts/sql/154_newset_writer_role.sql
-- db: writer
-- phase: expand
--
-- The login `pokoin-newset nightly` uses (pokoin-rust/apps/newset,
-- docs/SECURITY_HARDENING.md "Least-privilege roles"). Until now the nightly read
-- MARKETPLACE_WRITER_DATABASE_URL, which is the superuser: one connection a night
-- that can drop any table in the catalog to fix a card whose artist is wrong. This
-- role is what that URL becomes, with exactly the rights the four subcommands use.
--
--   pokoin_newset_writer  2   one connection for the run, one spare for a human
--
-- Rights, read off what the binary does (the inventory is in the runbook):
--   connect to pokoin_marketplace, usage on schema public, SELECT on every table and
--     view in it — the work lists read blueprints, leftovers, candidates and sets.
--   INSERT, UPDATE on public.marketplace_card_ocr — the ocr step stores the credit
--     line it read off the scan (scripts/import-marketplace-card-ocr.py, 093).
--   INSERT on public.marketplace_blueprint_artists — the artists step, `on conflict
--     (blueprint_id) do nothing`.
--   EXECUTE on the two trigger functions of that table. Firing a trigger requires
--     EXECUTE on its function, and both are SECURITY DEFINER with
--     `set search_path = public` (068, 073), so the writes they make run as their
--     owner: this role gains no rights on marketplace_search_candidates or on the
--     blueprints, only the right to cause those two functions to run at insert.
--   Nothing else: no DELETE, no TRUNCATE, no TEMP, no DDL. Neither table draws a
--     sequence in a column default (093 and the artists schema have none); the file
--     checks the catalog anyway and grants usage if that is ever wrong.
--
-- Two things the nightly does are deliberately NOT covered, and are the lead's to
-- decide, not this file's to widen around:
--   public.marketplace_card_pipeline_notes (152) — notes.rs upserts and deletes rows
--     through this same connection, so the note-recording path needs insert, update
--     and delete on that one table, which is not in the rights above.
--   public.refresh_marketplace_artist_card_counts() — called by the artists step, not
--     defined in this repository, so whether it is SECURITY DEFINER is not knowable
--     here; 124 revoked PUBLIC EXECUTE on every definer function, and this function is
--     on no allow-list, so the call fails for this role until it is granted or the
--     step moves to pokoin_jobs.
-- The nightly's Python helpers (scripts/artwork-layout.py, scripts/fill-missing-artists-*)
-- are unaffected: they still shell into the container as pokoin_marketplace.
--
-- No password is set here, as in 124: pg_hba is scram-sha-256, so a role without one
-- cannot log in over the network until the lead sets it (runbook, rollout step 4) from
-- $HOME/.config/pokoin/newset-writer.env, mode 0600, on nezopt.
--
-- psql only (\if): run as pokoin_marketplace, once, on the nezopt writer database
-- pokoin_marketplace. Any other database prints the skip line and changes nothing.
-- Idempotent; rerun it after a new table or a new trigger on those two tables.
--
--   docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d pokoin_marketplace \
--     -v ON_ERROR_STOP=1 < scripts/sql/154_newset_writer_role.sql
--
-- Grants only take catalog locks; no table is rewritten or locked exclusively.

\set ON_ERROR_STOP on
select current_database() = 'pokoin_marketplace' as in_scope \gset
\if :in_scope

-- Cluster-wide: the first run creates the role, every later one only re-asserts the
-- attributes. No superuser, no createdb, no createrole, no replication, no bypassrls,
-- and no password (see the header).
do $$
begin
  if not exists (select 1 from pg_roles where rolname = 'pokoin_newset_writer') then
    execute 'create role pokoin_newset_writer login';
    raise notice 'created role pokoin_newset_writer (no password yet)';
  end if;
  execute 'alter role pokoin_newset_writer with login nosuperuser nocreatedb nocreaterole noreplication nobypassrls inherit connection limit 2';
end $$;

do $$
declare
  t text;
  s record;
  f record;
  seqs int := 0;
  fired int := 0;
begin
  execute format('grant connect on database %I to pokoin_newset_writer', current_database());
  grant usage on schema public to pokoin_newset_writer;
  grant select on all tables in schema public to pokoin_newset_writer;

  foreach t in array array['marketplace_card_ocr', 'marketplace_blueprint_artists'] loop
    if to_regclass(format('public.%I', t)) is null then
      raise notice 'public.% is not here, skipped', t;
      continue;
    end if;
    if t = 'marketplace_card_ocr' then
      grant insert, update on table public.marketplace_card_ocr to pokoin_newset_writer;
    else
      grant insert on table public.marketplace_blueprint_artists to pokoin_newset_writer;
    end if;
    raise notice 'public.%: select, and the write the nightly makes', t;
  end loop;

  -- Column defaults only: a generated always as identity or a serial on either table
  -- would need usage on its sequence, and neither has one today.
  for s in
    select distinct pg_get_serial_sequence(format('%I.%I', n.nspname, c.relname), a.attname) as seq
      from pg_class c
      join pg_namespace n on n.oid = c.relnamespace
      join pg_attrdef d on d.adrelid = c.oid
      join pg_attribute a on a.attrelid = c.oid and a.attnum = d.adnum
     where n.nspname = 'public'
       and c.relname in ('marketplace_card_ocr', 'marketplace_blueprint_artists')
       and not a.attisdropped
       and pg_get_expr(d.adbin, d.adrelid) like 'nextval%'
  loop
    if s.seq is not null then
      execute format('grant usage, select on sequence %s to pokoin_newset_writer', s.seq);
      raise notice 'a column default draws %, granted usage and select', s.seq;
      seqs := seqs + 1;
    end if;
  end loop;
  if seqs = 0 then
    raise notice 'no sequence behind a default of either table: nothing granted';
  end if;

  -- The two AFTER INSERT triggers of marketplace_blueprint_artists (068, 073). Both
  -- are SECURITY DEFINER, so this is the right to fire them, not a right to their
  -- tables. A function missing here only warns: it belongs to 068 or 073, and
  -- re-running this file after those migrations adds the grant.
  for f in
    select p.oid::regprocedure as sig
      from pg_proc p join pg_namespace n on n.oid = p.pronamespace
     where n.nspname = 'public'
       and p.proname in ('marketplace_blueprint_artists_copy_same_art',
                         'marketplace_candidates_sync_artist')
     order by 1
  loop
    execute format('grant execute on function %s to pokoin_newset_writer', f.sig);
    raise notice 'granted execute on % (a trigger function of marketplace_blueprint_artists)', f.sig;
    fired := fired + 1;
  end loop;
  if fired < 2 then
    raise notice 'only % of the two artists trigger functions are here: 068 or 073 has not run', fired;
  end if;
end $$;

-- What the role can reach, for the log. Expect: not superuser, limit 2, no password,
-- can connect, and the two tables of the writes above as what it may write.
select 'pokoin_newset_writer' as role,
       (select rolsuper from pg_roles where rolname = 'pokoin_newset_writer') as superuser,
       (select rolconnlimit from pg_roles where rolname = 'pokoin_newset_writer') as connection_limit,
       (select rolpassword is null from pg_roles where rolname = 'pokoin_newset_writer') as no_password_yet,
       has_database_privilege('pokoin_newset_writer', current_database(), 'CONNECT') as can_connect,
       (select string_agg(c.oid::regclass::text, ', ' order by c.oid::regclass::text)
          from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'public' and c.relkind in ('r', 'p')
           and (has_table_privilege('pokoin_newset_writer', c.oid, 'insert')
             or has_table_privilege('pokoin_newset_writer', c.oid, 'update')
             or has_table_privilege('pokoin_newset_writer', c.oid, 'delete'))) as tables_it_may_write;

\else
\echo skipped: :DBNAME is not pokoin_marketplace
\endif
