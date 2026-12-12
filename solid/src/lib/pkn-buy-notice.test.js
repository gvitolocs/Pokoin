import assert from 'node:assert/strict';
import test from 'node:test';
import { pknPauseOf } from '../../../market/src/pkn-pause.js';
import { buyPauseNotice } from './pkn-buy-notice.js';

// The sentences of the notice and the empty string, word for word.
const bothPaused =
  "At the moment PKN can't be used to pay for orders or be withdrawn. You can still buy PKN by card; it stays on your balance.";
const purchasesPaused =
  "At the moment PKN can't be used to pay for orders. You can still buy PKN by card; it stays on your balance.";
const payoutsPaused =
  "At the moment PKN can't be withdrawn. You can still buy PKN by card; it stays on your balance.";
const cardSalesPaused =
  "Buying PKN is paused at the moment. Your balance is unchanged. If you've just paid, your PKN will still be added.";

test('paying with PKN and withdrawing PKN both paused is one sentence', () => {
  assert.equal(buyPauseNotice({ purchases: true, payouts: true, topUps: false }), bothPaused);
});

test('only PKN payments paused says PKN cannot pay for orders', () => {
  assert.equal(buyPauseNotice({ purchases: true, payouts: false, topUps: false }), purchasesPaused);
});

test('only PKN withdrawals paused says PKN cannot be withdrawn', () => {
  assert.equal(buyPauseNotice({ purchases: false, payouts: true, topUps: false }), payoutsPaused);
});

test('nothing paused says nothing', () => {
  assert.equal(buyPauseNotice({ purchases: false, payouts: false, topUps: false }), '');
});

test('an answer that has not arrived or that failed says nothing', () => {
  assert.equal(buyPauseNotice(undefined), '');
  assert.equal(buyPauseNotice(null), '');
});

test('top-ups paused alone says nothing', () => {
  assert.equal(buyPauseNotice({ purchases: false, payouts: false, topUps: true }), '');
});

test('an empty settings answer says nothing', () => {
  assert.equal(buyPauseNotice(pknPauseOf({})), '');
});

test('buying PKN by card paused says only that', () => {
  assert.equal(
    buyPauseNotice({ purchases: false, payouts: false, topUps: false, cardSales: true }),
    cardSalesPaused,
  );
});

test('a paused card sale replaces the other sentences', () => {
  assert.equal(
    buyPauseNotice({ purchases: true, payouts: true, topUps: true, cardSales: true }),
    cardSalesPaused,
  );
});

// An older API answers the settings question with the three fields it has: card
// sales are open, the button stays on and no card sentence is shown.
test('a settings answer without cardSales leaves the card open', () => {
  const olderApi = { pknPaused: { purchases: true, payouts: true, topUps: false } };
  assert.equal(pknPauseOf(olderApi).cardSales, false);
  assert.equal(buyPauseNotice(pknPauseOf(olderApi)), bothPaused);
});

test('a settings answer without pknPaused at all leaves the card open', () => {
  assert.equal(pknPauseOf({ pknRefused: [] }).cardSales, false);
  assert.equal(buyPauseNotice(pknPauseOf({ pknRefused: [] })), '');
});
