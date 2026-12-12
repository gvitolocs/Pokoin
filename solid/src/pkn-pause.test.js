import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

// Source pins for the PKN pause switches on /checkout, /cart and the basket
// summary: the pages ask the API once, hide what is paused and never act on
// their own after a refusal.
const checkout = fs.readFileSync(new URL('./pages/Checkout.jsx', import.meta.url), 'utf8');
const cart = fs.readFileSync(new URL('./pages/Cart.jsx', import.meta.url), 'utf8');
const basket = fs.readFileSync(
  new URL('./components/basket/Basket.jsx', import.meta.url),
  'utf8',
);

test('checkout asks the pause switches once and hides the PKN choice until the answer', () => {
  assert.match(
    checkout,
    /import \{ pknPauseOf, PKN_PURCHASES_PAUSED_MESSAGE \} from '@market\/pkn-pause\.js';/,
  );
  assert.match(checkout, /fetchSellerSettings\(token\)/);
  assert.match(checkout, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
  assert.match(checkout, /const purchasesPaused = \(\) => pknPause\(\)\?\.purchases === true;/);
  // One question per page load; a failed question behaves as if open.
  assert.match(checkout, /if \(pknPause\(\) !== undefined\) return undefined;/);
  assert.match(checkout, /\.catch\(\(\) => \{ if \(!cancelled\) setPknPause\(null\); \}\);/);
  // The Site PKN choice hides until the first answer and while paused; the
  // message stands in its place only once the answer says paused.
  assert.match(checkout, /when=\{pknPause\(\) !== undefined && !purchasesPaused\(\)\}/);
  assert.equal((checkout.match(/\{PKN_PURCHASES_PAUSED_MESSAGE\}/g) || []).length, 2);
});

test('a pkn_paused refusal shows the message, drops the discount and waits for the buyer', () => {
  // placePkn and placeStripe both answer the refusal by marking purchases paused.
  assert.match(checkout, /if \(err\?\.body\?\.code === 'pkn_paused'\) \{/);
  assert.match(checkout, /const paused = err\?\.body\?\.code === 'pkn_paused';/);
  assert.equal(
    (checkout.match(/setPknPause\(\(current\) => \(\{ \.\.\.\(current \|\| \{\}\), purchases: true \}\)\);/g) || [])
      .length,
    2,
  );
  // The card retry sends no discount; the buyer's saved choice stays stored.
  assert.match(checkout, /useBalance: cartUseBalance\(\) && !purchasesPaused\(\),/);
  assert.doesNotMatch(checkout, /setCartUseBalance\(false\)/);
  // No page opens Stripe or resends the order by itself: the catch of
  // placeStripe only shows the message and waits for the next press.
  const placeStripe = checkout.slice(checkout.indexOf('async function placeStripe()'));
  const catchAt = placeStripe.indexOf('} catch (err) {');
  assert.ok(catchAt > 0);
  const catchBlock = placeStripe.slice(catchAt);
  assert.doesNotMatch(catchBlock, /createOrderCheckoutSession\(/);
  assert.doesNotMatch(catchBlock, /window\.location\.assign/);
});

test('checkout totals never include the discount while purchases are paused', () => {
  assert.match(checkout, /setError\(paused \? PKN_PURCHASES_PAUSED_MESSAGE : stripeSessionError\(err\)\);/);
  // The pre-quote lines drop off the fee list; the quote-driven lines follow
  // the server's own numbers (no voucher while paused).
  assert.match(checkout, /<Show when=\{!purchasesPaused\(\) && voucher\(\)\.pkn >= 1\}>/);
  assert.match(checkout, /<Show when=\{!purchasesPaused\(\) && pknDiscountPkn\(\) >= 1\}>/);
  // A pause refusal re-quotes: the tracker reads the switch.
  assert.match(checkout, /purchasesPaused\(\);/);
  // The PKN pay choice falls back to card, as for a refused seller.
  assert.match(checkout, /\(\) => \(preferFiat\(\) \|\| purchasesPaused\(\)\) && payMethod\(\) === 'pkn',/);
});

test('the cart hides the discount while purchases are paused and keeps the saved choice', () => {
  assert.match(cart, /import \{ fetchSellerSettings \} from '@market\/api\.js';/);
  assert.match(cart, /import \{ pknPauseOf \} from '@market\/pkn-pause\.js';/);
  assert.match(cart, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
  assert.match(cart, /const discountPaused = \(\) => pknPause\(\)\?\.purchases === true;/);
  assert.match(cart, /discountPaused=\{discountPaused\(\)\}/);
  assert.doesNotMatch(cart, /setCartUseBalance\(false\)/);
  assert.match(
    basket,
    /const discountOn = \(\) => Boolean\(props\.useBalance && props\.discount\.pkn >= 1 && !props\.discountPaused\);/,
  );
  assert.match(basket, /<Show when=\{props\.signedIn && !props\.discountPaused\}>/);
});