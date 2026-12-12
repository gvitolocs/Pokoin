import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const lib = fs.readFileSync(new URL('./buy-book.js', import.meta.url), 'utf8');
const bar = fs.readFileSync(new URL('../components/desk/OfferBar.jsx', import.meta.url), 'utf8');

/**
 * CARD-01 P4. The buy side never waits on nothing: the measured desk left the
 * offer bar and the Buy offers cell silent for 1.26 s because the book was
 * `null` until its request landed. An unseen book is an empty one, and an empty
 * one is something the desk can draw (PH-C072: with no buyer's offer on it, no
 * price and no Sell).
 */
test('an unseen book is an empty one, and an empty one has something to say', () => {
  assert.match(lib, /const first = storedBook\(cardId, preview\);/);
  // `book` is what to draw and never null; `known` is the only thing a skeleton may wait for.
  assert.match(lib, /const \[book, setBook\] = createSignal\(first \|\| \[\]\);/);
  assert.match(lib, /const \[known, setKnown\] = createSignal\(first !== null\);/);
  assert.match(lib, /return \{\n\s*preview,\n\s*book,\n\s*\/\*\*[^*]*\*\/\n\s*known,/);
});

test('the book read waits for idle, not for the listings', () => {
  assert.doesNotMatch(lib, /\bready\b/);
  assert.match(lib, /createEffect\(\n\s*\(\) => \(cardId \? String\(cardId\) : ''\),/);
  assert.match(lib, /whenIdle\(\(\) => \{ load\(id\); \}, 300\)/);
  // The re-seed the desk reload depends on stays: a card change repaints from
  // this device's copy before the new answer lands.
  assert.match(lib, /const seed = storedBook\(id, preview\);\n\s*setBook\(seed \|\| \[\]\);\n\s*setKnown\(seed !== null\);/);
});

test('known flips with the answer, with the fixture book and with a failure', () => {
  // Three and not two: a request that never answers leaves an empty book rather
  // than an offer bar stuck in its skeleton.
  assert.equal((lib.match(/setKnown\(true\);/g) || []).length, 3);
  assert.match(lib, /setBook\(\(\) => previewBook\(untrack\(language\), scale\)\.book\);\n\s*setKnown\(true\);/);
  // A revalidation that changed nothing keeps the rows on screen (rule 3).
  assert.match(lib, /setBook\(\(current\) => \(JSON\.stringify\(current\) === JSON\.stringify\(rows\) \? current : rows\)\);/);
});

test('a book read that fails is an error the cell can see', () => {
  // The old catch left only `known` behind, so a refused read read as a card
  // nobody was buying. The signal is the read's own, and an answer clears it.
  assert.match(lib, /const \[error, setError\] = createSignal\(''\);/);
  assert.match(lib, /setKnown\(true\);\n\s*setError\(''\);\n\s*writeBookCache\(id, rows\);/);
  assert.match(lib, /if \(run === seq\) \{\n\s*setKnown\(true\);\n\s*setError\('Buy offers unavailable\.'\);\n\s*\}/);
  // The flag is what the returned book carries, next to `known`.
  assert.match(lib, /known,\n\s*\/\*\*[^*]*\*\/\n\s*error,/);
  // A card change re-seeds from this device's copy, so the old failure label
  // never rides along onto the next desk.
  assert.match(lib, /setKnown\(seed !== null\);\n\s*setError\(''\);/);
  // The preview pile answers from the fixture and never takes the flag.
  const preview = lib.slice(lib.indexOf('if (preview) {'), lib.indexOf('loadMine(id, run);'));
  assert.doesNotMatch(preview, /setError/);
});

test('the offer bar holds its skeleton for the flag and not for the rows', () => {
  assert.match(bar, /const loading = \(\) => !buy\.known\(\);/);
  assert.doesNotMatch(bar, /const loading = \(\) => book\(\) == null;/);
});

/**
 * PH-C072: the sell intent is a buyer's order or nothing. A row that names no
 * order has no target at all, and the target that is built carries only that
 * order's own seven facts — no house key for a dialog to sell into.
 */
test('a sell intent is a buyer order, and carries no house offer', () => {
  const body = lib.slice(lib.indexOf('export function sellTarget(row)'), lib.indexOf('/** What this device last saw'));
  assert.ok(body.length > 200, 'the sell intent is built in one place');
  assert.match(body, /if \(!orderId\) return null;/);
  assert.match(body, /return \{\n\s*orderId,\n/);
  const keys = [...body.matchAll(/^\s{4}([a-zA-Z]+):/gm)].map((match) => match[1]);
  assert.deepEqual(keys, ['remaining', 'pricePkn', 'condition', 'language', 'reverse', 'firstEdition']);
  assert.doesNotMatch(body, /house|HOUSE|Pokoin/);
});
