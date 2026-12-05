-- db: tcgprices
-- phase: expand
--
-- TCGplayer's market price per condition, for the daily watchlist. The
-- card-page graph already draws one TCGplayer line per product and printing,
-- taken from TCGCSV; what it cannot answer is "what did this printing cost in
-- Lightly Played last month", which is the question a seller prices against.
-- `pokoin-tcgplayer-conditions load` writes this table from the raw day files
-- the walk of the same app leaves behind (docs/PRICE_DUMPS.md).
--
-- One row is one condition series of one product for one bucket: `day` is the
-- bucket start TCGplayer reported and `bucket_days` says how wide that bucket
-- is — 1 for the month view (daily buckets), 7 for the annual view (weekly
-- buckets). `variant`, `language` and `condition` are TCGplayer's own facets,
-- and the key is theirs: a re-observed bucket is replaced, never added to.
--
-- Nothing here is invented or carried over: a bucket TCGplayer did not return
-- has no row, so a gap in the series is a gap in the answer and stays one.
-- Money is USD cents. `loaded_at` is when the row arrived, kept apart from
-- `observed_at` — the moment the page was read — because a day can be re-walked
-- the next morning: the newest observation of a bucket wins.
--
-- Apply by hand on the tcgprices database. Idempotent; rerunning it changes
-- nothing.
--
--   psql "$TCGPRICES_DATABASE_URL" -v ON_ERROR_STOP=1 \
--     -f pokoin-rust/apps/tcgplayer-conditions/sql/tcg_condition_daily.sql

create table if not exists public.tcg_condition_daily (
  product_id bigint not null,
  variant text not null,
  language text not null,
  condition text not null check (condition in ('Near Mint','Lightly Played','Moderately Played','Heavily Played','Damaged')),
  bucket_days smallint not null check (bucket_days in (1, 7)),
  day date not null,
  sku_id bigint,
  market_cents integer check (market_cents > 0),
  quantity_sold integer not null check (quantity_sold >= 0),
  transaction_count integer not null check (transaction_count >= 0),
  low_sale_cents integer check (low_sale_cents > 0),
  high_sale_cents integer check (high_sale_cents > 0),
  observed_at timestamptz not null,
  loaded_at timestamptz not null default now(),
  primary key (product_id, variant, language, condition, bucket_days, day)
);

create index if not exists tcg_condition_daily_product_condition_day
  on public.tcg_condition_daily (product_id, condition, day);

-- The reader role comes from the tcgprices provisioning, not this file, and a
-- review database that has never seen it must still take the migration: the
-- grant is skipped when the role is missing instead of aborting the script.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'tcgcsv_pokoin_reader') then
    grant select on public.tcg_condition_daily to tcgcsv_pokoin_reader;
  end if;
end $$;
