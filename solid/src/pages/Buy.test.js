import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

// Source pins for the buy page: it asks the settings question once per page
// load while signed in, shows one sentence above the packages when PKN use is
// paused, and keeps the pay button as it is apart from a paused card sale.
const buy = fs.readFileSync(new URL('./Buy.jsx', import.meta.url), 'utf8');

test('the buy page reads the pause answer through the notice helper', () => {
  assert.match(buy, /import \{ buyPauseNotice \} from '\.\.\/lib\/pkn-buy-notice\.js';/);
  assert.match(buy, /import \{ pknPauseOf \} from '@market\/pkn-pause\.js';/);
  assert.match(buy, /import \{ createPknCheckout, fetchSellerSettings \} from '@market\/api\.js';/);
  assert.match(buy, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
});

test('the buy page asks the pause at most once per page load and only when signed in', () => {
  assert.match(buy, /if \(pknPause\(\) !== undefined \|\| !signedIn\(\)\) return undefined;/);
  assert.match(buy, /\.then\(\(token\) => fetchSellerSettings\(token\)\)/);
  assert.match(buy, /\.then\(\(data\) => \{ if \(!cancelled\) setPknPause\(pknPauseOf\(data\)\); \}\)/);
});

test('a pause question that failed leaves the buy page as it is', () => {
  assert.match(buy, /\.catch\(\(\) => \{ if \(!cancelled\) setPknPause\(null\); \}\);/);
});

test('the buy page shows the note above the packages', () => {
  assert.match(buy, /<Show when=\{buyPauseNotice\(pknPause\(\)\)\}>/);
  assert.match(buy, /<p class="ct-token-hint is-warn">\{buyPauseNotice\(pknPause\(\)\)\}<\/p>/);
  const noteAt = buy.indexOf('<Show when={buyPauseNotice(pknPause())}>');
  const gridAt = buy.indexOf('<div class="pkg-grid">');
  assert.ok(noteAt > 0);
  assert.ok(gridAt > 0);
  assert.ok(noteAt < gridAt);
});

test('the pay button is off only while busy or while card sales are paused', () => {
  assert.match(
    buy,
    /<button class="btn" type="button" disabled=\{busy\(\) \|\| cardSalesPaused\(\)\} onClick=\{pay\}>/,
  );
});

test('the buy page reads the card-sales switch off the pause answer', () => {
  // A missing cardSales field is open: an older API answer never reads as paused.
  assert.match(buy, /const cardSalesPaused = \(\) => pknPause\(\)\?\.cardSales === true;/);
});

test('a refusal of a new card purchase shows the pause sentence', () => {
  assert.match(buy, /import \{ PKN_CARD_SALES_PAUSED_MESSAGE \} from '@market\/pkn-pause\.js';/);
  assert.match(buy, /const cardSalePaused = err\?\.body\?\.code === 'pkn_card_sales_paused';/);
  assert.match(
    buy,
    /setError\(cardSalePaused \? PKN_CARD_SALES_PAUSED_MESSAGE : err\.message \|\| 'Checkout failed\.'\);/,
  );
});

test('the return from Stripe reads no pause switch', () => {
  const returnStart = buy.indexOf('Stripe sent the buyer back');
  const payAt = buy.indexOf('async function pay()');
  assert.ok(returnStart > 0);
  assert.ok(payAt > returnStart);
  const returned = buy.slice(returnStart, payAt);
  assert.match(returned, /createPknCheckout\(\{ checkoutSessionId: id \}, token\)/);
  assert.doesNotMatch(returned, /cardSalesPaused|pknPause\(\)/);
});
