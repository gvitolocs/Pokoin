import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { assertCardPageIdentity, movedCardLocation } from './card-response.js';

// Production answer of GET /api/marketplace-card-url?cardId=406727&language=en: the
// catalog moved that id, and 813454 is the card which took its place.
const MOVED_PATH = '/marketplace/en/cards/813454/ultra-rare-mew-ex-066-30th-celebration';
const MOVED_ANSWER = {
  cardId: '813454',
  language: 'en',
  canonicalPath: MOVED_PATH,
  publicNumber: '813454',
};

// api.js imports browser-only modules; run its actual canonical-path reader with
// injected I/O (the same way api-c1.test.js runs its readers).
function canonicalReader(answer, { gameId = 'pokemon', stored = null } = {}) {
  const source = readFileSync(new URL('./api.js', import.meta.url), 'utf8');
  const start = source.indexOf('const cardCache = new Map();');
  const end = source.indexOf('\nexport function fetchCardSales(', start);
  assert.ok(start >= 0 && end > start, 'the card cache block is present in api.js');
  const block = source.slice(start, end).replace(/^export (async )?function/gm, (m, a) => `${a || ''}function`);
  const asked = [];
  const build = new Function(
    'getJson', 'assertCardPageIdentity', 'peekStoredCardPage', 'game',
    `${block}\nreturn { fetchCanonicalPath, peekCanonicalPath };`,
  );
  const api = build(
    (url) => {
      asked.push(url);
      return Promise.resolve(answer);
    },
    assertCardPageIdentity,
    () => stored,
    () => ({ id: gameId }),
  );
  return { ...api, asked };
}

test('the URL read of a moved card id answers the card which took its place', async () => {
  const desk = canonicalReader(MOVED_ANSWER);
  const path = await desk.fetchCanonicalPath('406727', { lang: 'en' });
  assert.equal(path, MOVED_PATH);
  assert.deepEqual(desk.asked, ['/api/marketplace-card-url?cardId=406727&language=en']);
  // The desk ends on that card, so its page, title, listings and graph read 813454.
  assert.equal(movedCardLocation('406727', path, { gameId: 'pokemon' }), MOVED_PATH);
  // The visitor's own query and hash ride along, as the boot redirect keeps them.
  assert.equal(
    movedCardLocation('406727', path, { gameId: 'pokemon', search: '?utm_source=x', hash: '#shop' }),
    `${MOVED_PATH}?utm_source=x#shop`,
  );
});

test('the moved answer is remembered, so the same desk does not ask twice', async () => {
  const desk = canonicalReader(MOVED_ANSWER);
  assert.equal(await desk.fetchCanonicalPath('406727', { lang: 'en' }), MOVED_PATH);
  assert.equal(await desk.fetchCanonicalPath('406727', { lang: 'en' }), MOVED_PATH);
  assert.equal(desk.asked.length, 1);
});

test('a canonical URL is not a move: the desk stays and navigates nowhere', async () => {
  const desk = canonicalReader(MOVED_ANSWER);
  const path = await desk.fetchCanonicalPath('813454', { lang: 'en' });
  assert.equal(path, MOVED_PATH);
  // The desk is already at the answer, so following it would be a navigation to itself.
  assert.equal(movedCardLocation('813454', path, { gameId: 'pokemon' }), '');
  assert.equal(movedCardLocation('813454', `${path}/`, { gameId: 'pokemon' }), '');
});

test('a desk whose page is known adds no URL read at all', async () => {
  const desk = canonicalReader(MOVED_ANSWER, { stored: { card: { canonicalPath: MOVED_PATH } } });
  assert.equal(await desk.fetchCanonicalPath('813454', { lang: 'en' }), MOVED_PATH);
  assert.deepEqual(desk.asked, []);
});

test('an answer for another card than the one it names is still refused', async () => {
  const wrong = canonicalReader({ cardId: '813454', canonicalPath: '/marketplace/en/cards/999999/other' });
  await assert.rejects(() => wrong.fetchCanonicalPath('406727', { lang: 'en' }), /did not match/);
  const noId = canonicalReader({ canonicalPath: '/marketplace/en/cards/813454/ultra-rare-mew-ex' });
  await assert.rejects(() => noId.fetchCanonicalPath('406727', { lang: 'en' }), /did not match/);
});

test('another catalog cannot answer for this desk', async () => {
  const other = canonicalReader({ ...MOVED_ANSWER, game: 'magic' });
  await assert.rejects(() => other.fetchCanonicalPath('406727', { lang: 'en' }), /did not match/);
  const foreign = canonicalReader({ cardId: '813454', canonicalPath: '/magic/marketplace/en/cards/813454/x' });
  await assert.rejects(() => foreign.fetchCanonicalPath('406727', { lang: 'en' }), /did not match/);
  // No path, or this card's own: nothing to follow.
  assert.equal(movedCardLocation('406727', '', { gameId: 'pokemon' }), '');
  assert.equal(movedCardLocation('406727', '/marketplace/search', { gameId: 'pokemon' }), '');
  // A satellite desk reaches the new card under its own game.
  assert.equal(
    movedCardLocation('598560', '/marketplace/en/cards/700000/luffy', { gameId: 'one_piece', hash: '#x' }),
    '/one-piece/marketplace/en/cards/700000/luffy#x',
  );
});
