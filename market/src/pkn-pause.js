// The three PKN pause switches (AU-C020). The messages stand word for word as
// the API's refusal messages; the parity test in pokoin-rust counts them here.

export const PKN_PURCHASES_PAUSED_MESSAGE = 'PKN payment is paused for a short time; card payment works';

export const PKN_PAYOUTS_PAUSED_MESSAGE =
  'Withdrawals and exchanges are paused for a short time. Your balance is unchanged.';

export const PKN_TOP_UPS_PAUSED_MESSAGE =
  "PKN top-ups are paused for a short time. Please don't send PKN now. If you already sent some, keep the transaction id. Your balance is unchanged.";

// GET /api/marketplace-seller-settings carries pknPaused; a missing field
// means an older API where nothing is paused.
export function pknPauseOf(data) {
  const paused = data?.pknPaused;
  return {
    purchases: paused?.purchases === true,
    payouts: paused?.payouts === true,
    topUps: paused?.topUps === true,
  };
}