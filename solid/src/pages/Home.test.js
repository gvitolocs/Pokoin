import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (rel) => fs.readFileSync(new URL(rel, import.meta.url), 'utf8');
const home = read('./Home.jsx');

test('Recently seen repaints keep the painted order and tiles', () => {
  // Every paint after the first goes through the rail's own order and tiles.
  assert.match(home, /const recentIds = \(\) => stableRecentIds\(recentOrder, readRecentCardIds\(\)\)/);
  assert.match(home, /const railExtras = \(tiles = \[\]\) => \[\.\.\.recentTiles, \.\.\.readRecentTiles\(\), \.\.\.tiles\]/);
  const body = home.slice(home.indexOf('export default function Home()'));
  const loaders = body.slice(body.indexOf('function commit('), body.indexOf('onSettled(() =>'));
  assert.doesNotMatch(loaders, /readRecentCardIds\(\)\)?[,;)]/, 'loaders paint with recentIds(), not the stored list');
  assert.doesNotMatch(loaders, /localExtras\(/);
  assert.match(loaders, /noteRecents\(next\)/);
  // The account sync is the shared, throttled one and appends instead of replacing.
  assert.match(home, /syncRecentAccount\(\{ gameId \}\)/);
  assert.doesNotMatch(home, /syncRemoteRecentCardIds/);
});

test('a TCG switch reseeds the rail for that game', () => {
  // applySeed commits the new game's seed; commit resets the painted order and tiles.
  assert.match(home, /function commit\(next\) \{\n {4}payload = next;\n {4}noteRecents\(next\);/);
  assert.match(home, /commit\(next\.payload\);/);
  // Rail writes are scoped to the game the loader started for.
  assert.match(home, /rememberRecentTiles\(priced, gameId\)/);
});

test('the marketplace refreshes the stored rail behind its first paint', () => {
  assert.match(home, /async function refreshRailQuietly\(gen, gameId\) \{\n {4}await refreshRecentTiles\(\{ gameId \}\);\n {4}if \(stale\(gen\) \|\| !payload\) return;/);
  assert.match(home, /storeRail\(gameId\);\n {6}loadedAt = Date\.now\(\);\n {6}await refreshRailQuietly\(gen, gameId\);/);
  // Prices found on the page go into the stored copy only where it has none.
  assert.match(home, /tilePricePkn\(stored\.get\(String\(card\.id\)\)\) == null/);
  // A failed recent is forgotten by id; ids cut by the cap are not.
  assert.match(home, /pruneUnresolvedRecents\(readRecentCardIds\(\)\.filter\(\(id\) => !failed\.has\(id\)\)\)/);
});

test('the rail quote is refreshed after paint, for the whole rail at once', () => {
  // The stored tile keeps the quote (so the first frame is not "No offers") and
  // the page re-reads every rail id behind its own paint, in one request.
  const tilesAt = home.indexOf('await refreshRecentTiles({ gameId });');
  const quotesAt = home.indexOf('refreshRecentQuotes({ gameId, ids: recentIds() })');
  assert.match(home, /const quoted = await refreshRecentQuotes\(\{ gameId, ids: recentIds\(\) \}\);/);
  assert.ok(tilesAt > 0 && quotesAt > tilesAt, 'the quote read runs after the painted rail');
  // A tile already on screen takes the read's quote when the read answers it, and
  // a row whose read says nothing about listings keeps the desk's quote (the
  // by-id tiles read serves the prebuilt payload, which today carries no quote).
  const rail = read('../../../market/src/recents-rail.js');
  assert.match(rail, /\.\.\.\(quoteFromRead \|\| hasQuoteFields\(next\) \? quoteFields\(next\) : \{\}\),/);
  assert.match(home, /const quoteFromRead = fetched\.some\(hasQuoteFields\);/);
});

test('the rail is warmed while the visitor browses', () => {
  const app = read('../App.jsx');
  assert.match(app, /warmRecentsRail\(\{ account: signedIn\(\) \}\)/);
  const card = read('./Card.jsx');
  assert.match(card, /rememberCardId\(merged\);\n[\s\S]{0,200}afterHero\(\(\) => whenIdle\(\(\) => \{\n {6}warmRecentCard\(merged\);\n {6}void warmRecentsRail\(\);/);
});

test('signed-in prices paint in the stored country while the settings read runs', () => {
  const buyer = read('../stores/buyer.js');
  assert.match(buyer, /return signedIn\(\) && settings\(\) == null && !failed\(\) && !knownCountry\(\);/);
  assert.match(buyer, /settings\(\) \? settings\(\)\.shipFromCountry : knownCountry\(\)\?\.country/);
  assert.match(buyer, /rememberCountry\(next\);\n {4}\}\)/);
});
