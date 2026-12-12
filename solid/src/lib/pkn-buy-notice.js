// The sentence /buy shows above the packages while PKN use is paused. It names
// what is paused; buying PKN by card has its own switch, and when that one is
// paused it is the only thing the notice says.

import { PKN_CARD_SALES_PAUSED_MESSAGE } from '../../../market/src/pkn-pause.js';

/**
 * The notice for the buy page, read off the page's pause answer. `pause` is
 * `undefined` while the question has not been answered and `null` when it
 * failed; both show nothing. A paused card sale replaces the other sentences;
 * `topUps` plays no part.
 */
export function buyPauseNotice(pause) {
  if (pause?.cardSales === true) {
    return PKN_CARD_SALES_PAUSED_MESSAGE;
  }
  const purchasesPaused = pause?.purchases === true;
  const payoutsPaused = pause?.payouts === true;
  if (purchasesPaused && payoutsPaused) {
    return "At the moment PKN can't be used to pay for orders or be withdrawn. You can still buy PKN by card; it stays on your balance.";
  }
  if (purchasesPaused) {
    return "At the moment PKN can't be used to pay for orders. You can still buy PKN by card; it stays on your balance.";
  }
  if (payoutsPaused) {
    return "At the moment PKN can't be withdrawn. You can still buy PKN by card; it stays on your balance.";
  }
  return '';
}
