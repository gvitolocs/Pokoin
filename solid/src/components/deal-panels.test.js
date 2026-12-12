import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');
const cells = read('./deal/BuyOffers.jsx');
const bar = read('./desk/OfferBar.jsx');
const css = read('../../../market/src/styles.css');

/**
 * CARD-01 P4, the two buy-side panels. The house line is a client constant, so
 * both panels must show it in the frame the desk paints, not in the frame its
 * `marketplace-buy-orders` answer arrives — and the row it later gives up to a
 * real offer must cost the same, or the pair moves (P3).
 */
test('the Buy offers cell names no buyer with nothing known about the book', () => {
  // The gate is the row list, which `createBuyBook` seeds to `[]` on a card this
  // device has never seen: `known()` is false here and the line is still there.
  assert.match(cells, /<Show\s+when=\{Array\.isArray\(book\(\)\)\}\s+fallback=\{\(/);
  assert.doesNotMatch(cells, /<Show\s+when=\{props\.buy\.known\(\)/);
  assert.match(cells, /when=\{rows\(\)\.length\}\s+fallback=\{\(\s*<p class="cell-empty">/);
  // PH-C072: with no buyer's offer the cell counts zero and says there are none.
  // It shows no price, no Sell and no sentence about Pokoin buying the card.
  assert.match(cells, /No buy offers yet\.\{' '\}\s*<button type="button" class="linkish" onClick=\{\(\) => props\.buy\.askOffer\(\)\}>\s*Make offer/);
  assert.doesNotMatch(cells, /Pokoin buys/);
  assert.doesNotMatch(cells, /HOUSE_OFFER_PKN|sellTarget\(\{ house: true \}/);
  // The count stays: a card nobody offered for is counted as 0, not hidden.
  assert.match(cells, /<span class="cell-count">\{dealBookCount\(rows\(\)\.length, total\(\)\)\}<\/span>/);
  assert.match(cells, /props\.buy\.askOffer\(\)/);
});

test('a book read that failed says so in the cell and asks again', () => {
  // An error used to be indistinguishable from a card nobody buys.
  assert.match(cells, /const failed = \(\) => Boolean\(props\.buy\.error\(\)\);/);
  assert.match(cells, /<Show when=\{!failed\(\)\}>\s*<span class="cell-count">/);
  assert.match(cells, /when=\{rows\(\)\.length\}\s+fallback=\{\(\s*<p class="cell-empty">\s*<Show\n\s*when=\{failed\(\)\}/);
  assert.match(cells, /Buy offers unavailable\./);
  assert.match(cells, /data-testid="desk-buyoffers-retry"[\s\S]*?props\.buy\.reload\(\{ fresh: true \}\)/);
  assert.match(cells, /Try again/);
  // The no-offers line is the empty answer, not the failed one.
  assert.match(cells, /fallback=\{\(\s*<>\n\s*\{\/\* Nobody has offered this card/);
});

test('one offer row replaces that line without changing the cell height', () => {
  // The line and the row are the same box, and the cell body is at least that box
  // from the first frame — so neither the answer nor the wait can move the pair.
  assert.match(css, /\.desk-cell > :not\(\.cell-title\) \{ min-height: 2\.4rem; \}/);
  const offer = css.match(/\.deal-offer \{([^}]*)\}/)[1];
  assert.match(offer, /min-height:\s*2\.4rem/);
});

test('the offer bar and the sell strip wait for the flag, never for rows that are not coming', () => {
  assert.match(bar, /const loading = \(\) => !buy\.known\(\);/);
  assert.match(bar, /class=\{\['offer-wrap', \{ 'is-above': props\.above, 'is-loading': loading\(\) \}\]\}/);
  // The bar is mounted whatever the book says: it used to mount only once it answered.
  assert.doesNotMatch(bar, /<Show when=\{book\(\)\}>/);
});

test('a failed book read never makes the bar claim nobody is buying', () => {
  // The cell says "unavailable"; the bar has to say the same thing rather than
  // the true-looking lie "No offers yet", which is a statement about the market.
  assert.match(bar, /const readFailed = \(\) => Boolean\(buy\.error\(\)\);/);
  const none = bar.slice(bar.indexOf('<span class="offer-bar-none">'), bar.indexOf('<span class="offer-bar-label">'));
  assert.match(none, /\{readFailed\(\) \? 'Offers unavailable' : 'No offers yet'\}/);
  assert.match(none, /\{readFailed\(\) \? 'Unavailable' : 'No offers'\}/);
  // The bar stays usable: Pokoin's own offer is a client constant, so Sell and
  // the gear do not depend on a read that happened to fail.
  const sellBtn = bar.slice(bar.indexOf('class="offer-bar-btn"'), bar.indexOf('class="offer-bar-gear"'));
  assert.match(sellBtn, /disabled=\{busy\(\) \|\| loading\(\)\}/);
  assert.doesNotMatch(sellBtn, /readFailed/);
});
