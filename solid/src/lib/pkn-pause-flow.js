// The four pause decisions /checkout and /wallet make, without a UI framework:
// the page tests walk the events in order against these, so they stay plain
// JavaScript — no Solid, no browser global. The message is imported by relative
// path because `node --test` does not apply the Vite `@market` alias.
import { PKN_TOP_UPS_PAUSED_MESSAGE } from '../../../market/src/pkn-pause.js';

/**
 * Whether the checkout order is digital-only. While purchases are paused the
 * order never is, whatever the buyer's tick holds: the tick box is hidden and
 * the same refusal would come again, so the shipping, the fees and every total
 * read from it follow a mailed order. The tick itself is not written — when the
 * pause ends it counts again.
 */
export function digitalOnly({ nftOnly, cartCanNftOnly, purchasesPaused }) {
  return !purchasesPaused && Boolean(nftOnly) && Boolean(cartCanNftOnly);
}

/**
 * The quote the checkout page keeps after a card refusal. A `pkn_paused`
 * refusal drops the quote on the page — its total carried the PKN discount — so
 * nothing is charged on it until a new quote arrives; another refusal keeps it.
 */
export function quoteAfterCardPause({ paused, quote }) {
  return paused ? null : quote;
}

/**
 * The transaction id the wallet page shows. Only a refusal that came after the
 * PKN were sent brings a newer id, and an empty one never replaces the shown
 * id: a second press on 'Top up' leaves the id the buyer was told to keep.
 */
export function topUpIdShown({ shown, sent }) {
  return sent || shown;
}

/**
 * The message that stands beside a top-up refusal. `pkn_top_ups_paused` shows
 * the pause text next to the transaction id; `run` puts a thrown message on the
 * page and leaves the id alone, so the id is never dropped to show it. Any other
 * refusal answers with an empty message and the page throws the error itself.
 */
export function topUpRefusalMessage(err) {
  return err?.body?.code === 'pkn_top_ups_paused' ? PKN_TOP_UPS_PAUSED_MESSAGE : '';
}