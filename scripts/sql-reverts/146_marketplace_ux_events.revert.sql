-- Written with the migration (PH-C047, 2026-12-02); not run on production.
-- reverts: scripts/sql/146_marketplace_ux_events.sql
-- db: writer
-- destructive: drops marketplace_ux_events and its two indexes; journey rows are
--   analytics only, no code reads them and no other table refers to them

-- Undoing 146 removes the journey history for good: no other store keeps these
-- rows, so what was recorded between the apply and this file is gone. Nothing
-- reads the table yet, so nothing breaks when it goes — and the API's write
-- simply starts failing that insert and logging it, exactly as it did before 146.

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

drop table if exists public.marketplace_ux_events;

commit;
