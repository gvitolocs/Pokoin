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
--   INSERT, UPDATE, DELETE on public.marketplace_card_pipeline_notes — notes.rs
--     records why a card is not ready yet and deletes the note once the condition is
--     gone (152). That one table: no other table gains a delete.
--   EXECUTE on public.refresh_marketplace_artist_card_counts(), which the artists step
--     calls — granted when it is here and SECURITY DEFINER, which is what the live
--     writer has. An invoker body would write as this role and need DML rights this
--     file must not hand out, so then it warns and grants nothing.
--   Nothing else: no DELETE elsewhere, no TRUNCATE, no TEMP, no DDL. None of the three
--     tables draws a sequence in a column default (093, the artists schema and 152
--     have none); the file checks the catalog anyway and grants usage if that is
--     ever wrong.
--
-- Nothing is granted for the two SECURITY DEFINER trigger functions of the artists table
--   (068, 073): firing a trigger needs no EXECUTE on its function — PostgreSQL checks that
--   right when the trigger is created, not when it fires — and both bodies run as their
--   owner with `set search_path = public`, so their writes (the candidate's artist and
--   illustrator of 073, the same-artwork artist rows of 068) happen without this role
--   holding any right on those tables. It gains the ability to cause them, which is what
--   inserting an artist row means.
--
-- The nightly's Python helpers (scripts/artwork-layout.py, scripts/fill-missing-artists-*)
-- are unaffected: they still shell into the container as pokoin_marketplace.
--
-- No password is set here, as in 124: pg_hba is scram-sha-256, so a role without one
-- cannot log in over the network until the lead sets it (runbook, rollout step 4) from
-- $HOME/.config/pokoin/newset-writer.env, mode 0600, on nezopt. The log below says
-- nothing about it: pg_roles.rolpassword is always the mask '********' and never NULL,
-- and only pg_authid shows "no password set" — which the migrator that runs this file
-- cannot read.
--
-- psql only (\if): run as pokoin_marketplace, once, on the nezopt writer database
-- pokoin_marketplace. Any other database prints the skip line and changes nothing.
-- Idempotent; rerun it after a new table the nightly writes, or a new SECURITY DEFINER
-- function it calls.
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
  tabs text[] := array['marketplace_card_ocr', 'marketplace_blueprint_artists',
                       'marketplace_card_pipeline_notes'];
  seqs int := 0;
  is_definer boolean;
begin
  execute format('grant connect on database %I to pokoin_newset_writer', current_database());
  grant usage on schema public to pokoin_newset_writer;
  grant select on all tables in schema public to pokoin_newset_writer;

  -- The three tables the nightly writes, each with exactly the write it makes. A table that is not
  -- here yet — 152 on a catalog that has not run it — is reported and skipped.
  foreach t in array tabs loop
    if to_regclass(format('public.%I', t)) is null then
      raise notice 'public.% is not here, skipped', t;
      continue;
    end if;
    execute format('grant %s on table public.%I to pokoin_newset_writer',
                   case t when 'marketplace_card_ocr' then 'insert, update'
                          when 'marketplace_card_pipeline_notes' then 'insert, update, delete'
                          else 'insert' end,
                   t);
    raise notice 'public.%: select, and the write the nightly makes', t;
  end loop;

  -- Column defaults only: an identity or a serial on one of those three would need usage on its
  -- sequence, and none has one today.
  for s in
    select distinct pg_get_serial_sequence(format('%I.%I', n.nspname, c.relname), a.attname) as seq
      from pg_class c
      join pg_namespace n on n.oid = c.relnamespace
      join pg_attrdef d on d.adrelid = c.oid
      join pg_attribute a on a.attrelid = c.oid and a.attnum = d.adnum
     where n.nspname = 'public'
       and c.relname = any(tabs)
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
    raise notice 'no sequence behind a default of those tables: nothing granted';
  end if;

  -- The counts refresh the artists step calls. It is defined outside this repository, so its rights
  -- are read off the catalog instead of assumed. EXECUTE is the whole grant: a SECURITY DEFINER body
  -- writes as its own owner, so no table right comes with it. An invoker body would write as this
  -- role, and the rights that needs are not rights to hand out here, so that case warns and skips.
  if to_regprocedure('public.refresh_marketplace_artist_card_counts()') is null then
    raise notice 'public.refresh_marketplace_artist_card_counts() is not here: nothing granted';
  else
    select p.prosecdef into is_definer
      from pg_proc p
     where p.oid = 'public.refresh_marketplace_artist_card_counts()'::regprocedure;
    if coalesce(is_definer, false) then
      grant execute on function public.refresh_marketplace_artist_card_counts()
        to pokoin_newset_writer;
      raise notice 'granted execute on public.refresh_marketplace_artist_card_counts() (definer)';
    else
      raise warning 'public.refresh_marketplace_artist_card_counts() is SECURITY INVOKER: not granted';
    end if;
  end if;
end $$;

-- What the role can reach, for the log. Expect: not superuser, limit 2, can connect, the three tables
-- of the writes above as what it may write, and the counts refresh as the one SECURITY DEFINER
-- function it was given. No password column: see the header.
select 'pokoin_newset_writer' as role,
       (select rolsuper from pg_roles where rolname = 'pokoin_newset_writer') as superuser,
       (select rolconnlimit from pg_roles where rolname = 'pokoin_newset_writer') as connection_limit,
       has_database_privilege('pokoin_newset_writer', current_database(), 'CONNECT') as can_connect,
       (select string_agg(c.oid::regclass::text, ', ' order by c.oid::regclass::text)
          from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'public' and c.relkind in ('r', 'p')
           and (has_table_privilege('pokoin_newset_writer', c.oid, 'insert')
             or has_table_privilege('pokoin_newset_writer', c.oid, 'update')
             or has_table_privilege('pokoin_newset_writer', c.oid, 'delete'))) as tables_it_may_write,
       (select string_agg(p.oid::regprocedure::text, ', ' order by p.oid::regprocedure::text)
          from pg_proc p join pg_namespace n on n.oid = p.pronamespace
          cross join aclexplode(p.proacl) x
         where n.nspname = 'public' and p.prosecdef
           and x.grantee = 'pokoin_newset_writer'::regrole) as definer_functions_it_may_execute;

\else
\echo skipped: :DBNAME is not pokoin_marketplace
\endif
