// The four PKN pause switches (AU-C020). The messages stand word for word as
// the API's refusal messages; the parity test in pokoin-rust counts them here.

export const PKN_PURCHASES_PAUSED_MESSAGE =
  'PKN payment is paused at the moment; card payment works.';

export const PKN_PAYOUTS_PAUSED_MESSAGE =
  'Withdrawals and exchanges are paused at the moment. Your balance is unchanged.';

export const PKN_TOP_UPS_PAUSED_MESSAGE =
  "Top-ups from a wallet are paused at the moment. Please don't send PKN now. If you already sent some, keep the transaction id. Your balance is unchanged.";

// Buying PKN with crypto is a top-up from a wallet: the same switch refuses it,
// with a text of its own.
export const PKN_CRYPTO_PURCHASE_PAUSED_MESSAGE =
  "Buying PKN with crypto is paused at the moment. Please don't send anything now. If you already did, keep the transaction id. Your balance is unchanged.";

// Buying PKN by card is its own switch: the three above say nothing about it.
export const PKN_CARD_SALES_PAUSED_MESSAGE =
  "Buying PKN is paused at the moment. Your balance is unchanged. If you've just paid, your PKN will still be added.";

// GET /api/marketplace-seller-settings carries pknPaused; a missing field
// means an older API where nothing is paused.
export function pknPauseOf(data) {
  const paused = data?.pknPaused;
  return {
    purchases: paused?.purchases === true,
    payouts: paused?.payouts === true,
    topUps: paused?.topUps === true,
    cardSales: paused?.cardSales === true,
  };
}