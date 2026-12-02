import assert from 'node:assert/strict';
import test from 'node:test';
import { cheapestAvailableListing, resolveAskListing } from './cart-offer.js';
import { createAskFlow } from './cart-add.js';
import {
  askFromCard, bidFromCard, trendFromCard, facetLabel,
  quoteAmount, askHalf, sellQuery, medianSoldPkn,
} from './tile-quote.js';

const listing = (id, pricePkn, condition, language, extra = {}) => ({
  id, pricePkn, condition, language, quantityAvailable: 1, graded: false, ...extra,
});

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
  assert.equal(trendFromCard({ trendPct: 0 }), null);
  assert.equal(trendFromCard({ trendPct: NaN }), null);
  assert.deepEqual(trendFromCard({ trendPct: -4.2, trendFacet: 'facet' }), { pct: -4.2, dir: 'down', facet: 'facet' });
  assert.equal(trendFromCard({ trendPct: 3, trendFacet: '' }).facet, 'blend');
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
