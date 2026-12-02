import { quoteLabel, pknFromEur } from './pkn.js';
import { availableForAsk, cheapestAvailableListing } from './cart-offer.js';

const CODE = (value) => String(value || '').trim().toUpperCase();

/** The first listed key on `card` that is a finite positive number, else 0. */
function firstPositive(card, keys) {
  for (const key of keys) {
    const amount = Number(card?.[key]);
    if (Number.isFinite(amount) && amount > 0) return amount;
  }
  return 0;
}

/** A CardTrader LIVE offer: merged into the listings GET, bought by redirect, never added by id. */
function isCardtraderLive(row) {
  const source = String(row?.source || '').toLowerCase();
  const id = String(row?.id || '');
  return source === 'cardtrader_live' || source === 'cardtrader' || id.startsWith('cardtrader:live:');
}

/** Cheapest priced row of `rows` plus the count, as a {pricePkn, condition, language, offers}. */
function cheapestRow(rows) {
  let best = null;
  let offers = 0;
  for (const row of rows || []) {
    const pricePkn = Number(row?.pricePkn ?? row?.price_pkn);
    if (!Number.isFinite(pricePkn) || pricePkn <= 0) continue;
    offers += 1;
    if (!best || pricePkn < best.pricePkn) {
      best = { pricePkn, condition: CODE(row?.condition), language: CODE(row?.language) };
    }
  }
  return best ? { ...best, offers } : null;
}

/** The median sold price in PKN, or null — the value a tile shows with no ask. */
export function medianSoldPkn(card) {
  return pknFromEur(card?.medianSoldEur ?? card?.median_sold_eur);
}

/**
 * The ONE ask the tile shows (PH-C051): either a listing the cart can add or,
 * when the cheapest is a redirect-only CardTrader offer, that price as a link.
 *
 *   'ask'  → cheapest cart-addable listing (native Pokoin + CardTrader
 *            seller-import, every game), with ITS facet and the concrete id the
 *            button adds. Sourced from the live merged offers when the card
 *            carries them, else from the server-stamped ask columns.
 *   'link' → a cheaper CardTrader LIVE offer than any addable listing (or the
 *            only offer). The tile links to the desk buy flow at that price,
 *            it is never an add button and never falls back to "Last sold".
 *   null   → nothing to buy or link; the Ask half becomes sold / none.
 *
 * The card-page primary buy is a uuid of marketplace_user_listings
 * (crates/commerce/src/handlers/orders.rs), so a listing outside that table —
 * a CardTrader-live offer — cannot be added by id, only linked.
 */
export function askFromCard(card) {
  const offers = Array.isArray(card?.offers) && card.offers.length ? card.offers : null;
  let ask = null;
  let ct = null;
  if (offers) {
    const addable = cheapestAvailableListing(offers);
    if (addable) {
      ask = {
        listingId: String(addable.id || ''),
        pricePkn: Number(addable.pricePkn ?? addable.price_pkn),
        condition: CODE(addable.condition),
        language: CODE(addable.language),
        offers: Math.max(1, offers.filter(availableForAsk).length),
      };
    }
    const live = cheapestRow(offers.filter(isCardtraderLive));
    if (live) ct = live;
  } else {
    const listingId = String(card?.askListingId || '');
    const pricePkn = Number(card?.askPricePkn);
    if (listingId && Number.isFinite(pricePkn) && pricePkn > 0) {
      ask = {
        listingId,
        pricePkn,
        condition: CODE(card?.askCondition),
        language: CODE(card?.askLanguage),
        offers: Math.max(1, Number(card?.offers) || 1),
      };
    }
    // A stamped rail has no live merged offers, so it cannot confirm a current
    // CardTrader price (the nightly combined `price` can lag a removed native row
    // and would promise a stale figure). It therefore LINKS only when there is no
    // addable ask at all — the "nothing to buy by id, but the market shows a price"
    // case that must not fall to "Last sold". With a live addable ask it is a button.
    if (!ask) {
      const combined = firstPositive(card, ['marketPkn', 'market_pkn', 'traderPricePkn', 'trader_price_pkn', 'lowest_price_pkn', 'price']);
      if (combined > 0) {
        ct = {
          pricePkn: combined,
          condition: '',
          language: '',
          offers: Math.max(1, Number(card?.cardtraderEligibleListingCount ?? card?.cardtrader_eligible_listing_count) || 1),
        };
      }
    }
  }
  if (ask && (!ct || ask.pricePkn <= ct.pricePkn)) return { kind: 'ask', ...ask };
  if (ct) return { kind: 'link', ...ct };
  return null;
}

/** The best open buy offer with ITS facet (PH-C051 D9), null when no bids. */
export function bidFromCard(card) {
  const pricePkn = Number(card?.bidPkn);
  const bids = Number(card?.bids) || 0;
  if (bids <= 0 || !Number.isFinite(pricePkn) || pricePkn <= 0) {
    return null;
  }
  return { pricePkn, bids, condition: CODE(card?.bidCondition), language: CODE(card?.bidLanguage) };
}

/**
 * The trend chip (PH-C051): a real non-zero move only. `facet` says whether it
 * was measured against the ask listing's own facet ('facet') or the all-facet
 * blend ('blend'), so the tooltip can be honest about which.
 */
export function trendFromCard(card) {
  const pct = Number(card?.trendPct);
  if (!Number.isFinite(pct) || pct === 0) {
    return null;
  }
  const facet = String(card?.trendFacet || '').trim().toLowerCase() === 'facet' ? 'facet' : 'blend';
  return { pct, dir: pct > 0 ? 'up' : 'down', facet };
}

/** Small facet caption: `EX · DE`, one side alone, or ''. */
export function facetLabel(condition, language) {
  return [CODE(condition), CODE(language)].filter(Boolean).join(' · ');
}

/**
 * Amount+unit for a quote figure, gated so nothing flashes before the viewer's
 * currency is known (no EUR-then-DKK flip): PKN renders immediately; local fiat
 * only once `currencyReady`. Returns null while the amount should stay hidden.
 */
export function quoteAmount(pkn, { preferPkn = false, currency = 'EUR', currencyReady = true } = {}) {
  if (preferPkn) {
    return quoteLabel(pkn, { preferPkn: true });
  }
  if (!currencyReady) {
    return null;
  }
  return quoteLabel(pkn, { preferPkn: false, currency });
}

/**
 * The Ask half of the bar (D1). `ask` present → a buyable button ("Ask × N ·
 * COND · LANG"). No ask listing → NOT a button: "Last sold X" when there is a
 * median, otherwise "No offers" (a tile is never a bare picture). Amount is the
 * currency-gated label; when it is still loading the amount is hidden.
 */
export function askHalf(card, opts) {
  const ask = askFromCard(card);
  if (ask) {
    const label = quoteAmount(ask.pricePkn, opts);
    return {
      kind: ask.kind,
      isButton: ask.kind === 'ask',
      isLink: ask.kind === 'link',
      listingId: ask.listingId || '',
      pricePkn: ask.pricePkn,
      offers: ask.offers,
      condition: ask.condition,
      language: ask.language,
      facet: facetLabel(ask.condition, ask.language),
      amount: label?.amount || '',
      code: label?.code || '',
      hasAmount: label != null,
    };
  }
  const median = medianSoldPkn(card);
  if (median != null && median > 0) {
    const label = quoteAmount(median, opts);
    return {
      kind: 'sold',
      isButton: false,
      amount: label?.amount || '',
      code: label?.code || '',
      hasAmount: label != null,
    };
  }
  return { kind: 'none', isButton: false };
}

/** Query string the Bid link carries so the desk opens the sell flow on the bid's own facet (D9). */
export function sellQuery({ condition = '', language = '' } = {}) {
  const params = new URLSearchParams({ sell: '1' });
  if (CODE(condition)) params.set('condition', CODE(condition));
  if (CODE(language)) params.set('language', CODE(language));
  return `?${params.toString()}`;
}

/**
 * Query string the CardTrader-cheapest Ask link carries so the desk opens its BUY
 * flow, preselecting that offer's facet when the tile knows it (the cache-stamped
 * link has no facet, so it opens the buy flow on the desk's default).
 */
export function buyQuery({ condition = '', language = '' } = {}) {
  const params = new URLSearchParams({ buy: '1' });
  if (CODE(condition)) params.set('condition', CODE(condition));
  if (CODE(language)) params.set('language', CODE(language));
  return `?${params.toString()}`;
}
