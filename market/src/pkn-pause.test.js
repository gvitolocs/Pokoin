import assert from 'node:assert/strict';
import test from 'node:test';

import {
  PKN_CRYPTO_PURCHASE_PAUSED_MESSAGE,
  PKN_PAYOUTS_PAUSED_MESSAGE,
  PKN_PURCHASES_PAUSED_MESSAGE,
  PKN_TOP_UPS_PAUSED_MESSAGE,
  pknPauseOf,
} from './pkn-pause.js';

test('the pause messages are word for word', () => {
  assert.equal(
    PKN_PURCHASES_PAUSED_MESSAGE,
    'PKN payment is paused at the moment; card payment works.',
  );
  assert.equal(
    PKN_PAYOUTS_PAUSED_MESSAGE,
    'Withdrawals and exchanges are paused at the moment. Your balance is unchanged.',
  );
  assert.equal(
    PKN_TOP_UPS_PAUSED_MESSAGE,
    "Top-ups from a wallet are paused at the moment. Please don't send PKN now. If you already sent some, keep the transaction id. Your balance is unchanged.",
  );
  // Buying PKN with crypto is refused by the top-up switch, with its own text.
  assert.equal(
    PKN_CRYPTO_PURCHASE_PAUSED_MESSAGE,
    "Buying PKN with crypto is paused at the moment. Please don't send anything now. If you already did, keep the transaction id. Your balance is unchanged.",
  );
});

test('pknPauseOf reads the answer and a missing field means false', () => {
  const open = { purchases: false, payouts: false, topUps: false, cardSales: false };
  for (const data of [undefined, null, {}, { pknPaused: null }, { pknPaused: {} }]) {
    assert.deepEqual(pknPauseOf(data), open);
  }
  assert.deepEqual(pknPauseOf({ pknPaused: { purchases: true } }), {
    purchases: true,
    payouts: false,
    topUps: false,
    cardSales: false,
  });
  assert.deepEqual(pknPauseOf({ pknPaused: { payouts: true, topUps: true } }), {
    purchases: false,
    payouts: true,
    topUps: true,
    cardSales: false,
  });
  // Only `true` pauses: an older API answer or a stray value never does.
  assert.deepEqual(pknPauseOf({ pknPaused: { purchases: 'yes', payouts: 1, topUps: null } }), open);
  assert.deepEqual(pknPauseOf({ pknPaused: { cardSales: true } }), {
    purchases: false,
    payouts: false,
    topUps: false,
    cardSales: true,
  });
});