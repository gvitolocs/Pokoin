-- Written with the migration (PH-R110, 2026-12-02); never run on production, at most on a throwaway copy.
-- reverts: scripts/sql/147_account_dates.sql
-- db: writer
-- destructive: drops the table public.marketplace_account_dates and its created_at index. It is a
-- derived copy of Firebase Auth, not a source: the daily `account-dates` job re-lists the whole project,
-- so re-applying 147 and running the job with --apply rebuilds every row. What is lost for good is the
-- history of past runs, because the table holds the current book only, not one snapshot per day —
-- a cohort of an earlier month is still answerable (created_at is kept per account), the count of a day
-- whose accounts were later deleted is not.

-- Reverting stops the daily sync: the `account-dates` job then fails its write with a missing
-- relation and leaves the database untouched, and its timer unit reports the failure.

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

-- The created_at index is owned by the table, so this drops both.
drop table if exists public.marketplace_account_dates;

commit;
