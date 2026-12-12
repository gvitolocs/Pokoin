// The browser cart's storage half: the basket this page holds, whether it is on
// disk, and the rows another tab wrote. No UI framework in here, so the sync
// engine runs against this file in a test exactly as it does in the page; the
// signals and the account exchange live in solid/src/stores/cart.js. The reads
// and writes of localStorage are in market/src/cart-rows.js.

import {
  CART_KEY,
  GIFT_KEY,
  SAVED_KEY,
  forgetSyncedBasket,
  readCartGift,
  readCartRows,
  readStoredCartRaw,
  writeCartFlag,
  writeCartRows,
  writeSavedRows,
} from './cart-rows.js';

/**
 * @param {object} opts
 * @param {(items: Array, saved: Array, gift: boolean) => void} opts.publish hand the new basket to the page
 */
export function createCartStorage({ publish }) {
  let items = readCartRows(CART_KEY);
  let saved = readCartRows(SAVED_KEY);
  let gift = readCartGift();
  let writeQueued = false;
  // Whether storage really holds this basket, and the exact text it holds: a
  // remembered basket only means something while the rows are on disk, and
  // storage's rows only mean something while this page did not write them.
  let written = readStoredCartRaw();
  let rowsStored = Boolean(written);
  // A load whose rows are not on disk has no basket to remember, and ours becomes
  // the basket on disk: without this the record still describes lines nobody can
  // check, and the first join reads them back into the account.
  if (!rowsStored) {
    forgetSyncedBasket();
    persist();
  }

  function persist() {
    writeQueued = false;
    const flagOk = writeCartFlag(GIFT_KEY, gift ? '1' : '');
    const itemsOk = writeCartRows(items);
    const savedOk = writeSavedRows(saved);
    rowsStored = itemsOk && savedOk && flagOk;
    written = rowsStored ? readStoredCartRaw() : null;
    // Rows that did not land make the remembered basket a description of nothing.
    if (!rowsStored) forgetSyncedBasket();
  }

  function persistSoon() {
    if (writeQueued) return;
    writeQueued = true;
    queueMicrotask(persist);
  }

  /** Storage's basket into memory, with no write back: that is where it came from. */
  function adoptStored() {
    items = readCartRows(CART_KEY);
    saved = readCartRows(SAVED_KEY);
    gift = readCartGift();
    publish(items, saved, gift);
    written = readStoredCartRaw();
    rowsStored = true;
  }

  /**
   * Storage holds the newest word when it carries text this page did not write, so
   * an edit starts from it. The text is compared first and parsed only when it
   * differs, which leaves a burst of adds in one tick doing the read once.
   */
  function fromStorage() {
    if (writeQueued || !rowsStored || !written) return;
    const held = readStoredCartRaw();
    // Storage emptied (a sign-out, a cleared site) is not an empty basket: what
    // this page holds stays, and the sync engine writes it back.
    if (!held) return;
    if (held.items === written.items && held.saved === written.saved && held.gift === written.gift) return;
    adoptStored();
  }

  /** What the sync engine calls before every join and every save. */
  function refresh() {
    if (writeQueued) persist();
    if (!readStoredCartRaw()) {
      rowsStored = false;
      written = null;
      persist();
      return;
    }
    fromStorage();
    if (!rowsStored) persist();
  }

  /** One basket at a time; the write is collected into one per tick. */
  function commit(nextItems, nextSaved = saved, nextGift = gift) {
    if (nextItems === items && nextSaved === saved && nextGift === gift) return;
    items = nextItems;
    saved = nextSaved;
    gift = nextGift;
    publish(items, saved, gift);
    persistSoon();
  }

  /** `fn(items, saved, gift)` → `[items, saved?, gift?]`, starting from storage. */
  function edit(fn) {
    fromStorage();
    const [nextItems, nextSaved = saved, nextGift = gift] = fn(items, saved, gift);
    commit(nextItems, nextSaved, nextGift);
  }

  return {
    state: () => ({ items, saved, gift }),
    commit,
    edit,
    refresh,
    persisted: () => rowsStored,
    /** The `storage` event, once the keys this basket owns are named. */
    heard(event) {
      if (event?.key && event.key !== CART_KEY && event.key !== SAVED_KEY && event.key !== GIFT_KEY) return;
      // Storage emptied (a sign-out, a cleared site) is not an empty basket.
      if (!readStoredCartRaw()) return;
      adoptStored();
    },
    /** The sync engine records a basket as soon as it returns: it has to be on disk. */
    flushWrite() {
      if (writeQueued) persist();
    },
  };
}
