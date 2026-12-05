-- scripts/sql-reverts/123_satellite_ingest_schemas.revert.sql
-- reverts: scripts/sql/123_satellite_ingest_schemas.sql
-- db: every-game
-- destructive: nothing is dropped. 123 adopted schemas and tables that the admin game ingest
--   (`crates/external/src/game_ingest.rs`, `ensureSchema`) had already created in its own
--   database on request until 2026-10-15. Each schema holds that game's imported catalog rows.

-- This revert is a documented no-op: it reports what is present in this database and changes
-- nothing. Decision per object. 123 is generated from `ingest_schemas.json` by the test
-- `migration_123_matches_ingest_schemas`, and every one of its 24 blocks has the same shape, so
-- the decision is the same for all of them:
--
--   schema "marketplace_<game>"                    KEPT
--       Created by the ingest itself in the database it ingests. A `drop schema … cascade` would
--       take the table and every imported blueprint or product row with it, which no source in
--       this repository can rebuild without a full CardTrader or Cardmarket re-import (the
--       multi-game re-import path, docs/MULTIGAME_REIMPORT.md).
--     "marketplace_<game>"."cardtrader_blueprints"     KEPT   (the 15 CardTrader games)
--     "marketplace_<game>"."cardmarket_products"       KEPT   (the 9 Cardmarket-only games)
--       The target table `game_ingest` reports a blocker for when it is missing; the cardmarket
--       price guide reads it (`apps/cardmarket-catalog/src/guides.rs`, `catalog_table()`), as does
--       the listing dump and `crates/external/src/cardtrader/link.rs`.
--     the two indexes on each of those tables      KEPT
--       They belong to the table (`… _expansion_id_idx`, `… _category_id_idx`), and 48 of them are
--       exactly the ingest's own join and filter paths.
--
-- The schema name is also what 124 grants USAGE on (`nspname like 'marketplace\_%'`) and what 125
-- moves to pokoin_migrator; both are undone by their own reverts, and dropping the schema here
-- would take catalog data with it for no reason.
--
-- Run it as the role that applied the migration, once per game database in $DBS. Idempotent and
-- safe to run twice because it holds no write:
--
--   for db in $DBS; do
--     docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_migrator -d "$db" \
--       -v ON_ERROR_STOP=1 < scripts/sql-reverts/123_satellite_ingest_schemas.revert.sql
--   done

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

do $$
declare
  s record;
  kept int := 0;
begin
  for s in select n.nspname as name,
                  (select c.relname from pg_class c
                    where c.relnamespace = n.oid and c.relkind in ('r', 'p')
                      and c.relname in ('cardtrader_blueprints', 'cardmarket_products')) as table_name
             from pg_namespace n
            where n.nspname like 'marketplace\_%' and n.nspname <> 'public'
            order by 1
  loop
    kept := kept + 1;
    if s.table_name is null then
      raise notice 'kept schema "%": no ingest table in it, so 123 never created one here', s.name;
    else
      raise notice 'kept %.%: % index(es), owned by %', s.name, s.table_name,
        (select count(*) from pg_index i
          where i.indrelid = format('%I.%I', s.name, s.table_name)::regclass),
        pg_get_userbyid((select nspowner from pg_namespace where nspname = s.name));
    end if;
  end loop;
  if kept = 0 then
    raise notice 'no marketplace_<game> schema in this database, so 123 never ran here';
  end if;
  raise notice 'revert of 123: no-op by design, % satellite schema(s) kept, nothing dropped', kept;
end $$;

commit;
