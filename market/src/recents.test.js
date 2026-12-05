import assert from 'node:assert/strict';
import test from 'node:test';
import {
  RECENT_KEY,
  RECENT_MAX,
  RECENT_TILES_KEY,
  clearLegacyUnscopedRecents,
  clearRecentTileMemory,
  forgetLocalCardId,
  peekRecentTile,
  readRecentCardIds,
  readRecentTiles,
  recentIdsKey,
  recentTilesKey,
  rememberLocalCardId,
  replaceLocalRecentIds,
  writeLocalIds,
} from './recents-storage.js';

function memoryStorage(start = {}, { failWrites } = {}) {
  const data = { ...start };
  let remainingFails = failWrites || 0;
  return {
    get length() {
      return Object.keys(data).length;
    },
    key(index) {
      return Object.keys(data)[index] || null;
    },
    getItem(key) {
      return Object.prototype.hasOwnProperty.call(data, key) ? data[key] : null;
    },
    setItem(key, value) {
      if (remainingFails > 0) {
        remainingFails -= 1;
        const error = new Error("Failed to execute 'setItem' on 'Storage': quota");
        error.name = 'QuotaExceededError';
        throw error;
      }
      data[key] = String(value);
    },
    removeItem(key) {
      delete data[key];
    },
  };
}

test('quota on recents drops desk caches and still saves ids and compact tiles', () => {
  clearRecentTileMemory();
  const local = memoryStorage({
    [recentTilesKey('pokemon')]: '{"504094":{"id":"504094","name":"Victini","gridImageUrl":"x"}}',
    'pokoin.cardPage.v1.en:1': '{"card":{"id":"1"}}',
    'pokoin.cardSales.v12.1': '{"series":[]}',
  }, { failWrites: 1 });
  globalThis.localStorage = local;
  globalThis.sessionStorage = memoryStorage();
  rememberLocalCardId('504094', 'pokemon');
  assert.deepEqual(readRecentCardIds('pokemon'), ['504094']);
  assert.equal(JSON.parse(local.getItem(recentTilesKey('pokemon')) || '{}')['504094'].name, 'Victini');
  assert.equal(local.getItem('pokoin.cardPage.v1.en:1'), null);
});

test('legacy unscoped tile dump does not seed any game history', () => {
  clearRecentTileMemory();
  const local = memoryStorage({
    [RECENT_TILES_KEY]: JSON.stringify({
      504094: { id: '504094', name: 'Victini', gridImageUrl: 'x' },
      790994: { id: '790994', name: 'Charizard', gridImageUrl: 'y' },
    }),
    [RECENT_KEY]: JSON.stringify(['504094', '790994']),
  });
  globalThis.localStorage = local;
  globalThis.sessionStorage = memoryStorage();
  assert.deepEqual(readRecentCardIds('pokemon'), []);
  assert.deepEqual(readRecentCardIds('riftbound'), []);
  assert.deepEqual(readRecentTiles('pokemon'), []);
});

test('compact tiles persist in localStorage for the next visit', () => {
  clearRecentTileMemory();
  const local = memoryStorage();
  const session = memoryStorage();
  globalThis.localStorage = local;
  globalThis.sessionStorage = session;
  rememberLocalCardId({
    id: '504094',
    name: 'Victini',
    set: 'BW Promos',
    number: 'BW-P 234',
    gridImageUrl: '/card-images/504094_victini.jpg',
  }, 'pokemon');
  assert.deepEqual(JSON.parse(local.getItem(recentIdsKey('pokemon')) || '[]'), ['504094']);
  assert.equal(JSON.parse(local.getItem(recentTilesKey('pokemon')) || '{}')['504094'].name, 'Victini');
  assert.equal(JSON.parse(session.getItem(`pokoin.recentCardTiles.session.pokemon`) || '{}')['504094'].name, 'Victini');
  clearRecentTileMemory('pokemon');
  globalThis.sessionStorage = memoryStorage();
  assert.equal(readRecentTiles('pokemon')[0].name, 'Victini');
  assert.equal(peekRecentTile('504094', 'pokemon').name, 'Victini');
});

test('pokemon and riftbound local histories stay isolated', () => {
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  rememberLocalCardId({ id: '504094', name: 'Victini', gridImageUrl: 'x' }, 'pokemon');
  rememberLocalCardId({ id: '723286', name: 'Ahri', gridImageUrl: 'y' }, 'riftbound');
  rememberLocalCardId({ id: '111', name: 'Luffy', gridImageUrl: 'z' }, 'one_piece');

  assert.deepEqual(readRecentCardIds('pokemon'), ['504094']);
  assert.deepEqual(readRecentCardIds('riftbound'), ['723286']);
  assert.deepEqual(readRecentCardIds('one_piece'), ['111']);
  assert.equal(readRecentTiles('riftbound')[0].name, 'Ahri');
  assert.equal(peekRecentTile('504094', 'riftbound'), null);
  assert.equal(peekRecentTile('723286', 'pokemon'), null);
});

test('re-viewing a card moves it to the front without duplicates', () => {
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  writeLocalIds(['111', '222', '333'], 'riftbound');
  rememberLocalCardId('222', 'riftbound');
  assert.deepEqual(readRecentCardIds('riftbound'), ['222', '111', '333']);
});

test('history stays capped at RECENT_MAX per game', () => {
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  const ids = Array.from({ length: RECENT_MAX }, (_, i) => String(1000 + i));
  writeLocalIds(ids, 'one_piece');
  rememberLocalCardId('999999', 'one_piece');
  const next = readRecentCardIds('one_piece');
  assert.equal(next.length, RECENT_MAX);
  assert.equal(next[0], '999999');
  assert.ok(!next.includes('1023'));
});

test('unscoped legacy keys are cleared and never seed game history', () => {
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage({
    [RECENT_KEY]: JSON.stringify(['504094', '790994']),
    [RECENT_TILES_KEY]: JSON.stringify({
      504094: { id: '504094', name: 'Victini', gridImageUrl: 'x' },
    }),
  });
  globalThis.sessionStorage = memoryStorage();
  assert.deepEqual(readRecentCardIds('riftbound'), []);
  assert.deepEqual(readRecentTiles('riftbound'), []);
  assert.deepEqual(readRecentCardIds('pokemon'), []);
  assert.deepEqual(readRecentTiles('pokemon'), []);
});

test('forgetLocalCardId removes a wrong-game id from scoped history', () => {
  clearRecentTileMemory();
  clearLegacyUnscopedRecents();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  rememberLocalCardId({ id: '816620', name: 'Charlotte Smoothie', set: 'OP-17', gridImageUrl: 'x' }, 'riftbound');
  rememberLocalCardId({ id: '723286', name: 'Ahri', gridImageUrl: 'y' }, 'riftbound');
  forgetLocalCardId('816620', 'riftbound');
  assert.deepEqual(readRecentCardIds('riftbound'), ['723286']);
  assert.equal(peekRecentTile('816620', 'riftbound'), null);
});

test('a compact recent keeps the tile quote the rail reads', async () => {
  const { askHalf, bidFromCard } = await import('./tile-quote.js');
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  rememberLocalCardId({
    id: '220354',
    name: 'Marill',
    set: 'Aquapolis',
    number: '53/147',
    price: 518,
    askListingId: '3f6b1a2e-0d4c-4b1a-9c2f-1e5a7c9d0b21',
    askPricePkn: 896,
    askCondition: 'NM',
    askLanguage: 'EN',
    offers: 2,
    bidPkn: 640,
    bids: 1,
    bidCondition: 'NM',
    bidLanguage: 'EN',
  }, 'pokemon');
  // The rail reads this back out of localStorage (parseTileMap re-compacts it).
  const tile = readRecentTiles('pokemon')[0];
  assert.equal(tile.askListingId, '3f6b1a2e-0d4c-4b1a-9c2f-1e5a7c9d0b21');
  assert.equal(tile.askPricePkn, 896);
  assert.equal(tile.askCondition, 'NM');
  assert.equal(tile.offers, 2);
  assert.equal(tile.bidPkn, 640);
  assert.equal(tile.bids, 1);
  // Same bar the search-result tile of this card paints, not "No offers".
  const ask = askHalf(tile, { preferPkn: true });
  assert.equal(ask.kind, 'ask');
  assert.equal(ask.pricePkn, 896);
  assert.equal(ask.offers, 2);
  assert.equal(bidFromCard(tile).pricePkn, 640);
});

test('a recent row that never carried the quote does not clear a stored ask', () => {
  clearRecentTileMemory();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  rememberLocalCardId({
    id: '220354', name: 'Marill', price: 518,
    askListingId: 'l-1', askPricePkn: 896, askCondition: 'NM', askLanguage: 'EN', offers: 2, bids: 0,
  }, 'pokemon');
  // A card-page / desk row with no quote keys is not an answer about listings.
  rememberLocalCardId({ id: '220354', name: 'Marill', set: 'Aquapolis' }, 'pokemon');
  const tile = readRecentTiles('pokemon')[0];
  assert.equal(tile.askListingId, 'l-1');
  assert.equal(tile.askPricePkn, 896);
});

test('the rail quote refresh asks every id in the rail in one request', async () => {
  const { refreshRecentQuotes, resetRecentRailForTests } = await import('./recents-rail.js');
  clearRecentTileMemory();
  resetRecentRailForTests();
  const ids = Array.from({ length: 20 }, (_, i) => String(220300 + i));
  globalThis.localStorage = memoryStorage({
    [recentIdsKey('pokemon')]: JSON.stringify(ids),
    [recentTilesKey('pokemon')]: JSON.stringify(Object.fromEntries(ids.map((id) => [
      id,
      { id, name: `Card ${id}`, price: 100, askListingId: 'stale', askPricePkn: 100, askCondition: 'NM', askLanguage: 'EN', offers: 1, bids: 0, bidPkn: 0 },
    ]))),
  });
  globalThis.sessionStorage = memoryStorage();
  const asked = [];
  const changed = await refreshRecentQuotes({
    gameId: 'pokemon',
    ids,
    deps: {
      fetchTiles: async (list) => {
        asked.push(list);
        return list.map((id) => ({
          id, name: `Card ${id}`, price: 120, inStock: true,
          askListingId: 'live', askPricePkn: 900, askCondition: 'EX', askLanguage: 'JP', offers: 3,
          bids: 0, bidPkn: 0, bidCondition: '', bidLanguage: '',
        }));
      },
    },
  });
  assert.equal(asked.length, 1, 'one request for the whole rail');
  assert.deepEqual(asked[0], ids);
  assert.equal(changed, true);
  const tiles = readRecentTiles('pokemon');
  assert.equal(tiles.length, ids.length);
  assert.deepEqual([...new Set(tiles.map((tile) => tile.askListingId))], ['live']);
  assert.equal(tiles[0].askPricePkn, 900);
  assert.equal(tiles[0].askCondition, 'EX');
  assert.equal(tiles[0].offers, 3);
  resetRecentRailForTests();
});

test('the rail quote read is skipped while the whole rail was just re-read', async () => {
  const { refreshRecentQuotes, refreshRecentTiles, resetRecentRailForTests } = await import('./recents-rail.js');
  clearRecentTileMemory();
  resetRecentRailForTests();
  const ids = ['220354', '220355'];
  globalThis.localStorage = memoryStorage({
    [recentIdsKey('pokemon')]: JSON.stringify(ids),
    [recentTilesKey('pokemon')]: JSON.stringify({}),
  });
  globalThis.sessionStorage = memoryStorage();
  let asked = 0;
  const deps = {
    fetchTiles: async (list) => {
      asked += 1;
      return list.map((id) => ({ id, name: `Card ${id}`, price: 120, askListingId: 'live', askPricePkn: 900, offers: 1 }));
    },
    fillPrices: async (tiles) => tiles,
  };
  await refreshRecentTiles({ gameId: 'pokemon', force: true, deps });
  assert.equal(asked, 1);
  // That read covered every rail id and answered the quote with it.
  await refreshRecentQuotes({ gameId: 'pokemon', ids, deps });
  assert.equal(asked, 1, 'no second request for the same ids');
  // Once the stored copy is old again, the quote read runs on its own.
  globalThis.localStorage.setItem('pokoin.recentRailAt.pokemon', '1');
  await refreshRecentQuotes({ gameId: 'pokemon', ids, deps });
  assert.equal(asked, 2);
  resetRecentRailForTests();
});

test('a quote refresh whose read answers the quote sends a gone listing back to No offers', async () => {
  const { refreshRecentQuotes, resetRecentRailForTests } = await import('./recents-rail.js');
  const { askHalf, bidFromCard } = await import('./tile-quote.js');
  clearRecentTileMemory();
  resetRecentRailForTests();
  globalThis.localStorage = memoryStorage({
    [recentIdsKey('pokemon')]: JSON.stringify(['220354', '220355']),
    [recentTilesKey('pokemon')]: JSON.stringify({
      220354: {
        id: '220354', name: 'Marill', price: 518, inStock: true,
        askListingId: 'l-1', askPricePkn: 896, askCondition: 'NM', askLanguage: 'EN', offers: 2,
        bidPkn: 640, bids: 1, bidCondition: 'NM', bidLanguage: 'EN',
      },
      220355: {
        id: '220355', name: 'Marill', price: 480, inStock: true,
        askListingId: 'l-2', askPricePkn: 700, askCondition: 'NM', askLanguage: 'EN', offers: 1,
        bidPkn: 0, bids: 0, bidCondition: '', bidLanguage: '',
      },
    }),
  });
  globalThis.sessionStorage = memoryStorage();
  const changed = await refreshRecentQuotes({
    gameId: 'pokemon',
    ids: ['220354', '220355'],
    deps: {
      fetchTiles: async () => [
        // A stamped row with no listings carries the group empty: that is an answer.
        { id: '220354', name: 'Marill', price: 518, inStock: false, askListingId: '', askPricePkn: 0, offers: 0, bids: 0 },
        // Its sibling answers with a live ask, so this row's missing keys are an answer too.
        { id: '220355', name: 'Marill', price: 480, inStock: true, askListingId: 'l-9', askPricePkn: 640, askCondition: 'NM', askLanguage: 'EN', offers: 1, bids: 0 },
      ],
    },
  });
  assert.equal(changed, true);
  const [gone, moved] = readRecentTiles('pokemon');
  assert.equal(gone.askListingId, '');
  assert.equal(gone.askPricePkn, 0);
  assert.equal(gone.offers, 0);
  assert.equal(gone.bids, 0);
  assert.equal(gone.bidPkn, 0);
  assert.equal(askHalf(gone, { preferPkn: true }).kind, 'none');
  assert.equal(bidFromCard(gone), null);
  // The stored price still rides along: refreshTile only clears the quote group.
  assert.equal(gone.price, 518);
  assert.equal(moved.askListingId, 'l-9');
  assert.equal(moved.askPricePkn, 640);
  resetRecentRailForTests();
});

test('a quote refresh whose read never answers the quote keeps the ask the desk stored', async () => {
  const { refreshRecentQuotes, resetRecentRailForTests } = await import('./recents-rail.js');
  const { askHalf } = await import('./tile-quote.js');
  clearRecentTileMemory();
  resetRecentRailForTests();
  globalThis.localStorage = memoryStorage({
    [recentIdsKey('pokemon')]: JSON.stringify(['220354']),
    [recentTilesKey('pokemon')]: JSON.stringify({
      220354: {
        id: '220354', name: 'Marill', price: 518, inStock: true,
        askListingId: 'l-1', askPricePkn: 896, askCondition: 'NM', askLanguage: 'EN', offers: 2,
        bidPkn: 0, bids: 0, bidCondition: '', bidLanguage: '',
      },
    }),
  });
  globalThis.sessionStorage = memoryStorage();
  // GET /api/marketplace-card-tiles answers the prebuilt rail payload today: name,
  // price, stock and no quote key on any row. That says nothing about listings.
  await refreshRecentQuotes({
    gameId: 'pokemon',
    ids: ['220354'],
    deps: { fetchTiles: async () => [{ id: '220354', name: 'Marill', price: 518, inStock: true }] },
  });
  const tile = readRecentTiles('pokemon')[0];
  // The read said nothing about listings, so the tile keeps the desk's quote.
  assert.equal(tile.askListingId, 'l-1');
  assert.equal(tile.askPricePkn, 896);
  assert.equal(tile.offers, 2);
  assert.equal(askHalf(tile, { preferPkn: true }).kind, 'ask');
  resetRecentRailForTests();
});

test('every card opened reaches the account, oldest first, even two within 250 ms', async () => {
  const { setBearerProvider } = await import('./auth-bearer.js');
  const { rememberCardId, resetRecentWritesForTests } = await import('./recents.js');
  clearRecentTileMemory();
  resetRecentWritesForTests();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  const posted = [];
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (_url, init = {}) => {
    posted.push([init.method, JSON.parse(init.body || '{}').cardId]);
    return { ok: true, status: 200, json: async () => ({}) };
  };
  setBearerProvider(async () => 'token');
  try {
    rememberCardId('504094', 'pokemon');
    rememberCardId('790994', 'pokemon');
    await new Promise((resolve) => setTimeout(resolve, 320));
    assert.deepEqual(posted, [['POST', '504094'], ['POST', '790994']]);
  } finally {
    globalThis.fetch = realFetch;
    setBearerProvider(null);
    resetRecentWritesForTests();
  }
});

test('an account sync keeps the cards whose write is still on its way', async () => {
  const { setBearerProvider } = await import('./auth-bearer.js');
  const { rememberCardId, resetRecentWritesForTests, syncRemoteRecentCardIds } = await import('./recents.js');
  clearRecentTileMemory();
  resetRecentWritesForTests();
  globalThis.localStorage = memoryStorage();
  globalThis.sessionStorage = memoryStorage();
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (_url, init = {}) => {
    if ((init.method || 'GET') === 'GET') {
      return { ok: true, status: 200, json: async () => ({ cardIds: ['111', '222'] }) };
    }
    return { ok: true, status: 200, json: async () => ({}) };
  };
  setBearerProvider(async () => 'token');
  try {
    rememberCardId('333', 'pokemon');
    // The account answers before this device's POST went out: 333 stays first.
    assert.deepEqual(await syncRemoteRecentCardIds('pokemon'), ['333', '111', '222']);
    assert.deepEqual(readRecentCardIds('pokemon'), ['333', '111', '222']);
    // Once sent, the account's list is authoritative again.
    await new Promise((resolve) => setTimeout(resolve, 320));
    assert.deepEqual(await syncRemoteRecentCardIds('pokemon'), ['111', '222']);
  } finally {
    globalThis.fetch = realFetch;
    setBearerProvider(null);
    resetRecentWritesForTests();
  }
});
