import assert from 'node:assert/strict';
import test from 'node:test';
import { HOME_RAIL, mergeHomeRail } from './lists.js';

test('HOME_RAIL maps the three homepage carousels to dedicated paths', () => {
  assert.equal(HOME_RAIL.newCards.path, '/api/marketplace-home/new-cards');
  assert.equal(HOME_RAIL.bestSellers.path, '/api/marketplace-home/best-sellers');
  assert.equal(HOME_RAIL.spotlight.path, '/api/marketplace-home/spotlight');
  assert.equal(HOME_RAIL.newCards.legacyId, 'new_cards');
  assert.equal(HOME_RAIL.bestSellers.legacyId, 'best_sellers');
  assert.equal(HOME_RAIL.spotlight.legacyId, 'featured');
  assert.equal(HOME_RAIL.spotlight.sectionKey, 'featuredIds');
});

test('mergeHomeRail paints one rail without wiping the others', () => {
  const first = mergeHomeRail(null, {
    sectionKey: 'newArrivalIds',
    limit: 20,
    cards: [
      { id: '1', name: 'A', set: 'Storm Emeralda', card_number: '1/10', productType: 'card', itemKind: 'single' },
    ],
  });
  assert.deepEqual(first.sections.newArrivalIds, ['1']);
  assert.equal(first.cards.length, 1);

  const second = mergeHomeRail(first, {
    sectionKey: 'bestSellerIds',
    limit: 12,
    cards: [
      { id: '2', name: 'B', set: 'Surging Sparks', card_number: '2/10', productType: 'card', itemKind: 'single' },
    ],
  });
  assert.deepEqual(second.sections.newArrivalIds, ['1']);
  assert.deepEqual(second.sections.bestSellerIds, ['2']);
  assert.equal(second.cards.length, 2);
});

const railCard = (overrides = {}) => ({
  id: '1',
  name: 'A',
  set: 'Storm Emeralda',
  card_number: '1/10',
  productType: 'card',
  itemKind: 'single',
  ...overrides,
});

test('mergeHomeRail clears a cached trend when the fresh rail card has none', () => {
  const cached = mergeHomeRail(null, {
    sectionKey: 'bestSellerIds',
    limit: 12,
    cards: [railCard({
      price: 100,
      trendPct: 12.5,
      trendRecentDays: 7,
      trendBaselineDays: 5,
      trendFacet: '30d:NM:EN',
    })],
  });
  assert.equal(cached.cards.find((card) => card.id === '1').trendPct, 12.5);

  const fresh = mergeHomeRail(cached, {
    sectionKey: 'bestSellerIds',
    limit: 12,
    cards: [railCard()],
  });
  const card = fresh.cards.find((row) => row.id === '1');
  for (const field of ['trendPct', 'trendRecentDays', 'trendBaselineDays', 'trendFacet']) {
    assert.equal(field in card, false);
  }
  assert.equal(card.price, 100);
});

test('mergeHomeRail replaces cached trend evidence with a fresh subset', () => {
  const cached = mergeHomeRail(null, {
    sectionKey: 'bestSellerIds',
    limit: 12,
    cards: [railCard({
      trendPct: 12,
      trendRecentDays: 7,
      trendBaselineDays: 5,
      trendFacet: '30d:NM:EN',
    })],
  });

  const fresh = mergeHomeRail(cached, {
    sectionKey: 'bestSellerIds',
    limit: 12,
    cards: [railCard({ trendPct: -3, trendFacet: '30d:NM:JP' })],
  });
  const card = fresh.cards.find((row) => row.id === '1');
  assert.equal(card.name, 'A');
  assert.equal(card.trendPct, -3);
  assert.equal(card.trendFacet, '30d:NM:JP');
  assert.equal('trendRecentDays' in card, false);
  assert.equal('trendBaselineDays' in card, false);
});
