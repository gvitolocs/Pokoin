/** The submission key — the name one listing send carries to the server.
 *
 * `POST /api/marketplace-listings` takes an optional `submissionKey` of 8 to 80
 * characters of `[A-Za-z0-9_-]` and applies it once: the same key with the same
 * body answers 200 with the listing the first send made, so a send whose answer
 * never arrived is not a second listing. The holder keeps one key until the
 * server settles it — a success, or one of the two 409 codes: the reused one
 * names the listing the key made, the gone one says that listing is no more.
 * After anything else the key stays for the next send, since the answer that is missing
 * may be a listing that went through: a lost connection, a timeout, a 5xx, every
 * other 4xx, and a form whose price or any other field moved in between.
 *
 * A key is a name the browser has to make for itself. A page that cannot make one
 * sends no key at all and lists the card the way it did before this existed. */

import { newRequestId } from './wallet-request-id.js';

/** The two 409 codes that settle a key: its listing exists, or that listing is gone. */
const SUBMISSION_CODES = ['submission_key_reused', 'submission_listing_gone'];

/** Where a listing lives while no link is in front of the seller. */
const MYPOKOIN_HINT = 'You find it under MyPokoin.';

/** A new key: the v4 UUID text the listings API accepts, `crypto.randomUUID` when
 * the page has it and a v4 UUID from `crypto.getRandomValues` when it does not.
 * A page with neither makes no key, which is the empty string. */
export function newSubmissionKey() {
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID();
  }
  if (typeof globalThis.crypto?.getRandomValues !== 'function') {
    return '';
  }
  return newRequestId();
}

/**
 * One submission key per listing send: `key()` gives this holder its key, made on
 * first use and the same on every send after it, and `settle()` spends it so the
 * next send names a listing of its own. Two holders never share a key, so two rows
 * of one card are never the same send. `key()` is empty on a page that cannot make
 * a key, and an empty key is never sent.
 */
export function createSubmissionKey(newKey = newSubmissionKey) {
  let submissionKey = '';
  return {
    key() {
      if (!submissionKey) submissionKey = newKey();
      return submissionKey;
    },
    /** The server settled this key, so what is sent next is another listing. */
    settle() {
      submissionKey = '';
    },
  };
}

/** True when this failure is the server settling a key it was sent. A success
 * settles it too; nothing else does, so the key rides on to the next send. */
export function settlesSubmissionKey(err) {
  return Number(err?.status) === 409 && SUBMISSION_CODES.includes(String(err?.body?.code || ''));
}

/**
 * What a settled send says about the listing it made: its id, which the server
 * names for `submission_key_reused` and may leave out once that listing is gone,
 * the line the seller is shown, and the same line for a surface that shows no link
 * to that listing and so has to name where it is. The card is listed, this send
 * changed nothing, and the price is changed on the listing that exists. Null for
 * every other failure, whose message comes from the error itself.
 */
export function listingAlreadySent(err) {
  if (!settlesSubmissionKey(err)) return null;
  const gone = String(err?.body?.code || '') === 'submission_listing_gone';
  const listingId = String(err?.body?.listingId ?? err?.listingId ?? '').trim();
  const line = gone
    ? 'You listed this card a moment ago, but that listing is gone. Press the button again to list it once more.'
    : 'This card is already listed. Open that listing to change its price. Press the button again only if you want to list another copy.';
  return {
    listingId,
    line,
    boardLine: gone ? line : `${line} ${MYPOKOIN_HINT}`,
  };
}

/**
 * Where a listing is edited: the MyPokoin board takes this id in `?listing=` and
 * opens its row editor on that listing.
 */
export function listingEditHref(listingId) {
  return `/mypokoin?listing=${encodeURIComponent(String(listingId ?? '').trim())}`;
}
