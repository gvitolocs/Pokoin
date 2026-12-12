// The sentence /buy shows above the packages while PKN use is paused: it names
// what is paused and that buying PKN by card still works.

/**
 * The notice for the buy page, read off the page's pause answer. `pause` is
 * `undefined` while the question has not been answered and `null` when it
 * failed; both show nothing. `topUps` plays no part: buying PKN by card stays
 * open whatever it says.
 */
export function buyPauseNotice(pause) {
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
