// Signed-in cart sync engine, framework-free: the browser cart (localStorage,
// instant) and the account cart (GET/PUT /api/marketplace-cart-sync) kept in
// step, so the same cart, Saved for later and gift flag follow the buyer
// across devices. Signed out, or with the API unreachable, the cart simply
// stays local. solid/src/stores/cart.js drives it; the rules are in cart-model.js.

import { fetchAccountCart, saveAccountCart } from './cart-api.js';
import { cartSignature, cartSnapshot, mergeCartStates } from './cart-model.js';
import { SYNC_KEY } from './cart-rows.js';

const SAVE_DELAY_MS = 800;

function readMeta() {
  try {
    const meta = JSON.parse(localStorage.getItem(SYNC_KEY) || 'null');
    return meta && typeof meta === 'object' ? meta : {};
  } catch (_) {
    return {};
  }
}

/** Whether the record is on disk, which is what tells the next visit what was synced. */
function writeMeta(meta) {
  try {
    localStorage.setItem(SYNC_KEY, JSON.stringify(meta));
    return true;
  } catch (_) {
    /* private mode: sync state lives in memory */
    return false;
  }
}

/** The ids of a basket, which is all the record needs of lines it is about to send. */
function basketIds(basket) {
  return [...new Set([...(basket?.items || []), ...(basket?.saved || [])]
    .map((row) => String(row?.id || '')).filter(Boolean))];
}

/** Ids of a stored list, which holds plain ids as easily as rows. */
function rowIdsOf(rows) {
  return (Array.isArray(rows) ? rows : [])
    .map((row) => (typeof row === 'string' ? row : String(row?.id || ''))).filter(Boolean);
}

/**
 * @param {object} opts
 * @param {() => {items, saved, gift}} opts.state the current local cart
 * @param {(state: {items, saved, gift}) => void} opts.apply replace local state
 * @param {(rows: Array) => Array} opts.normalize server rows → cart rows
 * @param {() => Promise<string>} opts.bearer a token, or '' (never throws)
 * @param {() => void} [opts.refresh] take the rows another tab wrote, before a join or a save
 * @param {() => boolean} [opts.persisted] storage holds these rows, so a basket may be remembered
 * @param {() => Array} [opts.paidIds] rows checkout took out in this page load
 */
export function createAccountCartSync({ state, apply, normalize, bearer, refresh, persisted, paidIds }) {
  let syncedSig = null;
  let readyFor = '';
  let timer = 0;
  let saving = false;
  let again = false;
  // One turn per begin: the store starts a new turn for every account it moves to,
  // and a run whose turn is over answers a page that moved on — it changes nothing,
  // neither the page nor the record. `signedInHere` is what makes a sign-out real.
  let turnId = 0;
  let runningTurn = 0;
  let signedInHere = false;

  function remoteState(cart) {
    return {
      items: normalize(cart?.items || []),
      saved: normalize(cart?.saved || []),
      gift: Boolean(cart?.gift),
      rev: Number(cart?.rev) || 0,
    };
  }

  function adopt(next) {
    if (cartSignature(next) !== cartSignature(state())) apply(next);
    syncedSig = cartSignature(next);
  }

  /**
   * The record for `uid` at `rev`, with `basket` remembered as the one the account
   * holds there. It is skipped when the record on disk already shows a newer
   * revision of this account — a quicker tab wrote the same truth — and, with
   * `keepOwner`, when the record belongs to another account by now. The snapshot is
   * left out when storage does not hold these rows, and a join releases the ids the
   * previous account held back. `over` is the account's own word in an answer: it
   * is written even over a newer revision, since a save that keeps meeting a 409
   * would never end. `sent` is what a save in flight carries; leaving it out means
   * the basket reached the account, or the answer became the ground.
   */
  function record(uid, rev, dirty, basket, { keepOwner = false, sent = null, over = false } = {}) {
    const meta = readMeta();
    if (keepOwner && meta.uid !== uid) return false;
    if (!over && meta.uid === uid && (Number(meta.rev) || 0) > rev) return false;
    const next = { ...meta, uid, rev, dirty };
    delete next.own;
    if (basket && (persisted ? persisted() !== false : true)) next.synced = cartSnapshot(basket);
    else next.synced = null;
    if (sent) next.sent = sent;
    else delete next.sent;
    return writeMeta(next);
  }

  /**
   * A save is on its way: the record says so, and which ids it carries. Those
   * already named stay in the list — a lost answer must not make its lines look
   * untouched again. A record that carries another account's name is not this
   * tab's to move: another tab signed in.
   */
  function markSent(uid, ids, { fresh = false } = {}) {
    const meta = readMeta();
    if (meta.uid && meta.uid !== uid) return;
    const held = fresh || meta.uid !== uid ? [] : rowIdsOf(meta.sent);
    writeMeta({ ...meta, uid, dirty: true, sent: [...new Set([...held, ...ids])] });
  }

  const paid = () => (paidIds ? paidIds() : []);

  async function flush(owner, mine) {
    if (!owner || readyFor !== owner) return;
    if (saving) {
      again = true;
      return;
    }
    saving = true;
    try {
      const token = await bearer();
      if (!token || turnId !== mine || readyFor !== owner) return;
      // A full or blocked storage does not hold the cart back: rows and record on
      // disk are then both old, and still fit each other.
      if (refresh) refresh();
      const current = state();
      const sig = cartSignature(current);
      if (sig === syncedSig) return;
      const meta = readMeta();
      if (meta.uid && meta.uid !== owner) return;
      const baseRev = Number(meta.rev) || 0;
      markSent(owner, basketIds(current));
      // While a save is on its way, and after its answer is lost, nobody knows what
      // the account holds: a line added and taken again is not the old equality.
      syncedSig = null;
      try {
        const cart = await saveAccountCart(token, { ...current, baseRev });
        syncedSig = sig;
        // The basket that was sent, not whatever this tab holds by now. A save that
        // lands after the account signed out still updates the record, as long as
        // the record is still that account's.
        record(owner, Number(cart?.rev) || baseRev, cartSignature(state()) !== sig, current, { keepOwner: true });
      } catch (error) {
        if (error.status !== 409 || !error.body?.cart) {
          // The request never landed: what was sent stays the difference to make up.
          return;
        }
        if (turnId !== mine || readyFor !== owner) return;
        // Another device saved first: fold our edits into theirs, save once more.
        const remote = remoteState(error.body.cart);
        const { state: merged } = mergeCartStates(state(), remote, readMeta(), owner, paid());
        adopt(merged);
        record(owner, remote.rev, true, remote, { over: true });
        markSent(owner, basketIds(merged), { fresh: true });
        const mergedSig = cartSignature(merged);
        syncedSig = null;
        try {
          const cart = await saveAccountCart(token, { ...merged, baseRev: remote.rev });
          syncedSig = mergedSig;
          record(owner, Number(cart?.rev) || remote.rev, cartSignature(state()) !== mergedSig, merged, { keepOwner: true });
        } catch (second) {
          if (second.status !== 409 || !second.body?.cart || turnId !== mine || readyFor !== owner) return;
          // The retry lost the race too. The buyer's edit joins the newer copy once
          // more and stays on the page: nothing goes out until the next edit, the
          // next `online`, or the tab coming back.
          const newer = remoteState(second.body.cart);
          const { state: joined } = mergeCartStates(state(), newer, readMeta(), owner, paid());
          adopt(joined);
          // The page holds a difference the account has never seen.
          syncedSig = null;
          record(owner, newer.rev, true, newer, { over: true });
        }
      }
    } finally {
      saving = false;
      if (again) {
        again = false;
        schedule(owner);
      }
    }
  }

  function schedule(owner) {
    window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      void flush(owner, turnId);
    }, SAVE_DELAY_MS);
  }

  /** Sign-out in the open page: the lines held here now belong to the account leaving. */
  function holdRows() {
    const basket = state();
    writeMeta({
      ...readMeta(),
      own: basketIds(basket),
    });
  }

  /** First exchange for this account: fetch, join or adopt, save if needed. Returns cancel. */
  function begin(uid) {
    readyFor = '';
    const mine = ++turnId;
    runningTurn = uid ? mine : 0;
    if (!uid) {
      // Only a page that held an account signs lines back to it: a guest's cart
      // belongs to whoever they sign in to.
      if (signedInHere) holdRows();
      return () => {};
    }
    signedInHere = true;
    (async () => {
      try {
        const token = await bearer();
        if (!token || turnId !== mine) return;
        let cart;
        try {
          cart = await fetchAccountCart(token);
        } catch (_) {
          return; // API missing or offline: the next `online` or return to the tab asks again.
        }
        if (turnId !== mine) return;
        if (refresh) refresh();
        const remote = remoteState(cart);
        const meta = readMeta();
        const knownRev = Math.max(remote.rev, meta.uid === uid ? Number(meta.rev) || 0 : 0);
        const staleAnswer = meta.uid === uid && remote.rev < (Number(meta.rev) || 0);
        const { state: merged, save } = mergeCartStates(state(), remote, meta, uid, paid());
        if (turnId !== mine) return;
        adopt(merged);
        readyFor = uid;
        if (save) {
          // The account's basket as it answered, until this browser's save lands.
          // An older copy is not the ground: the record keeps what it knew.
          if (!staleAnswer) record(uid, knownRev, true, remote, { sent: null });
          syncedSig = null;
          void flush(uid, mine);
          return;
        }
        record(uid, knownRev, false, merged);
      } finally {
        if (runningTurn === mine) runningTurn = 0;
      }
    })();
    return () => {
      if (turnId === mine) turnId += 1;
    };
  }

  /** Every later edit (add, qty, tick, save for later, live price patch): save soon. */
  function changed(uid) {
    if (!uid || readyFor !== uid) return;
    if (cartSignature(state()) === syncedSig) return;
    const meta = readMeta();
    // An edit is not a save: what was sent stays sent, and only the difference is
    // marked. A record of another account is not this tab's to move.
    if (!meta.uid || meta.uid === uid) writeMeta({ ...meta, uid, dirty: true });
    schedule(uid);
  }

  /**
   * Back online / back on the tab: ask again when the first exchange never
   * landed, else push what is still unsaved. One attempt per event, no timer.
   */
  function watch(uid) {
    if (!uid) return () => {};
    const retry = () => {
      if (document.visibilityState === 'hidden') return;
      if (readyFor !== uid) {
        // A run of this turn is already on its way: this event asks nothing.
        if (runningTurn !== turnId) begin(uid);
        return;
      }
      if (readMeta().dirty) schedule(uid);
    };
    window.addEventListener('online', retry);
    document.addEventListener('visibilitychange', retry);
    return () => {
      window.removeEventListener('online', retry);
      document.removeEventListener('visibilitychange', retry);
      window.clearTimeout(timer);
    };
  }

  return { begin, changed, watch };
}
