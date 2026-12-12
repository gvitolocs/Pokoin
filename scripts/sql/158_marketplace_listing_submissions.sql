-- scripts/sql/158_marketplace_listing_submissions.sql
-- db: writer
-- phase: expand
--
-- One submission makes one listing, however often it is sent: the seller who presses
-- "List" twice, or whose connection drops after the write landed, asked one question
-- twice. One row per (seller, key) holds what the first ask made.
--
-- POST /api/marketplace-listings writes this row in the listing's own transaction
-- (crates/commerce/src/handlers/listings.rs, create_listing), so a create either
-- stores its key or stores nothing. The primary key is the compare-and-set: the
-- request that stored nothing rolls its listing back and answers with the listing
-- that won the key.
--
-- request_hash makes a repeat a repeat. Equal is the same request, so its first
-- listing is returned and nothing is written. Different is a key already spent on
-- another listing: it is refused, naming that listing.
--
-- listing_id carries no foreign key on purpose. An unlist leaves a listing row
-- inactive and a sale leaves it sold_out — only the CardTrader import deletes rows —
-- and a spent key goes on naming what it made whatever became of that listing.
--
-- Rights: 124 grants every new table its defaults. The block at the end takes back
-- what no code does here. pokoin_jobs keeps what 124 gave it, so a job can remove
-- rows. Applying this file twice is harmless.

create table if not exists public.marketplace_listing_submissions (
    -- The signed-in seller, as marketplace_user_listings holds it (096). Every lookup
    -- names it, so a key is never another seller's to spend or replay.
    seller_uid text not null,
    -- The seller's word for one request, from the create's submissionKey. The check is
    -- that field's shape, so a body that passed the handler fits the key stored for it.
    submission_key text not null
        check (submission_key ~ '^[A-Za-z0-9_-]{8,80}$'),
    -- sha256 over the body with its object keys sorted at every level and without
    -- submissionKey, then the game the request asked for in its headers or query,
    -- before listing_game picks the catalogue. Hex, lower case, 64 long.
    request_hash text not null
        check (request_hash ~ '^[0-9a-f]{64}$'),
    -- What the submission made, stored with it. No foreign key: it outlives that row.
    listing_id uuid not null,
    -- When the key was spent. No query reads it.
    created_at timestamptz not null default now(),
    primary key (seller_uid, submission_key)
);

comment on table public.marketplace_listing_submissions is
  'One row per (seller, submissionKey) a marketplace listing create was asked for: what the body hashed to and the listing it made. Written in the create''s own transaction, so a send of a stored key is answered from this row instead of making another listing.';
comment on column public.marketplace_listing_submissions.request_hash is
  'sha256 over the canonical body (object keys sorted at every level, submissionKey removed) and the game the request asked for, before listing_game picks the catalogue, hex. Equal means the same request, so its listing is returned; different means the key was already used for another listing.';
comment on column public.marketplace_listing_submissions.listing_id is
  'The listing this submission made. No foreign key on purpose: a spent key names that listing even when the import cleanup has removed its row, so the key is never free again.';

-- The code selects and inserts here and never anything else, so 124's defaults are
-- taken back: pokoin_api_read never reads this table, and nothing updates or deletes
-- a spent key. pokoin_jobs keeps what 124 gave it, so a job can remove rows.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_write') then
    grant select, insert on public.marketplace_listing_submissions to pokoin_api_write;
    revoke update, delete on public.marketplace_listing_submissions from pokoin_api_write;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_read') then
    revoke select on public.marketplace_listing_submissions from pokoin_api_read;
  end if;
end $$;
