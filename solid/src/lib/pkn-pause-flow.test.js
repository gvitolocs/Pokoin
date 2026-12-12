import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import {
  checkoutParcelShipping,
  checkoutSellerParcels,
  checkoutShipOptions,
} from '../../../market/src/checkout-model.js';
import { PKN_TOP_UPS_PAUSED_MESSAGE } from '../../../market/src/pkn-pause.js';
import {
  digitalOnly,
  quoteAfterCardPause,
  topUpIdShown,
  topUpRefusalMessage,
} from './pkn-pause-flow.js';

// The four pause decisions the pages make, walked in the order the events
// happen, plus a source pin per page so a helper cannot drift away from it.
const checkout = fs.readFileSync(new URL('../pages/Checkout.jsx', import.meta.url), 'utf8');
const wallet = fs.readFileSync(new URL('../pages/Wallet.jsx', import.meta.url), 'utf8');

// One seller in Italy shipping one card to Denmark: the lane the checkout page
// books when the order is mailed.
const parcels = checkoutSellerParcels([
  { id: '1', listingId: 'l1', sellerUid: 'red', sellerName: 'redshakkio', sellerCountry: 'IT', pricePkn: 200, qty: 1 },
]);
const ticked = { nftOnly: true, cartCanNftOnly: true };

test('a pause that arrives late makes the ticked order a mailed one and the tick comes back', () => {
  // The buyer ticks 'Digital only' while purchases are open: the order is
  // digital-only and nothing is mailed.
  assert.equal(digitalOnly({ ...ticked, purchasesPaused: false }), true);
  const digital = checkoutParcelShipping({ nft: true, sellerParcels: parcels, buyerCountry: 'DK', allowUntracked: true });
  assert.deepEqual(digital, { parcels: [], services: {}, cents: 0, missing: 0 });
  assert.deepEqual(checkoutShipOptions({ nft: true, sellerParcels: parcels, buyerCountry: 'DK', allowUntracked: true }), []);

  // The pause arrives late (or a pkn_paused refusal sets it): the order is never
  // digital-only, whatever the tick holds, and the tick itself is not written.
  assert.equal(digitalOnly({ ...ticked, purchasesPaused: true }), false);
  assert.equal(ticked.nftOnly, true);

  // Everything read from nft() follows a mailed order again: the parcel shipping
  // and the ship options are the ones of a mailed order, not zeros.
  const mailed = checkoutParcelShipping({
    nft: digitalOnly({ ...ticked, purchasesPaused: true }),
    sellerParcels: parcels,
    buyerCountry: 'DK',
    allowUntracked: true,
  });
  assert.equal(mailed.parcels.length, 1);
  assert.equal(mailed.missing, 0);
  assert.equal(mailed.services.red, 'untracked');
  assert.ok(mailed.cents > 0);
  assert.ok(checkoutShipOptions({
    nft: digitalOnly({ ...ticked, purchasesPaused: true }),
    sellerParcels: parcels,
    buyerCountry: 'DK',
    allowUntracked: true,
  }).length >= 1);

  // The pause ends: the buyer's tick counts again, untouched.
  assert.equal(digitalOnly({ ...ticked, purchasesPaused: false }), true);
  assert.equal(checkoutParcelShipping({
    nft: digitalOnly({ ...ticked, purchasesPaused: false }),
    sellerParcels: parcels,
    buyerCountry: 'DK',
    allowUntracked: true,
  }).parcels.length, 0);
});

test('a pkn_paused refusal from the card path drops the quote until a new one arrives', () => {
  // A quote is on the page and its total is what enables the pay button:
  // canPayStripe reads quote()?.grandTotalCents and the button is disabled on
  // !canPayStripe().
  let quote = { grandTotalCents: 1250, preview: false };
  assert.equal(Boolean(quote?.grandTotalCents), true);

  // The card path refuses with pkn_paused: the page marks purchases paused and
  // drops the quote, so nothing is charged on the old total.
  quote = quoteAfterCardPause({ paused: true, quote });
  assert.equal(quote, null);
  assert.equal(Boolean(quote?.grandTotalCents), false);

  // A refusal that is not a pause leaves the quote on the page.
  assert.equal(quoteAfterCardPause({ paused: false, quote: { grandTotalCents: 1 } }).grandTotalCents, 1);

  // The pause re-quotes, the new total arrives and the buyer can pay again.
  quote = { grandTotalCents: 1300, preview: false };
  assert.equal(Boolean(quote?.grandTotalCents), true);
});

test('a second press on Top up keeps the transaction id the page shows', () => {
  // A refusal after the PKN were sent: the page shows the new id.
  let shown = topUpIdShown({ shown: '', sent: 'id-A' });
  assert.equal(shown, 'id-A');

  // 'Top up' is pressed again and the attempt runs: no newer id has arrived, so
  // the id the page told the buyer to keep is still the one it shows.
  shown = topUpIdShown({ shown, sent: '' });
  assert.equal(shown, 'id-A');

  // Only a newer id from a later refusal replaces it.
  assert.equal(topUpIdShown({ shown, sent: 'id-B' }), 'id-B');
  assert.equal(topUpIdShown({ shown: 'id-B', sent: '' }), 'id-B');
});

test('a top-up refusal after the PKN were sent shows the pause message beside the id', () => {
  // The PKN were sent and the API refuses: the page keeps the id ...
  const shown = topUpIdShown({ shown: '', sent: 'id-A' });
  assert.equal(shown, 'id-A');

  // ... and the pause message stands beside it, thrown so `run` puts it on the
  // page and leaves the id alone.
  const message = topUpRefusalMessage({ body: { code: 'pkn_top_ups_paused' } });
  assert.equal(message, PKN_TOP_UPS_PAUSED_MESSAGE);

  // Any other refusal answers with no message of its own, and the page throws
  // the error it got.
  assert.equal(topUpRefusalMessage({ body: { code: 'already_credited' } }), '');
  assert.equal(topUpRefusalMessage(undefined), '');
});

test('checkout asks the flow helpers for the pause decisions', () => {
  assert.match(checkout, /import \{ digitalOnly, quoteAfterCardPause \} from '\.\.\/lib\/pkn-pause-flow\.js';/);
  assert.match(
    checkout,
    /const nft = \(\) => digitalOnly\(\{ nftOnly: nftOnly\(\), cartCanNftOnly: cartCanNftOnly\(\), purchasesPaused: purchasesPaused\(\) \}\);/,
  );
  // The quote goes with the pause, inside the branch that marks it paused.
  assert.match(checkout, /setQuote\(quoteAfterCardPause\(\{ paused, quote: quote\(\) \}\)\);/);
});

test('wallet asks the flow helpers for the top-up id and never blanks it', () => {
  assert.match(wallet, /import \{ topUpIdShown, topUpRefusalMessage \} from '\.\.\/lib\/pkn-pause-flow\.js';/);
  assert.match(
    wallet,
    /setSentTopUpHash\(topUpIdShown\(\{ shown: sentTopUpHash\(\), sent: hash \}\)\);/,
  );
  assert.match(wallet, /const message = topUpRefusalMessage\(err\);/);
  assert.match(wallet, /throw new Error\(message\);/);
  // The handler writes no empty id, so a second press keeps the one shown.
  assert.doesNotMatch(wallet, /setSentTopUpHash\(''\)/);
});