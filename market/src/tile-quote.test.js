import assert from 'node:assert/strict';
import test from 'node:test';
import { cheapestAvailableListing, resolveAskListing } from './cart-offer.js';
import { createAskFlow } from './cart-add.js';
import {
  askFromCard, bidFromCard, trendFromCard, facetLabel,
  quoteAmount, askHalf, sellQuery, buyQuery, medianSoldPkn, TREND_MIN_DAYS,
} from './tile-quote.js';

const listing = (id, pricePkn, condition, language, extra = {}) => ({
  id, pricePkn, condition, language, quantityAvailable: 1, graded: false, ...extra,
});

// A redirect-only CardTrader LIVE offer: not a cart uuid, never added from a tile.
const liveCt = (id, pricePkn, condition, language) => listing(id, pricePkn, condition, language, { source: 'cardtrader_live' });

// ---------------------------------------------------------------- cheapest rule

test('PH-C051 cheapestAvailableListing is the global cheapest, ignoring facet', () => {
  const rows = [
    listing('nm-en', 6.5, 'NM', 'EN'),
    listing('ex-de', 4, 'EX', 'DE'),
    listing('sp-jp', 5, 'SP', 'JP'),
  ];
  assert.equal(cheapestAvailableListing(rows).id, 'ex-de');
});

test('PH-C051 cheapestAvailableListing skips graded / out-of-stock / zero price', () => {
  const rows = [
    listing('graded', 1, 'NM', 'EN', { graded: true }),
    listing('oos', 2, 'NM', 'EN', { quantityAvailable: 0 }),
    listing('free', 0, 'NM', 'EN'),
    listing('ok', 7, 'EX', 'FR'),
  ];
  assert.equal(cheapestAvailableListing(rows).id, 'ok');
});

// ---------------------------------------------------------------- D1 click cases

test('PH-C051 D1 case 1: tile showed the cheapest EX/DE → the click adds THAT listing, not English NM', () => {
  const rows = [listing('nm-en', 6.5, 'NM', 'EN'), listing('ex-de', 4, 'EX', 'DE')];
  const ask = { askListingId: 'ex-de', askPricePkn: 4 };
  const res = resolveAskListing(ask, rows);
  assert.equal(res.status, 'add');
  assert.equal(res.listing.id, 'ex-de');
});

test('PH-C051 D1 case 2: the shown listing vanished → nothing added, bar updates to the new cheapest', () => {
  const rows = [listing('nm-en', 6.5, 'NM', 'EN')];
  const ask = { askListingId: 'ex-de', askPricePkn: 4 };
  const res = resolveAskListing(ask, rows);
  assert.equal(res.status, 'changed');
  assert.equal(res.listing.id, 'nm-en');
  assert.equal(res.pkn, 6.5);
});

test('PH-C051 D1: the shown listing repriced → changed, not added', () => {
  const rows = [listing('ex-de', 5, 'EX', 'DE')];
  const ask = { askListingId: 'ex-de', askPricePkn: 4 };
  assert.equal(resolveAskListing(ask, rows).status, 'changed');
});

test('PH-C051 D1 case 3: nothing buyable at all → gone', () => {
  assert.deepEqual(resolveAskListing({ askListingId: 'x', askPricePkn: 4 }, []), { status: 'gone', listing: null, pkn: null });
  assert.equal(resolveAskListing({ askListingId: 'x', askPricePkn: 4 }, [listing('g', 1, 'NM', 'EN', { graded: true })]).status, 'gone');
});

// ---------------------------------------------------------------- D2 + D3 flow

test('PH-C051 D2: add path calls onAdd once with the shown listing as a cart item', async () => {
  const added = [];
  const flow = createAskFlow({
    fetch: async () => ({ listings: [listing('ex-de', 4, 'EX', 'DE'), listing('nm-en', 6.5, 'NM', 'EN')] }),
    onAdd: (item) => added.push(item),
  });
  const res = await flow.run({ id: '42', name: 'Charizard', askListingId: 'ex-de', askPricePkn: 4 });
  assert.equal(res.status, 'add');
  assert.equal(added.length, 1);
  assert.equal(added[0].listingId, 'ex-de');
  assert.equal(added[0].pricePkn, 4);
});

test('PH-C051 D2: gone / changed paths add nothing', async () => {
  const added = [];
  const flow = createAskFlow({
    fetch: async () => ({ listings: [listing('nm-en', 6.5, 'NM', 'EN')] }),
    onAdd: (item) => added.push(item),
  });
  const res = await flow.run({ id: '42', askListingId: 'ex-de', askPricePkn: 4 });
  assert.equal(res.status, 'changed');
  assert.equal(added.length, 0);
});

test('PH-C051 D3: a second click during an in-flight request is a no-op', async () => {
  let calls = 0;
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const flow = createAskFlow({
    fetch: async () => { calls += 1; await gate; return { listings: [listing('ex-de', 4, 'EX', 'DE')] }; },
    onAdd: () => {},
  });
  const first = flow.run({ id: '42', askListingId: 'ex-de', askPricePkn: 4 });
  assert.equal(flow.isBusy(), true);
  const second = await flow.run({ id: '42', askListingId: 'ex-de', askPricePkn: 4 });
  assert.equal(second.status, 'busy');
  release();
  await first;
  assert.equal(flow.isBusy(), false);
  assert.equal(calls, 1);
});

test('PH-C051 D3: after a request settles, a later click runs again', async () => {
  const flow = createAskFlow({ fetch: async () => ({ listings: [listing('ex-de', 4, 'EX', 'DE')] }) });
  await flow.run({ id: '1', askListingId: 'ex-de', askPricePkn: 4 });
  assert.equal(flow.isBusy(), false);
  assert.equal((await flow.run({ id: '1', askListingId: 'ex-de', askPricePkn: 4 })).status, 'add');
});

// ---------------------------------------------------------------- payload readers

test('PH-C051 askFromCard needs both an id and a positive price', () => {
  assert.equal(askFromCard({ askListingId: 'a', askPricePkn: 4 }).listingId, 'a');
  assert.equal(askFromCard({ askPricePkn: 4 }), null);
  assert.equal(askFromCard({ askListingId: 'a', askPricePkn: 0 }), null);
});

test('PH-C051 bidFromCard needs bids and a price, keeps its facet', () => {
  const bid = bidFromCard({ bidPkn: 9, bids: 3, bidCondition: 'nm', bidLanguage: 'en' });
  assert.deepEqual(bid, { pricePkn: 9, bids: 3, condition: 'NM', language: 'EN' });
  assert.equal(bidFromCard({ bidPkn: 9, bids: 0 }), null);
});

test('PH-C051 trendFromCard only reports a real move and says which facet', () => {
  const enough = { trendRecentDays: 6, trendBaselineDays: 5, trendFacet: '30d:NM:JP' };
  assert.equal(trendFromCard({ trendPct: 0, ...enough }), null);
  assert.equal(trendFromCard({ trendPct: NaN, ...enough }), null);
  assert.equal(trendFromCard({ trendPct: 'x', ...enough }), null);
  assert.deepEqual(trendFromCard({ trendPct: -4.2, ...enough }), {
    pct: -4.2, dir: 'down', windowDays: 30, condition: 'NM', language: 'JP',
    label: 'NM JP', recentDays: 6, baselineDays: 5,
  });
});

test('PH-C051 trendFromCard needs TREND_MIN_DAYS sold days in EACH window', () => {
  // The producer applies the same rule (scripts/sync-marketplace-rails.py); the
  // tile re-checks it, so a thin or unverifiable figure draws no badge.
  const n = TREND_MIN_DAYS;
  assert.equal(n, 2);
  assert.deepEqual(
    trendFromCard({ trendPct: 4, trendFacet: '30d:NM:EN', trendRecentDays: n, trendBaselineDays: n }),
    { pct: 4, dir: 'up', windowDays: 30, condition: 'NM', language: 'EN',
      label: 'NM EN', recentDays: n, baselineDays: n },
    'exactly the minimum in both windows is enough',
  );
  assert.equal(trendFromCard({ trendPct: 4, trendFacet: '30d:NM:EN', trendRecentDays: n - 1, trendBaselineDays: n }), null);
  assert.equal(trendFromCard({ trendPct: 4, trendFacet: '30d:NM:EN', trendRecentDays: n, trendBaselineDays: n - 1 }), null);
  assert.equal(trendFromCard({ trendPct: -4, trendFacet: '30d:NM:ZH', trendRecentDays: 40, trendBaselineDays: 40 }).dir, 'down');
});

test('the chip labels the facet it measured: near mint by language, or all', () => {
  const enough = { trendRecentDays: 6, trendBaselineDays: 5 };
  const labels = { '30d:NM:EN': 'NM EN', '30d:NM:JP': 'NM JP', '30d:NM:ZH': 'NM ZH', '30d:ALL': 'All' };
  for (const [trendFacet, label] of Object.entries(labels)) {
    const trend = trendFromCard({ trendPct: 12.5, ...enough, trendFacet });
    assert.equal(trend.label, label, `${trendFacet} is shown as ${label}`);
    assert.equal(trend.condition, label === 'All' ? 'ALL' : 'NM');
    // The pooled figure claims no language; a near-mint one names its own.
    assert.equal(trend.language, label === 'All' ? null : label.slice(3));
  }
  // The all-conditions scope is still the last month, never a different window.
  assert.equal(trendFromCard({ trendPct: 12.5, ...enough, trendFacet: '30d:ALL' }).windowDays, 30);
});

test('trendFromCard measures only a 30-day near-mint facet or the all-conditions one', () => {
  const enough = { trendRecentDays: 6, trendBaselineDays: 5 };
  // The old vocabulary, another window and any other scope say nothing about what
  // was measured, so they draw no chip.
  for (const trendFacet of [
    'blend', 'facet', '', undefined, '7d:NM:EN', '30d:SP:EN', '30d:NM:IT', '30d:NM:', 'x',
    '7d:ALL', 'ALL', '30d:ALL:EN', '30D:NM', 'all',
  ]) {
    assert.equal(
      trendFromCard({ trendPct: 12.5, ...enough, trendFacet }),
      null,
      `${trendFacet} is not a monthly facet the producer stamps`,
    );
  }
  // The stamped facet is lower case; case is not a reason to drop a chip.
  assert.equal(trendFromCard({ trendPct: 2, ...enough, trendFacet: ' 30d:nm:jp ' }).language, 'JP');
  assert.equal(trendFromCard({ trendPct: 2, ...enough, trendFacet: '30D:NM:zh' }).language, 'ZH');
  assert.equal(trendFromCard({ trendPct: 2, ...enough, trendFacet: ' 30d:all ' }).label, 'All');
});

test('PH-C051 trendFromCard fails closed when the evidence is absent', () => {
  // A payload stamped before the day counts existed (or by a run whose trend read
  // failed) carries a percentage and no proof: nothing is shown, never a stale %.
  assert.equal(trendFromCard({ trendPct: 12.5 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendRecentDays: 9, trendBaselineDays: 9 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendFacet: '30d:NM:EN', trendRecentDays: 9 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendFacet: '30d:NM:EN', trendBaselineDays: 9 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendFacet: '30d:NM:EN', trendRecentDays: 0, trendBaselineDays: 0 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendFacet: '30d:NM:EN', trendRecentDays: 'x', trendBaselineDays: 6 }), null);
  assert.equal(trendFromCard({ trendPct: 12.5, trendFacet: '30d:NM:EN', trendRecentDays: 5.5, trendBaselineDays: 6 }), null);
});

test('PH-C051 facetLabel + medianSoldPkn', () => {
  assert.equal(facetLabel('EX', 'de'), 'EX · DE');
  assert.equal(facetLabel('', 'EN'), 'EN');
  assert.equal(facetLabel('', ''), '');
  assert.equal(medianSoldPkn({ medianSoldEur: 0.02 }), 4);
});

// ---------------------------------------------------------------- labels + gates

test('PH-C051 quoteAmount hides local fiat until currency is ready, never PKN', () => {
  assert.equal(quoteAmount(100, { preferPkn: false, currency: 'EUR', currencyReady: false }), null);
  assert.equal(quoteAmount(100, { preferPkn: true, currencyReady: false }).code, 'PKN');
  assert.equal(quoteAmount(100, { preferPkn: false, currency: 'EUR', currencyReady: true }).code, 'EUR');
});

test('PH-C051 askHalf: a real listing is a button with facet, a bare median is not a button', () => {
  const ask = askHalf(
    { askListingId: 'ex-de', askPricePkn: 4, askCondition: 'EX', askLanguage: 'DE', offers: 12 },
    { preferPkn: true },
  );
  assert.equal(ask.kind, 'ask');
  assert.equal(ask.isButton, true);
  assert.equal(ask.facet, 'EX · DE');
  assert.equal(ask.offers, 12);
  assert.equal(ask.code, 'PKN');

  const sold = askHalf({ medianSoldEur: 0.02 }, { preferPkn: true });
  assert.equal(sold.kind, 'sold');
  assert.equal(sold.isButton, false);
  assert.equal(sold.amount, '4');

  assert.equal(askHalf({}, { preferPkn: true }).kind, 'none');
});

test('PH-C051 sellQuery carries the bid facet (D9)', () => {
  assert.equal(sellQuery({ condition: 'NM', language: 'EN' }), '?sell=1&condition=NM&language=EN');
  assert.equal(sellQuery({}), '?sell=1');
  assert.equal(sellQuery({ language: 'en' }), '?sell=1&language=EN');
});

// ------------------------------------------------ Ask universe: cart-addable vs link

test('PH-C051 Ask: a card with ONLY CardTrader-live offers is a link, not a button or Last sold', () => {
  const rows = [liveCt('cardtrader:live:c1', 5, 'NM', 'EN'), liveCt('cardtrader:live:c2', 7, 'LP', 'EN')];
  const ask = askFromCard({ offers: rows });
  assert.equal(ask.kind, 'link');
  assert.equal(ask.pricePkn, 5);
  assert.equal(ask.offers, 2);
  const view = askHalf({ offers: rows }, { preferPkn: true });
  assert.equal(view.isButton, false, 'a live-CT ask is never an add button');
  assert.equal(view.isLink, true);
  assert.equal(view.kind, 'link', 'never "Last sold" when a CardTrader price exists');
});

test('PH-C051 Ask: a cheaper native listing is an add button (seller-import counts as native)', () => {
  const rows = [
    listing('nat-1', 4, 'NM', 'EN', { source: 'pokoin' }),
    listing('ct-imp', 6, 'NM', 'EN', { source: 'cardtrader_seller_import' }),
    liveCt('cardtrader:live:c1', 8, 'NM', 'EN'),
  ];
  const ask = askFromCard({ offers: rows });
  assert.equal(ask.kind, 'ask');
  assert.equal(ask.listingId, 'nat-1');
  assert.equal(ask.pricePkn, 4);
  assert.equal(ask.offers, 2, '× n counts the cart-addable universe (nat + seller-import), not the live CT');
});

test('PH-C051 Ask: a cheaper CardTrader-live offer becomes a link at its price and facet', () => {
  const rows = [
    listing('nat-1', 10, 'EX', 'DE', { source: 'pokoin' }),
    liveCt('cardtrader:live:c1', 6, 'NM', 'EN'),
  ];
  const ask = askFromCard({ offers: rows });
  assert.equal(ask.kind, 'link');
  assert.equal(ask.pricePkn, 6, 'shows the cheaper CardTrader price, not the native one');
  assert.equal(ask.condition, 'NM');
  assert.equal(ask.language, 'EN');
  const view = askHalf({ offers: rows }, { preferPkn: true });
  assert.equal(view.facet, 'NM · EN', 'the link carries that offer facet');
});

test('PH-C051 Ask: a non-Pokémon card still gets a quote', () => {
  const ask = askFromCard({ game: 'magic', askListingId: 'mtg-1', askPricePkn: 3, askCondition: 'NM', askLanguage: 'EN', offers: 4 });
  assert.equal(ask.kind, 'ask');
  assert.equal(ask.listingId, 'mtg-1');
  assert.equal(ask.offers, 4);
  assert.equal(askHalf({ game: 'yugioh', askListingId: 'y-1', askPricePkn: 12, offers: 1 }, { preferPkn: true }).isButton, true);
});

test('PH-C051 Ask: a stamped rail never borrows a median or market price for the Ask (N1)', () => {
  // A card with only a combined `price` / market figure and no real listing is NOT
  // an Ask: no askListingId, no askLink → null → askHalf renders "Last sold"/"none".
  const onlyMarket = { price: 5, cardtraderEligibleListingCount: 3, medianSoldEur: 0.02 };
  assert.equal(askFromCard(onlyMarket), null);
  assert.equal(askHalf(onlyMarket, { preferPkn: true }).kind, 'sold');
  assert.equal(askHalf(onlyMarket, { preferPkn: true }).isButton, false);
  // A payload carrying none of the view's fields → No offers.
  assert.equal(askFromCard({}), null);
  assert.equal(askHalf({}, { preferPkn: true }).kind, 'none');
  // A live addable ask wins even when a (possibly stale) nightly price is lower.
  assert.equal(askFromCard({ askListingId: 'nat-1', askPricePkn: 9, offers: 1, price: 5 }).kind, 'ask');
  assert.equal(askFromCard({ askListingId: 'nat-1', askPricePkn: 5, offers: 1, price: 8 }).kind, 'ask');
});

test('PH-C051 Ask: a stamped CardTrader link needs its own price, and a facet to be a link (N1/Also)', () => {
  // An explicit stamped ask link WITH a facet → a real buy link.
  const linked = askFromCard({
    askLinkPricePkn: 6, askLinkCondition: 'NM', askLinkLanguage: 'EN', askLinkOffers: 3,
  });
  assert.equal(linked.kind, 'link');
  assert.equal(linked.pricePkn, 6);
  assert.equal(linked.facet, 'NM · EN');
  // A stamped ask link WITHOUT a facet → text, not a link ("buy=1 alone only
  // lands on the card page"), rendered as "CardTrader".
  const bare = askFromCard({ askLinkPricePkn: 6, askLinkOffers: 3 });
  assert.equal(bare.kind, 'cardtrader');
  assert.equal(askHalf({ askLinkPricePkn: 6, askLinkOffers: 3 }, { preferPkn: true }).isLink, false);
  // The lower real addable ask still wins over a stamped link.
  assert.equal(askFromCard({ askListingId: 'n', askPricePkn: 4, offers: 1, askLinkPricePkn: 6, askLinkCondition: 'NM' }).kind, 'ask');
});

test('PH-C051 Ask: a live CardTrader offer with no facet is text, not a link (Also)', () => {
  const rows = [{ id: 'cardtrader:live:c1', pricePkn: 5, source: 'cardtrader_live' }];
  const ask = askFromCard({ offers: rows });
  assert.equal(ask.kind, 'cardtrader');
  assert.equal(ask.pricePkn, 5);
  const view = askHalf({ offers: rows }, { preferPkn: true });
  assert.equal(view.isButton, false);
  assert.equal(view.isLink, false);
});

test('PH-C051 Ask: a reserve-only listing is never the ask (N3 client)', () => {
  const reserve = listing('r-1', 3, 'NM', 'EN', { reserveAvailable: true });
  // Only a reserve listing → nothing addable → no ask (falls to sold / none).
  assert.equal(askFromCard({ offers: [reserve] }), null);
  // A reserve plus a real listing → the button is the real one, not the reserve.
  const ask = askFromCard({ offers: [reserve, listing('n-1', 8, 'NM', 'EN')] });
  assert.equal(ask.kind, 'ask');
  assert.equal(ask.listingId, 'n-1');
});

test('PH-C051 buyQuery opens the desk buy flow with the facet when known', () => {
  assert.equal(buyQuery({}), '?buy=1');
  assert.equal(buyQuery({ condition: 'NM', language: 'EN' }), '?buy=1&condition=NM&language=EN');
  assert.equal(buyQuery({ language: 'de' }), '?buy=1&language=DE');
});
