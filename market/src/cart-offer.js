import { conditionTone, listingLanguageCode } from './listing-meta.js';

const RANK = { nm: 0, ex: 1, sp: 2, mp: 3, pl: 4, poor: 5 };

function toneRank(offer) {
  const tone = conditionTone(offer?.condition);
  return Object.prototype.hasOwnProperty.call(RANK, tone) ? RANK[tone] : 6;
}

function english(offer) {
  return listingLanguageCode(offer?.language) === 'en';
}

function nearMint(offer) {
  return conditionTone(offer?.condition) === 'nm';
}

function price(offer) {
  const n = Number(offer?.pricePkn);
  return Number.isFinite(n) && n > 0 ? n : Infinity;
}

export function inStock(offer) {
  if (offer?.graded) return false;
  if (price(offer) === Infinity) return false;
  const qty = offer?.quantityAvailable;
  if (qty == null || qty === '') return true;
  return Number(qty) > 0;
}

/**
 * Can a buyer actually put THIS listing in the Pokoin cart from the card page?
 * Checkout decrements a row of marketplace_user_listings by its uuid
 * (crates/commerce/src/handlers/orders.rs), so a listing the cart cannot add by
 * id — a CardTrader LIVE offer (source 'cardtrader_live' / 'cardtrader', merged
 * only into the listings GET, id 'cardtrader:live:<id>') or a reserve listing —
 * is not the Ask. CardTrader listings a seller imported into Pokoin keep a uuid
 * source (e.g. 'cardtrader_seller_import') and stay addable. This is the client
 * mirror of the server's marketplace_user_listings universe in the tile view.
 */
export function cartAddable(offer) {
  const source = String(offer?.source || '').toLowerCase();
  if (source === 'cardtrader_live' || source === 'cardtrader') return false;
  if (offer?.reserveAvailable === true) return false;
  return true;
}

/** In stock AND addable to the cart — the universe the Ask is chosen from. */
export function availableForAsk(offer) {
  return inStock(offer) && cartAddable(offer);
}

function cheapest(rows) {
  return rows.slice().sort((a, b) => price(a) - price(b))[0] || null;
}

/**
 * The quote tile's ask listing: the single cheapest listing a buyer can actually
 * add to the cart, over ALL games, conditions and languages — no English / Near
 * Mint preference. This mirrors the server's ask rule exactly (a
 * marketplace_user_listings row that is active, ungraded, quantity > 0, price > 0
 * and not a redirect-only CardTrader-live / reserve offer), so the price on the
 * tile is the price of the listing the button adds. Returns null when nothing
 * cart-addable is in stock.
 */
export function cheapestAvailableListing(offers) {
  return cheapest((offers || []).filter(availableForAsk));
}

/**
 * PH-C051 D1: the click must add the ONE concrete listing the tile showed —
 * the cheapest available over all facets — and only while it still exists at
 * the shown PKN price.
 *   add     → the shown listing is still buyable at the shown price; safe to add.
 *   changed → the shown listing is gone or repriced; nothing added, the bar
 *             must update to `listing` (the new cheapest) and say so.
 *   gone    → nothing is buyable now; the bar becomes "Last sold" / "No offers".
 */
export function resolveAskListing(ask, listings) {
  const rows = listings || [];
  const cheapestNow = cheapestAvailableListing(rows);
  if (!cheapestNow) {
    return { status: 'gone', listing: null, pkn: null };
  }
  const shownId = String(ask?.askListingId || '');
  const shownRaw = Number(ask?.askPricePkn);
  const shownPkn = Number.isFinite(shownRaw) ? Math.round(shownRaw) : null;
  const target = shownId
    ? rows.find((row) => String(row?.id) === shownId && availableForAsk(row))
    : cheapestNow;
  if (!target) {
    return { status: 'changed', listing: cheapestNow, pkn: Number(cheapestNow.pricePkn) };
  }
  if (shownPkn != null && Math.round(Number(target.pricePkn)) !== shownPkn) {
    return { status: 'changed', listing: cheapestNow, pkn: Number(cheapestNow.pricePkn) };
  }
  return { status: 'add', listing: target, pkn: Number(target.pricePkn) };
}

function bestThenCheapest(rows) {
  return rows.slice().sort((a, b) => toneRank(a) - toneRank(b) || price(a) - price(b))[0] || null;
}

/** English Near Mint, then other English conditions, then Near Mint in another language, then the rest. */
export function pickCartOffer(offers) {
  const rows = (offers || []).filter(availableForAsk);
  const home = rows.filter(english);
  const other = rows.filter((row) => !english(row));
  return cheapest(home.filter(nearMint))
    || bestThenCheapest(home.filter((row) => !nearMint(row)))
    || cheapest(other.filter(nearMint))
    || bestThenCheapest(other.filter((row) => !nearMint(row)))
    || null;
}
