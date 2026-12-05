import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { assertCardPageIdentity, movedCardLocation } from './card-response.js';
import { publicGamePath } from './game.js';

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

test('the strict read still refuses an answer that names another card', async () => {
  const desk = canonicalReader(MOVED_ANSWER);
  await assert.rejects(
    () => desk.fetchCanonicalPath('406727', { lang: 'en' }),
    /did not match/,
    'the default call behaves exactly as it did before the moved read existed',
  );
  // Refused is not remembered: the landing block must never see this path.
  assert.equal(desk.peekCanonicalPath('406727', { lang: 'en' }), '');
  assert.equal(desk.asked.length, 1);
});

test('the moved read answers the card which took the id', async () => {
  const desk = canonicalReader(MOVED_ANSWER);
  assert.equal(await desk.fetchCanonicalPath('406727', { lang: 'en', moved: true }), MOVED_PATH);
  assert.deepEqual(desk.asked, ['/api/marketplace-card-url?cardId=406727&language=en']);
  // Asked twice, read once.
  assert.equal(await desk.fetchCanonicalPath('406727', { lang: 'en', moved: true }), MOVED_PATH);
  assert.equal(desk.asked.length, 1);
  // …and the strict read of the same id after it still refuses.
  await assert.rejects(() => desk.fetchCanonicalPath('406727', { lang: 'en' }), /did not match/);
  assert.equal(desk.peekCanonicalPath('406727', { lang: 'en' }), '');
});

test('the moved read refuses another card or another catalog', async () => {
  const third = { cardId: '813454', canonicalPath: '/marketplace/en/cards/999999/other' };
  await assert.rejects(
    () => canonicalReader(third).fetchCanonicalPath('406727', { lang: 'en', moved: true }),
    /did not match/,
    'the path must carry the id the answer names',
  );
  const other = { ...MOVED_ANSWER, game: 'magic' };
  await assert.rejects(
    () => canonicalReader(other).fetchCanonicalPath('406727', { lang: 'en', moved: true }),
    /did not match/,
    'another catalog cannot answer for this desk',
  );
  const foreign = { cardId: '813454', canonicalPath: '/magic/marketplace/en/cards/813454/x' };
  await assert.rejects(() => canonicalReader(foreign).fetchCanonicalPath('406727', { lang: 'en', moved: true }), /did not match/);
});

test('a canonical desk keeps the strict read and adds no URL request', async () => {
  const desk = canonicalReader(MOVED_ANSWER, { stored: { card: { canonicalPath: MOVED_PATH } } });
  assert.equal(await desk.fetchCanonicalPath('813454', { lang: 'en' }), MOVED_PATH);
  assert.deepEqual(desk.asked, []);
});

test('the moved decision ends on the canonical desk with the visitor query and hash', () => {
  assert.equal(movedCardLocation('406727', MOVED_PATH, { gameId: 'pokemon' }), MOVED_PATH);
  assert.equal(
    movedCardLocation('406727', MOVED_PATH, { gameId: 'pokemon', search: '?x=1', hash: '#y' }),
    `${MOVED_PATH}?x=1#y`,
  );
  // The same card is not a move: the desk is already there, so it navigates nowhere.
  assert.equal(movedCardLocation('813454', MOVED_PATH, { gameId: 'pokemon' }), '');
  assert.equal(movedCardLocation('813454', `${MOVED_PATH}/`, { gameId: 'pokemon' }), '');
  assert.equal(movedCardLocation('406727', '', { gameId: 'pokemon' }), '');
  assert.equal(movedCardLocation('406727', '/marketplace/search', { gameId: 'pokemon' }), '');
  // A slug-less desk path is still this origin's desk of another card.
  assert.equal(
    movedCardLocation('406727', '/marketplace/en/cards/813454', { gameId: 'pokemon' }),
    '/marketplace/en/cards/813454',
  );
  // A satellite desk reaches the new card under exactly the prefix publicGamePath gives.
  const desk = '/marketplace/en/cards/700000/luffy';
  assert.equal(
    movedCardLocation('598560', desk, { gameId: 'one_piece', hash: '#x' }),
    `${publicGamePath(desk, 'one_piece')}#x`,
  );
  assert.equal(movedCardLocation('598560', desk, { gameId: 'one_piece' }), '/one-piece/marketplace/en/cards/700000/luffy');
});

test('the moved decision never leaves this origin', () => {
  const off = [
    'https://evil.example/marketplace/en/cards/1/x',
    '//evil.example/marketplace/en/cards/1/x',
    '/\\evil.example/cards/1',
    '/marketplace/en/cards/1/x /../../',
    '/marketplace/en/cards/1/x\n',
    '/marketplace/en/cards/1\nx',
    'marketplace/en/cards/1/x',
    '/marketplace/en/cards/0813454/x',
    '/marketplace/cards/813454/x',
  ];
  for (const path of off) {
    assert.equal(movedCardLocation('406727', path, { gameId: 'pokemon' }), '', path);
    assert.equal(
      movedCardLocation('406727', path, { gameId: 'pokemon', search: '?a=1', hash: '#b' }),
      '',
      `${path} with query`,
    );
  }
});

test('a document reached by following a move does not hop again', () => {
  const options = { gameId: 'pokemon', viaMove: true };
  assert.equal(movedCardLocation('406727', MOVED_PATH, options), '');
  // Without the flag the same answer does move, so it is the guard and not the path.
  assert.equal(movedCardLocation('406727', MOVED_PATH, { gameId: 'pokemon' }), MOVED_PATH);
});
