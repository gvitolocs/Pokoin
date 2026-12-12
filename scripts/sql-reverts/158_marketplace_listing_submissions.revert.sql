-- Written with the migration (2026-12-12); never run on production, at most on a throwaway copy.
-- reverts: scripts/sql/158_marketplace_listing_submissions.sql
-- db: writer
-- destructive: drops public.marketplace_listing_submissions and every spent submission key; first roll back the code that uses this table; no listing, seller or outbox row is touched.

-- What is lost: the memory of which key made which listing. Every spent key goes with the
-- table, so a client that sends an old key again makes a second listing of that card.
--
-- What still works: the listing rows, their sellers and their outbox events — this table only
-- ever pointed at listings — and every create without a `submissionKey`. First roll back the
-- code that uses this table, then run this file. That code looks a key up here before anything
-- else, so without the table it fails every create that carries a `submissionKey`.

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

drop table if exists public.marketplace_listing_submissions;

commit;
