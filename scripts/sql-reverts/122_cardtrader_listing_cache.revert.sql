-- scripts/sql-reverts/122_cardtrader_listing_cache.revert.sql
-- reverts: scripts/sql/122_cardtrader_listing_cache.sql
-- db: every-game
-- destructive: nothing is dropped. 122 adopted a table and a view that
--   `pokoin-cardtrader-price-cache` had already created itself, before every nightly run,
--   until 2026-10-15. On production both already exist and both are read on live requests.

-- This revert is a documented no-op: it reports what is present and changes nothing. Decision per
-- object (122 adds one table with three indexes and one view, no grant, no function, no schema):
--
--   public.cardtrader_blueprint_listing_cache                    KEPT
--       The nightly price cache rows (cheapest ask per blueprint and per Pokoin card). Dropping
--       the table deletes the cache, and the next nightly run rebuilds only the games it walks —
--       so a drop is a data loss the migration never caused.
--     _available_idx, _pokoin_available_idx, _provider_updated_idx  KEPT
--       The two partial indexes are the cheapest-ask lookups; the third is the freshness probe.
--       They belong to the table, so keeping the table keeps them.
--   public.cheapest_homepage_cache_blueprint (view)              KEPT
--       Read on live requests: apps/api/src/related.rs and catalog_api.rs, the search-api
--       autocomplete engine, and the accounts portfolio. Locked decision D00001A and D000045 stamp
--       the cheapest listed PKN from this view onto artist, search, set and desk tiles. Dropping it
--       takes the price off tiles that are serving it now.
--
-- The view is a plain projection of the table, so a `create or replace view` re-applies 122 at any
-- time; nothing is lost by leaving both in place, and the revert of the roles is what actually undoes
-- the least-privilege work (scripts/sql-reverts/124_least_privilege_roles.revert.sql).
--
-- Run it as the role that applied the migration, once per database the price cache walks
-- (pokoin_marketplace and the CardTrader game databases). Idempotent and safe to run twice
-- because it holds no write:
--
--   docker exec -i pokoin-marketplace-postgres-15t \
--     psql -U pokoin_marketplace -d pokoin_marketplace -v ON_ERROR_STOP=1 \
--     < scripts/sql-reverts/122_cardtrader_listing_cache.revert.sql

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

do $$
declare
  o text;
  kind text;
begin
  foreach o in array array[
    'cardtrader_blueprint_listing_cache',
    'cheapest_homepage_cache_blueprint'
  ] loop
    kind := case (select c.relkind from pg_class c join pg_namespace n on n.oid = c.relnamespace
                    where n.nspname = 'public' and c.relname = o)
               when 'r' then 'table' when 'v' then 'view' else null end;
    if kind is null then
      raise notice 'public.% is not here, so 122 never ran on this database', o;
    else
      raise notice 'kept public.% (%, owned by %)', o, kind,
        pg_get_userbyid((select c.relowner from pg_class c join pg_namespace n on n.oid = c.relnamespace
                          where n.nspname = 'public' and c.relname = o));
    end if;
  end loop;
  raise notice 'revert of 122: no-op by design, nothing dropped';
end $$;

commit;
