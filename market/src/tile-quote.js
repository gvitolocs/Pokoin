import { quoteLabel, pknFromEur } from './pkn.js';

const CODE = (value) => String(value || '').trim().toUpperCase();

/** The median sold price in PKN, or null — the value a tile shows with no ask. */
export function medianSoldPkn(card) {
  return pknFromEur(card?.medianSoldEur ?? card?.median_sold_eur);
}

/**
 * The ONE concrete ask listing the tile shows and adds (PH-C051 D1): taken
 * straight from the server payload so the price on the tile IS the price of
 * the listing the button buys. null when the card has no buyable listing.
 */
export function askFromCard(card) {
  const listingId = String(card?.askListingId || '');
  const pricePkn = Number(card?.askPricePkn);
  if (!listingId || !Number.isFinite(pricePkn) || pricePkn <= 0) {
    return null;
  }
  return {
    listingId,
    pricePkn,
    condition: CODE(card?.askCondition),
    language: CODE(card?.askLanguage),
    offers: Math.max(1, Number(card?.offers) || 1),
  };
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
      kind: 'ask',
      isButton: true,
      listingId: ask.listingId,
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
