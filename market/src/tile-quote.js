import { quoteLabel, pknFromEur } from './pkn.js';
import { availableForAsk, cheapestAvailableListing } from './cart-offer.js';

const CODE = (value) => String(value || '').trim().toUpperCase();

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
 * The ONE ask the tile shows (PH-C051), drawn ONLY from a real listing — never
 * from a median or a combined market price (N1).
 *
 *   'ask'  → a cart-addable listing the button adds by id: the cheapest of the
 *            live merged offers when the card carries them, else the server-
 *            stamped ask (an `askListingId` with `askPricePkn > 0`). Its facet is
 *            the concrete listing's condition + language.
 *   'link' → a cheaper CardTrader offer a buyer can only reach by redirect, whose
 *            facet is known. The tile links to the desk buy flow at that price.
 *   'cardtrader' → the same cheaper CardTrader price but WITHOUT a known facet.
 *            "buy=1 alone only lands on the card page", so it is not a link: the
 *            tile shows the figure as text labelled "CardTrader" (N1/Also).
 *   null   → nothing buyable or linkable; the Ask half becomes sold / none.
 *
 * The card-page primary buy is a uuid of marketplace_user_listings
 * (crates/commerce/src/handlers/orders.rs), so a listing outside that table —
 * a CardTrader-live offer — cannot be added by id, only linked or shown. A card
 * with no listing and only a median returns null here; `askHalf` then renders it
 * as "Last sold", never as an Ask.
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
    // The cheapest redirect-only CardTrader LIVE offer, with its own facet.
    const live = cheapestRow(offers.filter(isCardtraderLive));
    if (live) ct = live;
  } else {
    // Stamped rail: the button needs a REAL addable listing — its id and a
    // positive price. A combined `price` / market figure is never the ask.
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
    // A stamped tile has no live merged offers, so the only honest link it can
    // draw is an explicitly stamped CardTrader ask link carrying its own live
    // price and facet — never the nightly combined `price` (which can lag a
    // removed row and would promise a stale figure). Absent those, no link.
    const linkPrice = Number(card?.askLinkPricePkn ?? card?.ask_link_price_pkn);
    if (Number.isFinite(linkPrice) && linkPrice > 0) {
      ct = {
        pricePkn: linkPrice,
        condition: CODE(card?.askLinkCondition ?? card?.ask_link_condition),
        language: CODE(card?.askLinkLanguage ?? card?.ask_link_language),
        offers: Math.max(1, Number(card?.askLinkOffers ?? card?.ask_link_offers) || 1),
      };
    }
  }
  if (ask && ask.pricePkn > 0 && (!ct || ask.pricePkn <= ct.pricePkn)) return { kind: 'ask', ...ask };
  if (ct && ct.pricePkn > 0) {
    const facet = facetLabel(ct.condition, ct.language);
    return facet ? { kind: 'link', ...ct, facet } : { kind: 'cardtrader', ...ct, facet };
  }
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
 * The trend chip (PH-C051): a real non-zero move measured over enough data.
 *
 * It measures ONE printing facet — near mint, in the card's own language — over a
 * 30-day month against the month before. A card with no near-mint market in those
 * languages falls back to the same month measured over every condition and language
 * together, and `trendFacet` says which of the two it is (`30d:NM:EN`, `30d:NM:JP`,
 * `30d:NM:ZH`, `30d:ALL`). The returned `label` is that facet in words, so the chip
 * never looks like a near-mint figure when it is the pooled one. A payload stamped by
 * the older all-conditions WEEKLY rule (no facet, or `blend` / `facet`) still draws no
 * chip: the tile shows a figure only when it can say what it was measured on.
 *
 * The figure is only shown with its own evidence: TREND_MIN_DAYS DISTINCT positive
 * sale days in EACH 30-day window, carried beside the percentage by the producer
 * (scripts/sync-marketplace-rails.py, the one place the rule is computed). Both counts
 * must be present and clear the bar, so a payload stamped by an older, looser rule — or
 * by a run whose trend read failed — draws no badge instead of a stale or thin
 * percentage.
 */
export const TREND_MIN_DAYS = 2;

const TREND_WINDOW_DAYS = 30;
const TREND_CONDITION = 'NM';
const TREND_FALLBACK_CONDITION = 'ALL';
/** The near-mint facets the producer stamps, mapped to the language they measured. */
const TREND_NEAR_MINT_FACETS = { '30D:NM:EN': 'EN', '30D:NM:JP': 'JP', '30D:NM:ZH': 'ZH' };
/** The pooled facet: every condition and every language, so no language is claimed. */
const TREND_FALLBACK_FACET = '30D:ALL';

export function trendFromCard(card) {
  const pct = Number(card?.trendPct);
  if (!Number.isFinite(pct) || pct === 0) {
    return null;
  }
  const recentDays = Number(card?.trendRecentDays);
  const baselineDays = Number(card?.trendBaselineDays);
  if (!Number.isInteger(recentDays) || recentDays < TREND_MIN_DAYS) {
    return null;
  }
  if (!Number.isInteger(baselineDays) || baselineDays < TREND_MIN_DAYS) {
    return null;
  }
  const facet = CODE(card?.trendFacet);
  const language = TREND_NEAR_MINT_FACETS[facet] || null;
  if (!language && facet !== TREND_FALLBACK_FACET) {
    return null;
  }
  return {
    pct,
    dir: pct > 0 ? 'up' : 'down',
    windowDays: TREND_WINDOW_DAYS,
    condition: language ? TREND_CONDITION : TREND_FALLBACK_CONDITION,
    language,
    label: language ? `${TREND_CONDITION} ${language}` : 'All',
    recentDays,
    baselineDays,
  };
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
 * The Ask half of the bar (D1). kind 'ask' → a buyable button ("Ask × N ·
 * COND · LANG"); kind 'link' → a CardTrader redirect link at that price/facet;
 * kind 'cardtrader' → the same price shown as text labelled "CardTrader" (no
 * facet to carry). None of those come from a median. With no listing at all the
 * half is not a button: "Last sold X" when there is a median, otherwise
 * "No offers" (a tile is never a bare picture). Amount is the currency-gated
 * label; when it is still loading the amount is hidden.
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
