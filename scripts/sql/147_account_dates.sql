-- scripts/sql/147_account_dates.sql
-- db: writer
-- phase: expand
--
-- Account sign-up dates, dates only. Accounts live in Firebase Auth and nothing
-- copies them, so "how many accounts signed up per day, and how many of them
-- came back" has no answer in any table here. The native job `account-dates`
-- (pokoin-rust/apps/api/src/jobs/account_dates.rs) lists the whole project once
-- a day and writes one row per account: the day it was created, the last time it
-- signed in, which providers it used, whether its address is verified and
-- whether it is disabled.
--
-- Owner's rule of 2026-12-02: no real user reference is stored in analytics.
-- There is deliberately no key column of any kind — no uid, no email, no name,
-- no photo URL, and no hash of any of them. A row answers a count and a cohort,
-- never a person; the job drops those fields while it parses the Firebase
-- payload, so they are not merely unused here but absent upstream.
--
-- `synced_at` is the moment of that listing, shared by every row of one run:
-- the table is replaced whole inside one transaction, so all rows of a healthy
-- database carry the same value, and a run that failed left the previous one in
-- place. It also says how stale the series is, since the last sign-in of an
-- account that stopped using the site only ever moves backwards.
--
-- The only index is on created_at: both reads the owner asked for start there —
-- the sign-ups of a day, and the sign-ups of a day that later signed in again
-- (their last_sign_in_at > created_at is the return). provider_ids,
-- email_verified and disabled are filtered after that scan, on a table of the
-- size of one product's account list.
--
-- Apply on the nezopt writer, pokoin_marketplace database. Idempotent.

create table if not exists public.marketplace_account_dates (
    -- When the account was created (Firebase `createdAt`). The day column: a
    -- sign-up is counted under this, in UTC.
    created_at timestamp with time zone not null,
    -- Firebase `lastLoginAt`; null when the account has never signed in since
    -- the field existed. Not a login count — one timestamp, the most recent.
    last_sign_in_at timestamp with time zone,
    -- The provider ids the account is linked to: `password`, `google.com`,
    -- `apple.com`, … Sorted, deduplicated, and only ever values that look like
    -- a provider name. Which providers a cohort used, never who signed it up.
    provider_ids text[] not null default '{}',
    -- Firebase `emailVerified`.
    email_verified boolean not null default false,
    -- Firebase `disabled`: an account the owner or the user turned off.
    disabled boolean not null default false,
    -- The instant this row's listing ran; identical across a healthy table.
    synced_at timestamp with time zone not null default now()
);

comment on table public.marketplace_account_dates is
  'One row per Firebase Auth account, dates only: created_at, last_sign_in_at, provider ids, verification and disabled flags, plus the synced_at of the listing that wrote it. Carries no uid, email, name, photo or hash of any of them by owner rule of 2026-12-02; the account-dates job drops those fields while parsing.';
comment on column public.marketplace_account_dates.last_sign_in_at is
  'The most recent sign-in only, not a count and not a history: Firebase reports one timestamp. A row where it is null never signed in after the field existed.';
comment on column public.marketplace_account_dates.synced_at is
  'The listing run that produced the row. Every row of a replaced table shares it, so a mixed value means a partial write, which the job does in one transaction and never leaves behind.';

create index if not exists marketplace_account_dates_created_at_idx
    on public.marketplace_account_dates (created_at);

-- Explicit grants for the least-privilege roles, where they exist (124): the
-- account-dates job runs as pokoin_jobs and replaces the table, so it needs the
-- DML; the API and its read pools only ever count rows.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'pokoin_jobs') then
    grant select, insert, update, delete on public.marketplace_account_dates
      to pokoin_jobs;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_read') then
    grant select on public.marketplace_account_dates to pokoin_api_read;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_write') then
    grant select on public.marketplace_account_dates to pokoin_api_write;
  end if;
end $$;
