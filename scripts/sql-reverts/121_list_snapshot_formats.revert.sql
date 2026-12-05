-- scripts/sql-reverts/121_list_snapshot_formats.revert.sql
-- reverts: scripts/sql/121_list_snapshot_formats.sql
-- db: every-game
-- destructive: nothing is dropped. 121 adopted six columns that `pokoin-api job build-lists`
--   had already added itself, with `alter table … add column if not exists`, on every run in
--   every game database until 2026-10-15, so on production they are not new: they are full of
--   the compressed payload the API still serves.

-- This revert is a documented no-op: it reports the six columns and changes nothing. Decision
-- per column — all six are on public.marketplace_list_snapshots, which migration 112 created and
-- 114 shaped; 121 adds no table, no schema, no grant and no function:
--
--   c1v2       bytea   KEPT  c1 format 2 (template columns). apps/api/src/lists.rs selects it.
--   br_json    bytea   KEPT  brotli-11 JSON copy, served as-is by the same reader.
--   br_c1      bytea   KEPT  brotli-11 c1 copy, served as-is.
--   br_c1v2    bytea   KEPT  brotli-11 c1v2 copy, served as-is.
--   dcb_c1v2   bytea   KEPT  RFC 9842 delta-coded c1v2 against the shared dictionary; the reader
--                            falls back to br_c1v2 when it is null, never the other way round.
--   dcb_dict   text    KEPT  the id of the dictionary dcb_c1v2 was coded against; without it the
--                            stored delta cannot be decoded at all.
--
-- `alter table … drop column` would discard bytes no source can rebuild (the payloads are the
-- compressed form of listings that have since moved on) and would take an access-exclusive lock on
-- the largest table in every game database, which the Pi standby then replays. That is a worse
-- outcome than the migration it undoes, so this file drops nothing.
--
-- The columns are harmless where 121 never ran: every reader treats a null as "format absent".
--
-- Run it as the role that applied the migration, once per database in $DBS (docs/SECURITY_HARDENING.md,
-- "Rollout"). Idempotent and safe to run twice because it holds no write:
--
--   for db in $DBS; do
--     docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d "$db" \
--       -v ON_ERROR_STOP=1 < scripts/sql-reverts/121_list_snapshot_formats.revert.sql
--   done

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

do $$
declare
  c text;
  present int := 0;
  absent int := 0;
begin
  if to_regclass('public.marketplace_list_snapshots') is null then
    raise notice 'public.marketplace_list_snapshots is not in this database (121 ran on the game databases)';
  end if;
  foreach c in array array['c1v2', 'br_json', 'br_c1', 'br_c1v2', 'dcb_c1v2', 'dcb_dict'] loop
    if exists (select 1 from pg_attribute
                where attrelid = 'public.marketplace_list_snapshots'::regclass
                  and attname = c and attnum > 0 and not attisdropped) then
      present := present + 1;
      raise notice 'kept marketplace_list_snapshots.%', c;
    else
      absent := absent + 1;
      raise notice 'marketplace_list_snapshots.% is not here, so 121 never ran on this database', c;
    end if;
  end loop;
  raise notice 'revert of 121: no-op by design, % column(s) kept, % absent', present, absent;
end $$;

commit;
