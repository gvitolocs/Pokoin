import { createEffect, createMemo, createRoot, createSignal, runWithOwner } from 'solid-js';
import { cartTotals } from '@market/cart-totals.js';
import {
  CART_KEY,
  CART_MAX,
  SAVED_MAX,
  addCartRow,
  dropSavedRow,
  fromAccountRows,
  removeCartRow,
  setCartRowQty,
} from '@market/cart-rows.js';
import { createCartStorage } from '@market/cart-storage.js';
import { authUser, getBearer, signedIn } from './auth.js';
import { authSession } from './session.js';

export { CART_KEY };

/**
 * The browser cart: same localStorage keys, same row
 * rules (market/src/cart-rows.js), same account-cart sync engine. The basket
 * itself lives in market/src/cart-storage.js, which holds the rows, decides when
 * they are on disk and when another tab's rows come first; the signals publish it
 * and the storage write is coalesced to one per tick, like React's single render.
 */
const browser = typeof window !== 'undefined';

const cart = browser ? createCartStorage({ publish }) : null;
// What the page was last told. A signal shows a new value only after Solid's
// next flush, so a change is compared with these and not with the signals.
let shown = cart ? cart.state() : { items: [], saved: [], gift: false };

const [items, setItems] = createSignal(shown.items);
const [saved, setSaved] = createSignal(shown.saved);
const [gift, setGift] = createSignal(shown.gift);

/** Only the signal whose value moved is written, so a tick of adds renders once. */
function publish(nextItems, nextSaved, nextGift) {
  const was = shown;
  shown = { items: nextItems, saved: nextSaved, gift: nextGift };
  if (nextItems !== was.items) setItems(() => nextItems);
  if (nextSaved !== was.saved) setSaved(() => nextSaved);
  if (nextGift !== was.gift) setGift(nextGift);
}

export const cartItems = items;
export const cartSaved = saved;
export const cartGift = gift;
export const cartCount = () => cartTotals(items()).count;

/** useCart().addItem: a copy already in the cart gains qty; a saved copy moves back. */
export function addCartItem(next) {
  if (!next?.id || !cart) return;
  cart.edit((its, sav) => [addCartRow(its, next), dropSavedRow(sav, next.id)]);
}

/** useCart().setQty: below 1 removes the row. */
export function setCartQty(id, qty) {
  cart?.edit((its) => [setCartRowQty(its, id, qty)]);
}

/** useCart().removeItem. */
export function removeCartItem(id) {
  cart?.edit((its) => [removeCartRow(its, id)]);
}

/**
 * For stores/cart-actions.js (the rest of useCart(), loaded with the commerce
 * pages only): apply `fn(items, saved, gift)` → `[items, saved?, gift?]` to
 * the current lists in one commit.
 */
export function updateCart(fn) {
  cart?.edit(fn);
}

// The rows checkout took out in this page load, for the first join only: the
// account may still hold them, and only this page knows they were paid for.
let paidRows = [];

/** cart-actions.js (settleCheckout) notes what it removed; the sync engine is told. */
export function rememberPaidRows(ids) {
  paidRows = [...new Set([...paidRows, ...(ids || []).map(String)])];
}

export const paidCheckoutIds = () => paidRows;

if (browser) {
  // Another tab changed the cart.
  window.addEventListener('storage', (event) => cart.heard(event));
}

// ---------------------------------------------------------------------------
// Account cart sync: same engine, same triggers.
// Started (and its chunk loaded) after the first paint so a signed-in visit
// does not pull Firebase Auth in before the page is up.
let syncStarted = false;

async function bearer() {
  try {
    return (await getBearer()) || '';
  } catch (_) {
    return '';
  }
}

export async function startCartSync() {
  if (syncStarted || !browser) return;
  syncStarted = true;
  const { createAccountCartSync } = await import('@market/cart-sync-engine.js');
  const engine = createAccountCartSync({
    state: cart.state,
    apply: (state) => {
      cart.commit(state.items.slice(0, CART_MAX), state.saved.slice(0, SAVED_MAX), Boolean(state.gift));
      cart.flushWrite();
    },
    normalize: fromAccountRows,
    bearer,
    refresh: cart.refresh,
    persisted: cart.persisted,
    paidIds: paidCheckoutIds,
  });
  // App-lifetime: detached from whichever owner happened to call this.
  runWithOwner(null, () => createRoot(() => {
    // The account as a memo: writing the sign-in again with the same account is
    // not a change, so a visit asks for the account's basket once.
    const account = createMemo(() => (signedIn() ? String(authUser()?.uid || authSession()?.uid || '') : ''));
    createEffect(account, (owner) => {
      const cancel = engine.begin(owner);
      const unwatch = engine.watch(owner);
      return () => {
        cancel();
        unwatch();
      };
    });
    createEffect(
      () => [account(), items(), saved(), gift()],
      ([owner]) => {
        engine.changed(owner);
      },
    );
  }));
}
