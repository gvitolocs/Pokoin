-- scripts/sql-reverts/153_cardtrader_sold_engine_ownership.revert.sql
-- reverts: scripts/sql/153_cardtrader_sold_engine_ownership.sql
-- db: writer
-- destructive: drops the ownership ledger and the guard function and renames
--   refresh_cardtrader_sold_daily_oracle back to refresh_cardtrader_sold_daily, so the Oracle
--   rebuild owns every day of cardtrader_sold_daily again. The rename is the migration's own
--   undone: the original body was never edited and carries its ACL through it, so the nightly
--   job calls the name it always called. Rows the engine already priced stay in the table and
--   are replaced the next time the Oracle job rebuilds those days; `pokoin-cardtrader-sold`
--   stops writing Pokémon as soon as the ledger is gone, because src/run.rs requires it.

-- Run it as the role that applied the migration, on the nezopt writer's pokoin_marketplace:
--
--   docker exec -i pokoin-marketplace-postgres-15t \
--     psql -U pokoin_marketplace -d pokoin_marketplace -v ON_ERROR_STOP=1 \
--     < scripts/sql-reverts/153_cardtrader_sold_engine_ownership.revert.sql

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

do $$
begin
  -- The guard exists only if the migration found the function to guard. Drop it first: the
  -- name it holds is the one the original has to come back to.
  if to_regprocedure('public.refresh_cardtrader_sold_daily_oracle(date)') is not null then
    drop function if exists public.refresh_cardtrader_sold_daily(date);
    alter function public.refresh_cardtrader_sold_daily_oracle(date)
      rename to refresh_cardtrader_sold_daily;
    raise notice 'restored public.refresh_cardtrader_sold_daily(date)';
  else
    raise notice 'no refresh_cardtrader_sold_daily_oracle here: the migration never guarded this database';
  end if;
end $$;

-- The ledger is what the guard read; without the guard nothing consults it, and the engine
-- reads its absence as "Pokémon is not mine to write" (src/db.rs:has_owner_ledger).
drop table if exists public.cardtrader_sold_daily_owner;

commit;
