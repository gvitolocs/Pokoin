-- Written with the migration (PH-C051, 2026-12-02); never run on production, at most on a throwaway copy.
-- reverts: scripts/sql/151_marketplace_tile_quote.sql
-- db: writer
-- destructive: drops the marketplace_tile_quote function and its one new partial
-- index; no table, column or row is removed, so no data is lost.

-- Reverting removes the shared tile-quote read model. The rails script and the
-- Rust tile builders stop finding public.marketplace_tile_quote and fall back to
-- the Ask price already on the payload/cache row: tiles keep their price, they
-- simply lose the concrete ask listing, the best bid and the offers/facet labels.

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then
    raise exception 'refusing to run on a replica';
  end if;
end $$;

drop function if exists public.marketplace_tile_quote(text[]);
drop index if exists public.marketplace_tile_quote_buys_idx;
drop index if exists public.marketplace_tile_quote_listings_idx;

commit;
