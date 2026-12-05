-- scripts/sql-reverts/120_admin_debug_tables.revert.sql
-- reverts: scripts/sql/120_admin_debug_tables.sql
-- db: writer
-- destructive: nothing is dropped. 120 adopted five tables that the admin debug handlers had
--   already created on production with `create table if not exists` on every request, so the rows
--   in them predate the migration: a `drop table` here would delete operator data that the routes
--   still read, and it would be the revert that destroys more than the migration ever added.

-- This revert is therefore a documented no-op: it reports what is present and changes nothing.
-- Decision per object (the five tables are the whole of what 120 adds; 120 adds no grant, no
-- function and no default privilege):
--
--   public.marketplace_blueprint_classification_overrides (+ _source_idx)  KEPT
--       Created by the Node handler and its Rust port before every request; `crates/admin-api/
--       src/debug/debug_artists.rs` still reads and writes it. Its rows are the operator's
--       classification overrides, which no source can rebuild.
--   public.marketplace_artist_debug_skips (+ _recent_idx)                  KEPT
--       Same: `debug_artists.rs` writes the skips an operator refused by hand. Its id comes from
--       a bigserial the table has always owned.
--   public.marketplace_cm_scrape_observations (+ _url_idx, _status_idx)    KEPT
--       `debug/scrape_observation.rs` writes one row per observed Cardmarket page from the
--       browser extension; the refinement desk reads them back.
--   public.marketplace_cm_refinement_log (+ _blueprint_idx, _status_idx)   KEPT
--       `debug/debug_refinement.rs`: the operator's pending/implemented/rejected queue.
--   public.marketplace_cm_verified_links (+ _url_idx)                      KEPT
--       Verified blueprint→Cardmarket links, read by the cardmarket catalogue and the new-set
--       report; rebuilt only by hand.
--
-- Dropping them would also be wrong in the other direction: the tables belong to the schema, not
-- to the roles. Reverting the least-privilege work is what scripts/sql-reverts/
-- 124_least_privilege_roles.revert.sql and 125_migrator_ownership.revert.sql are for.
--
-- Run it as the role that applied the migration, on the nezopt writer's pokoin_marketplace. It is
-- idempotent and safe to run twice because it holds no write:
--
--   docker exec -i pokoin-marketplace-postgres-15t \
--     psql -U pokoin_marketplace -d pokoin_marketplace -v ON_ERROR_STOP=1 \
--     < scripts/sql-reverts/120_admin_debug_tables.revert.sql

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

do $$
declare
  t text;
  kept int := 0;
  missing int := 0;
begin
  foreach t in array array[
    'marketplace_blueprint_classification_overrides',
    'marketplace_artist_debug_skips',
    'marketplace_cm_scrape_observations',
    'marketplace_cm_refinement_log',
    'marketplace_cm_verified_links'
  ] loop
    if to_regclass('public.' || t) is not null then
      kept := kept + 1;
      raise notice 'kept public.%, owned by %', t,
        pg_get_userbyid((select c.relowner from pg_class c join pg_namespace n on n.oid = c.relnamespace
                          where n.nspname = 'public' and c.relname = t and c.relkind = 'r'));
    else
      missing := missing + 1;
      raise notice 'public.% is not in this database, so 120 never ran here', t;
    end if;
  end loop;
  raise notice 'revert of 120: no-op by design, % table(s) kept, % absent', kept, missing;
end $$;

commit;
