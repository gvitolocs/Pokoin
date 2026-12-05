-- scripts/sql/151_marketplace_tile_quote.sql
-- db: writer
-- phase: expand
--
-- PH-C051 (TILE-QUOTE): the one shared source for a single-card tile's quote.
--
-- The rails script (scripts/sync-marketplace-rails.py) stamps these columns
-- into public.marketplace_card_tiles.payload, and the Rust tile builders call the
-- same function for the page's card ids, so Ask / Bid / offers are computed in
-- exactly one place for every surface. Trend is not here: it needs the sold-daily
-- window the rails script precomputes per build into the payload.
--
-- It is a FUNCTION, not a view (PH-C051 N2a). A view whose aggregate CTE is read
-- twice is materialised, so `where card_id = any($1)` cannot be pushed into the
-- scan and every response would re-scan the whole listings + buy-order books. The
-- function REQUIRES the page's card ids: every scan is filtered by
-- `card_id = any (p_card_ids)` ALONE (no `is null` branch — that disjunction is not
-- an index condition in a non-inlined SQL function, so the read would seq-scan)
-- before any ranking or counting, so each scan is an index/bitmap scan of just the
-- requested cards (see the index notes below). Each derived set is read exactly once
-- (row_number picks the cheapest ask while count(*) over the same partition counts
-- its offers in one pass). A NULL or empty p_card_ids returns NO rows; the nightly
-- rails stamp passes the exact ids it is stamping, and a response passes its page ids.
--
-- The ask listing is the cheapest BUYABLE Pokoin-cart listing over ALL games,
-- conditions and languages. "Buyable" is exactly what the cart can add: a row of
-- public.marketplace_user_listings with a uuid id that GET /api/marketplace-listings
-- returns for a buyer (active, quantity > 0, price > 0) and that checkout/orders can
-- decrement by that uuid (crates/commerce/src/handlers/orders.rs). That table holds
-- both native Pokoin listings and the CardTrader listings a seller imported into
-- Pokoin (source 'cardtrader_seller_import'), so both providers the cart buys are
-- covered; a game-scoped card read is already cross-game (read_sql applies its game
-- clause only when neither id nor cardId is given), so this function adds none. It is
-- NOT a facet-preferred pick — the price the tile shows is the price of the listing
-- its Ask button adds. Each figure carries the concrete listing's condition+language.
-- The exclusions are the client cartAddable mirror (PH-C051 N3): ungraded,
-- not reserve_available (a reserve listing is held, never added), and not a
-- redirect-only cardtrader_live source.
--
-- CardTrader LIVE offers are deliberately absent from the ask side: they are merged
-- only into the listings GET at read time (crates/commerce/src/handlers/listings.rs),
-- carry a 'cardtrader:live:<id>' id that is not a uuid, and are bought by a redirect
-- to cardtrader.com, not added by id. A tile whose cheapest actionable price is such
-- an offer renders its Ask as a link to the card page (market/src/tile-quote.js),
-- never as an add button and never as "Last sold".
--
-- Apply on the nezopt writer (the replica follows), same as the marketplace
-- schema the rails script writes.

create or replace function public.marketplace_tile_quote(p_card_ids text[])
returns table (
  card_id         text,
  ask_listing_id  text,
  ask_price_pkn   numeric,
  ask_condition   text,
  ask_language    text,
  offers          bigint,
  bid_pkn         numeric,
  bid_condition   text,
  bid_language    text,
  bids            bigint
)
language sql
stable
as $fn$
  with ask_ranked as (
    select
      l.card_id,
      l.id::text as ask_listing_id,
      round(l.price_pkn::numeric, 2) as ask_price_pkn,
      upper(btrim(coalesce(l.condition, ''))) as ask_condition,
      upper(btrim(coalesce(l.language, '')))  as ask_language,
      row_number() over (
        partition by l.card_id
        order by l.price_pkn asc, l.updated_at desc nulls last,
                 l.created_at desc nulls last, l.id asc
      ) as rn,
      count(*) over (partition by l.card_id) as offers
    from public.marketplace_user_listings l
    -- The buyer's universe for a card is this table (GET /api/marketplace-listings,
    -- read_sql): active, quantity > 0, ungraded, price > 0, not reserve, not a
    -- redirect-only live source — exactly market/src/cart-offer.js cartAddable. No
    -- game clause: a card-scoped read is cross-game, so every game the tile renders
    -- is quoted. Native Pokoin and CardTrader-seller-import listings are both here.
    -- card_id = any (p_card_ids) alone is the index condition (no is-null branch) so
    -- marketplace_user_listings_card_active_idx (card_id, price_pkn) serves the scan.
    where l.card_id = any (p_card_ids)
      and l.status = 'active'
      and not l.graded
      and l.quantity_available > 0
      and l.price_pkn > 0
      and not l.reserve_available
      and l.source not in ('cardtrader_live', 'cardtrader')
  ),
  ask as (
    select card_id, ask_listing_id, ask_price_pkn, ask_condition, ask_language, offers
    from ask_ranked
    where rn = 1
  ),
  buy_ranked as (
    select
      b.card_id,
      round(b.price_pkn::numeric, 2) as bid_pkn,
      upper(btrim(coalesce(b.condition, ''))) as bid_condition,
      upper(btrim(coalesce(b.language, '')))  as bid_language,
      row_number() over (
        partition by b.card_id
        order by b.price_pkn desc, b.updated_at desc nulls last,
                 b.created_at desc nulls last, b.id asc
      ) as rn,
      count(*) over (partition by b.card_id) as bids
    from public.marketplace_buy_orders b
    -- Open buy orders for the card, every game (a card_id belongs to one game).
    -- Expired orders drop out; a fill only counts while the seller's listing is
    -- still live (active/sold_out), so remaining = quantity - counting fills.
    -- card_id = any (p_card_ids) alone lets marketplace_tile_quote_buys_idx
    -- (card_id, price_pkn desc) where status = 'open' serve the scan.
    where b.card_id = any (p_card_ids)
      and b.status = 'open'
      and (b.expires_at is null or b.expires_at > now())
      and b.quantity - coalesce((
        select sum(f.quantity)
        from public.marketplace_buy_order_fills f
        join public.marketplace_user_listings l on l.id = f.listing_id
        where f.buy_order_id = b.id and l.status in ('active', 'sold_out')
      ), 0) > 0
  ),
  bid as (
    select card_id, bid_pkn, bid_condition, bid_language, bids
    from buy_ranked
    where rn = 1
  )
  select
    coalesce(a.card_id, d.card_id),
    a.ask_listing_id, a.ask_price_pkn, a.ask_condition, a.ask_language,
    coalesce(a.offers, 0),
    d.bid_pkn, d.bid_condition, d.bid_language,
    coalesce(d.bids, 0)
  from ask a
  full outer join bid d on d.card_id = a.card_id
$fn$;

-- Indexes for the batch `card_id = any (p_card_ids)` read and its price ordering.
--
-- EXPLAIN shape the lead verifies on production before applying (PH-C051 N2): with
-- the filter a bare `card_id = any (p_card_ids)` (no `is null` disjunction), each side
-- must be an Index Scan / Bitmap Index Scan (Bitmap Heap Scan) on the card-keyed
-- partial index below — NOT a Seq Scan on marketplace_user_listings or
-- marketplace_buy_orders. A `card_id = any($1)` array of a page's ids is small, so the
-- planner should pick the bitmap path; a large nightly batch may use the index scan.
--
-- Ask side: no new index. marketplace_user_listings_card_active_idx
-- (card_id, price_pkn) where status = 'active' and quantity_available > 0 already
-- exists (crates/commerce/sql/001_commerce.sql) and serves the card-keyed,
-- price-ordered scan; the extra ungraded / reserve / live-source / price > 0
-- predicates are rechecked on the fetched rows. The partial index this migration
-- once added duplicated card_active, so it is dropped.
drop index if exists public.marketplace_tile_quote_listings_idx;

-- Buy side: needed. The existing marketplace_buy_orders_card_open_idx leads with
-- marketplace_game, which this card-keyed read does not constrain, so it cannot
-- serve a `card_id = any(...)` lookup; a card_id-leading open index can.
create index if not exists marketplace_tile_quote_buys_idx
  on public.marketplace_buy_orders (card_id, price_pkn desc)
  where status = 'open';

-- The fills remaining subquery joins on buy_order_id;
-- marketplace_buy_order_fills_order_idx (buy_order_id) already exists
-- (scripts/sql/142_marketplace_buy_orders.sql) — no new index is needed.
