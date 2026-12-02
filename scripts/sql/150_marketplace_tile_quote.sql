-- scripts/sql/150_marketplace_tile_quote.sql
-- db: writer
-- phase: expand
--
-- PH-C051 (TILE-QUOTE): the one shared source for a single-card tile's quote.
--
-- The rails script (scripts/sync-marketplace-rails.py) stamps these columns
-- into public.marketplace_card_tiles.payload, and the Rust tile builders batch
-- read the same view (where card_id = any($1)), so Ask / Bid / offers are
-- computed in exactly one place for every surface. Trend is not here: it needs
-- the sold-daily window the rails script precomputes per build into the payload.
--
-- The ask listing is the cheapest BUYABLE Pokoin listing over ALL conditions and
-- languages (active, ungraded, quantity > 0, price > 0) — NOT a facet-preferred
-- pick — matching GET /api/marketplace-listings for a buyer, so the price the
-- tile shows is the price of the listing its Ask button adds. Each figure
-- carries the concrete listing's condition + language.
--
-- Apply on the nezopt writer (the replica follows), same as the marketplace
-- schema the rails script writes.

create or replace view public.marketplace_tile_quote as
with available as (
  select
    l.card_id::text as card_id,
    l.id::text      as listing_id,
    l.price_pkn     as price_pkn,
    upper(btrim(coalesce(l.condition, ''))) as condition,
    upper(btrim(coalesce(l.language, '')))  as language,
    row_number() over (
      partition by l.card_id
      order by l.price_pkn asc, l.updated_at desc nulls last,
               l.created_at desc nulls last, l.id asc
    ) as rn
  from public.marketplace_user_listings l
  -- Mirrors GET /api/marketplace-listings for a buyer (read_listings):
  -- status='active', quantity_available>0, the game resolves to pokemon
  -- (a null/'' marketplace_game means pokemon), plus the client's inStock
  -- extras (ungraded, price>0). Same rule, so the tile's ask price is the
  -- price of the listing the Ask button adds.
  where coalesce(nullif(l.marketplace_game, ''), 'pokemon') = 'pokemon'
    and l.status = 'active'
    and not l.graded
    and l.quantity_available > 0
    and l.price_pkn > 0
),
ask as (
  select card_id,
         listing_id                          as ask_listing_id,
         round(price_pkn::numeric, 2)        as ask_price_pkn,
         condition                           as ask_condition,
         language                            as ask_language
  from available
  where rn = 1
),
ask_count as (
  select card_id, count(*)::int as offers
  from available
  group by card_id
),
open_buys as (
  select
    b.card_id::text as card_id,
    b.price_pkn     as price_pkn,
    upper(btrim(coalesce(b.condition, ''))) as condition,
    upper(btrim(coalesce(b.language, '')))  as language,
    b.id::text      as order_id,
    b.quantity - coalesce((
      select sum(f.quantity)
      from public.marketplace_buy_order_fills f
      join public.marketplace_user_listings l on l.id = f.listing_id
      where f.buy_order_id = b.id and l.status in ('active', 'sold_out')
    ), 0) as remaining
  from public.marketplace_buy_orders b
  where b.marketplace_game = 'pokemon'
    and b.status = 'open'
    and (b.expires_at is null or b.expires_at > now())
),
buys as (
  select * from open_buys where remaining > 0
),
best_bid as (
  select distinct on (card_id)
    card_id,
    round(price_pkn::numeric, 2) as bid_pkn,
    condition as bid_condition,
    language  as bid_language
  from buys
  order by card_id, price_pkn desc, order_id asc
),
bid_count as (
  select card_id, count(*)::int as bids
  from buys
  group by card_id
)
select
  base.card_id,
  ask.ask_listing_id,
  ask.ask_price_pkn,
  ask.ask_condition,
  ask.ask_language,
  coalesce(ask_count.offers, 0) as offers,
  best_bid.bid_pkn,
  best_bid.bid_condition,
  best_bid.bid_language,
  coalesce(bid_count.bids, 0)   as bids
from (
  select card_id from ask
  union
  select card_id from best_bid
) base
left join ask       using (card_id)
left join ask_count using (card_id)
left join best_bid  using (card_id)
left join bid_count using (card_id);

-- Partial indexes so a batch `where card_id = any($1)` stays cheap.
create index if not exists marketplace_tile_quote_listings_idx
  on public.marketplace_user_listings (card_id, price_pkn)
  where coalesce(nullif(marketplace_game, ''), 'pokemon') = 'pokemon'
    and status = 'active'
    and not graded
    and quantity_available > 0
    and price_pkn > 0;

create index if not exists marketplace_tile_quote_buys_idx
  on public.marketplace_buy_orders (card_id, price_pkn desc)
  where marketplace_game = 'pokemon' and status = 'open';
