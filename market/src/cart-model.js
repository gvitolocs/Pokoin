// Pure cart rules behind the Amazon-layout /cart: which rows check out,
// seller parcels, live-listing reconcile, the Saved-for-later moves,
// Buy-it-again and how the browser basket meets the account basket. Shipping
// previews live in cart-shipping.js. No React — node:test covers them.

import { pknBalanceVoucher } from './checkout-fees.js';
import { isSoldOrder } from './order-status.js';
import { conditionTone, listingLanguageCode } from './listing-meta.js';
import { CART_MAX, SAVED_MAX } from './cart-rows.js';
import { cartTotals, isSelected, rowQty, rowTotalPkn } from './cart-totals.js';

export { cartTotals, isSelected, rowQty, rowTotalPkn };

/** "Deselect all items" when every row is ticked, otherwise "Select all items". */
export function nextSelectAll(items = []) {
  return !(items.length > 0 && items.every(isSelected));
}

export function sellerKeyOf(row) {
  const uid = String(row?.sellerUid || '').trim();
  if (uid) return uid;
  return `name:${String(row?.sellerName || 'pokoin').trim().toLowerCase()}`;
}

/** One group per seller in first-seen order — each group ships as one parcel. */
export function groupBySeller(items = []) {
  const groups = new Map();
  for (const row of items || []) {
    const key = sellerKeyOf(row);
    let group = groups.get(key);
    if (!group) {
      group = {
        key,
        sellerUid: String(row?.sellerUid || ''),
        sellerName: String(row?.sellerName || ''),
        sellerUsername: String(row?.sellerUsername || ''),
        sellerCountry: '',
        rows: [],
        count: 0,
        selectedCount: 0,
        subtotalPkn: 0,
        selectedSubtotalPkn: 0,
      };
      groups.set(key, group);
    }
    const qty = rowQty(row);
    group.rows.push(row);
    group.count += qty;
    group.subtotalPkn += rowTotalPkn(row);
    if (isSelected(row)) {
      group.selectedCount += qty;
      group.selectedSubtotalPkn += rowTotalPkn(row);
    }
    group.sellerCountry = group.sellerCountry || String(row?.sellerCountry || '').trim().toUpperCase();
    group.sellerUsername = group.sellerUsername || String(row?.sellerUsername || '');
    group.sellerName = group.sellerName || String(row?.sellerName || '');
  }
  return [...groups.values()];
}

function liveStock(offer) {
  return Math.max(0, Math.trunc(Number(offer?.quantityAvailable ?? offer?.quantity_available) || 0));
}

function facetKey(row) {
  return [
    conditionTone(row?.condition) || 'nm',
    listingLanguageCode(row?.language) || '',
    row?.reverse ? 'r' : '',
    row?.firstEdition ? '1' : '',
    row?.graded ? `g:${row?.gradingCompany || ''}:${row?.grade || ''}` : '',
    row?.signed ? 's' : '',
  ].join('|');
}

/** Other live copies of the same printing, condition, language and finish, cheapest first. */
export function equivalentCopies(row, listings = [], { excludeSellerUid = '' } = {}) {
  const want = facetKey(row);
  const own = String(row?.listingId || '');
  const skip = String(excludeSellerUid || '');
  return (listings || [])
    .filter((offer) => {
      const id = String(offer?.id || '');
      if (!id || id === own) return false;
      if (skip && String(offer?.sellerUid || '') === skip) return false;
      if (liveStock(offer) < 1 || !(Number(offer?.pricePkn) > 0)) return false;
      return facetKey(offer) === want;
    })
    .sort((a, b) => Number(a.pricePkn) - Number(b.pricePkn));
}

/** The cheapest equivalent copy, only when it beats this row's price. */
export function cheaperCopy(row, listings = [], options = {}) {
  const price = Number(row?.pricePkn) || 0;
  if (!(price > 0)) return null;
  const best = equivalentCopies(row, listings, options)[0] || null;
  return best && Number(best.pricePkn) < price ? best : null;
}

/**
 * Compare one cart row with its card's live native listings. `complete`
 * means the call returned the whole book, so a missing listing id really
 * sold or was withdrawn; otherwise a miss stays "unknown".
 *
 * Returns { status: ok | gone | unknown, patch, priceChange, qtyCapped, stock, cheaper }.
 * The patch is what the cart row should hold now: live price, live stock,
 * quantity capped at stock, and a gone row unticked so checkout cannot fail on it.
 * For a gone row `cheaper` is the cheapest equivalent copy at any price — the replacement.
 */
export function reconcileRow(row, listings = [], { complete = true, excludeSellerUid = '' } = {}) {
  const rows = Array.isArray(listings) ? listings : [];
  const id = String(row?.listingId || '');
  const live = id ? rows.find((offer) => String(offer?.id || '') === id) : null;
  const stock = live ? liveStock(live) : 0;
  if (!live || stock < 1) {
    if (!live && !complete) {
      return {
        status: 'unknown',
        patch: {},
        priceChange: null,
        qtyCapped: null,
        stock: null,
        cheaper: cheaperCopy(row, rows, { excludeSellerUid }),
      };
    }
    const patch = {};
    if (!row?.unavailable) patch.unavailable = true;
    if (isSelected(row)) patch.selected = false;
    return {
      status: 'gone',
      patch,
      priceChange: null,
      qtyCapped: null,
      stock: 0,
      cheaper: equivalentCopies(row, rows, { excludeSellerUid })[0] || null,
    };
  }
  const cheaper = cheaperCopy({ ...row, pricePkn: Number(live.pricePkn) || row?.pricePkn }, rows, { excludeSellerUid });
  const patch = {};
  const was = Number(row?.pricePkn) || 0;
  const now = Number(live.pricePkn) || 0;
  if (now > 0 && now !== was) patch.pricePkn = now;
  const cap = Math.min(99, stock);
  if (cap !== Number(row?.stock)) patch.stock = cap;
  const qty = rowQty(row) || 1;
  if (qty > cap) patch.qty = cap;
  const accepts = live.sellerAcceptsPkn !== false;
  if (accepts !== (row?.sellerAcceptsPkn !== false)) patch.sellerAcceptsPkn = accepts;
  if (row?.unavailable) patch.unavailable = false;
  return {
    status: 'ok',
    patch,
    priceChange: patch.pricePkn ? { from: was, to: now } : null,
    qtyCapped: patch.qty ? { from: qty, to: cap } : null,
    stock,
    cheaper,
  };
}

/** Live listings for one card → price, stock, qty cap, sold-out flag on its rows (same array when unchanged). */
export function patchLiveRows(rows, cardId, entry, options) {
  const id = String(cardId || '');
  let changed = false;
  const next = rows.map((row) => {
    if (String(row.cardId) !== id) return row;
    const { patch } = reconcileRow(row, entry?.listings, { complete: entry?.complete !== false, ...options });
    if (!patch || !Object.keys(patch).length) return row;
    changed = true;
    return { ...row, ...patch };
  });
  return changed ? next : rows;
}

/**
 * Amazon's "Important messages about items in your basket" for one card's
 * live check: price moved, quantity capped at the seller's stock, copy sold.
 */
export function liveMessages(rows = [], entry = {}, options = {}) {
  const out = [];
  for (const row of rows || []) {
    const result = reconcileRow(row, entry.listings, { complete: entry.complete !== false, ...options });
    const base = {
      rowId: row.id,
      cardId: String(row.cardId || ''),
      name: String(row.name || 'Card'),
      sellerName: String(row.sellerName || ''),
      sellerUsername: String(row.sellerUsername || ''),
      href: row.href || '',
    };
    if (result.status === 'gone' && !row.unavailable) {
      out.push({ ...base, id: `${row.id}:gone`, kind: 'gone' });
      continue;
    }
    if (result.priceChange) {
      out.push({
        ...base,
        id: `${row.id}:price`,
        kind: result.priceChange.to > result.priceChange.from ? 'price_up' : 'price_down',
        from: result.priceChange.from,
        to: result.priceChange.to,
      });
    }
    if (result.qtyCapped) {
      out.push({ ...base, id: `${row.id}:qty`, kind: 'qty', from: result.qtyCapped.from, to: result.qtyCapped.to });
    }
  }
  return out;
}

/** Amazon "Was:" — the price when this copy first went in the cart, if it has dropped since. */
export function priceDrop(row) {
  const was = Number(row?.addedPricePkn) || 0;
  const now = Number(row?.pricePkn) || 0;
  if (!(now > 0) || !(was > now)) return null;
  const percent = Math.round(((was - now) / was) * 100);
  return percent >= 1 ? { was, now, percent } : null;
}

/** Move one row between two lists (cart ↔ saved); the moved row lands on top. */
export function moveRow(from = [], to = [], id, max = 400) {
  const row = (from || []).find((item) => item.id === id);
  if (!row) return { from, to, row: null };
  return {
    from: from.filter((item) => item.id !== id),
    to: [row, ...(to || []).filter((item) => item.id !== id)].slice(0, max),
    row,
  };
}

/**
 * Rows a finished checkout takes out of the cart: the row ids recorded when
 * it started, else the listings of the paid order. With neither, nothing is
 * removed — a paid copy left behind turns sold out on the next live check,
 * which beats deleting rows that were never in that order.
 */
export function settleCheckoutRows(items = [], { rowIds = [], listingIds = [] } = {}) {
  const rows = new Set((rowIds || []).map(String).filter(Boolean));
  const listings = new Set((listingIds || []).map(String).filter(Boolean));
  if (!rows.size && !listings.size) return items;
  const next = items.filter((row) => !rows.has(String(row.id)) && !listings.has(String(row.listingId || '')));
  return next.length === items.length ? items : next;
}

/**
 * Site-balance discount preview — the rule checkout applies to a card
 * payment: only ticked lines from sellers who take PKN count, 2 PKN per
 * euro-cent rounded down, and the card is still charged at least €0.50.
 * `shippingCents` is the shipping estimate in euro-cents (0 when unknown).
 */
export function balanceDiscount({ balancePkn = 0, items = [], shippingCents = 0 } = {}) {
  let subtotalPkn = 0;
  let eligiblePkn = 0;
  for (const row of items) {
    if (!isSelected(row) || row.unavailable) continue;
    const line = rowTotalPkn(row);
    subtotalPkn += line;
    if (row.sellerAcceptsPkn !== false) eligiblePkn += line;
  }
  const totalCents = Math.round(subtotalPkn / 2) + Math.max(0, Math.round(Number(shippingCents) || 0));
  // Same voucher rule checkout applies (and the server re-checks).
  const voucher = pknBalanceVoucher({ availablePkn: balancePkn, eligiblePkn, chargeEurCents: totalCents });
  const cents = voucher.eurCents;
  return { pkn: voucher.pkn, cents, eligiblePkn, totalCents, chargeCents: Math.max(0, totalCents - cents) };
}

function unionRows(local = [], remote = [], max = 400) {
  const out = [];
  const seen = new Set();
  for (const row of [...local, ...remote]) {
    if (!row?.id || seen.has(row.id)) continue;
    seen.add(row.id);
    out.push(row);
    if (out.length >= max) break;
  }
  return out;
}

/** Ids of a basket list; a remembered basket holds its Saved lines as plain ids. */
function rowIds(rows) {
  return (Array.isArray(rows) ? rows : [])
    .map((row) => (typeof row === 'string' ? row : String(row?.id || '')))
    .filter(Boolean);
}

/** A line's quantity as the browser basket holds it: missing counts as one. */
function lineQty(row) {
  const qty = Number(row?.qty);
  return Number.isFinite(qty) && qty >= 1 ? Math.trunc(qty) : 1;
}

/**
 * The basket as it was at the last sync: every line's id, quantity and tick,
 * the ids in Saved for later and the gift flag. Small enough for the sync
 * record, and everything the join needs to see what the buyer changed here.
 */
export function cartSnapshot({ items = [], saved = [], gift = false } = {}) {
  return {
    items: (Array.isArray(items) ? items : []).filter((row) => row?.id)
      .map((row) => ({ id: String(row.id), qty: lineQty(row), selected: isSelected(row) })),
    saved: [...new Set(rowIds(saved))],
    gift: Boolean(gift),
  };
}

/** The remembered basket in a sync record, or null when the record has none. */
function rememberedBasket(meta) {
  const held = meta?.synced;
  if (!held || typeof held !== 'object' || !Array.isArray(held.items) || !Array.isArray(held.saved)) return null;
  return {
    items: held.items.filter((row) => row && row.id)
      .map((row) => ({ id: String(row.id), qty: lineQty(row), selected: row.selected !== false })),
    saved: [...new Set(rowIds(held.saved))],
    gift: Boolean(held.gift),
  };
}

/**
 * True when two baskets differ in lines, quantities, ticks, saved ids or the
 * gift flag — the fields sync cares about. Price, stock, picture and every
 * other field of a row are not a difference, and neither is their order.
 * Either side may be a full basket or a remembered one.
 */
export function cartStatesDiffer(left, right) {
  const lines = (rows) => (Array.isArray(rows) ? rows : [])
    .filter((row) => row?.id)
    .map((row) => `${row.id}=${lineQty(row)}${isSelected(row) ? '' : '!'}`)
    .sort()
    .join(',');
  const saved = (rows) => [...new Set(rowIds(rows))].sort().join(',');
  const a = left || {};
  const b = right || {};
  return lines(a.items) !== lines(b.items)
    || saved(a.saved) !== saved(b.saved)
    || Boolean(a.gift) !== Boolean(b.gift);
}

/** The buyer's own edit on one line: only its quantity or its tick counts. */
function changedHere(row, was) {
  return lineQty(row) !== lineQty(was) || isSelected(row) !== isSelected(was);
}

/**
 * The browser's basket meets the account's, and only what the buyer changed in
 * the browser since `remembered` is applied to the account's copy: an add or a
 * changed line takes this browser's copy, a removal or a move between the two
 * lists is followed, an untouched line keeps the account's copy and goes when
 * the account dropped it. The browser's lines come first in their order, then
 * the account's other lines, inside CART_MAX and SAVED_MAX; a line is in one
 * list only. `sent` names the ids a save of this browser is carrying (or was
 * carrying when its answer was lost): a line the account still has that the
 * browser no longer has is a removal made here once it was sent too.
 */
export function joinCartStates(local, remote, remembered, sent = []) {
  const was = rememberedBasket({ synced: remembered }) || cartSnapshot({});
  const wasItems = new Map(was.items.map((row) => [row.id, row]));
  const wasSaved = new Set(was.saved);
  const gone = new Set([...wasItems.keys(), ...wasSaved, ...rowIds(sent)]);
  const hereItems = (Array.isArray(local?.items) ? local.items : []).filter((row) => row?.id);
  const hereSaved = (Array.isArray(local?.saved) ? local.saved : []).filter((row) => row?.id);
  const thereItems = (Array.isArray(remote?.items) ? remote.items : []).filter((row) => row?.id);
  const thereSaved = (Array.isArray(remote?.saved) ? remote.saved : []).filter((row) => row?.id);
  const accountItem = new Map(thereItems.map((row) => [String(row.id), row]));
  const accountSaved = new Map(thereSaved.map((row) => [String(row.id), row]));

  const items = [];
  const saved = [];
  const inItems = new Set();
  const inSaved = new Set();
  const putItem = (row) => {
    const id = String(row.id);
    if (inItems.has(id)) return;
    inItems.add(id);
    items.push(row);
  };
  const putSaved = (row) => {
    const id = String(row.id);
    if (inSaved.has(id) || inItems.has(id)) return;
    inSaved.add(id);
    saved.push(row);
  };
  for (const row of hereItems) {
    const id = String(row.id);
    if (inItems.has(id)) continue;
    // The live check unticks a sold-out copy by itself: when the account let
    // that line go, its absence is the account's answer, not the buyer's edit.
    if ((wasItems.has(id) || wasSaved.has(id)) && row.unavailable && !accountItem.has(id) && !accountSaved.has(id)) continue;
    const wasItem = wasItems.get(id);
    if (!wasItem) {
      // Added here since the last sync, or moved out of Saved: this copy counts.
      putItem(row);
      continue;
    }
    if (changedHere(row, wasItem)) {
      putItem(row);
      continue;
    }
    // Untouched here: the account's copy counts, in the list the account holds.
    if (accountItem.has(id)) putItem(accountItem.get(id));
    else if (accountSaved.has(id)) putSaved(accountSaved.get(id));
  }

  for (const row of hereSaved) {
    const id = String(row.id);
    if (inItems.has(id) || inSaved.has(id)) continue;
    if (!wasSaved.has(id)) {
      // Added to Saved here, or moved out of the basket: this list only.
      putSaved(row);
      continue;
    }
    // Only the id is remembered for a saved line, so an untouched one follows
    // the account's copy wherever the account put it.
    if (accountSaved.has(id)) putSaved(accountSaved.get(id));
    else if (accountItem.has(id)) putItem(accountItem.get(id));
  }

  // The account's other lines: one the browser never had came from another
  // device, and a remembered line the browser no longer holds was removed here.
  for (const row of thereItems) {
    const id = String(row.id);
    if (inItems.has(id) || inSaved.has(id)) continue;
    if (gone.has(id)) continue;
    putItem(row);
  }
  for (const row of thereSaved) {
    const id = String(row.id);
    if (inItems.has(id) || inSaved.has(id)) continue;
    if (gone.has(id)) continue;
    putSaved(row);
  }

  return {
    items: items.slice(0, CART_MAX),
    saved: saved.slice(0, SAVED_MAX).filter((row) => !inItems.has(String(row.id))),
    gift: Boolean(local?.gift) !== was.gift ? Boolean(local?.gift) : Boolean(remote?.gift),
  };
}

/**
 * Another account used this browser: start from this account's basket and carry
 * over only the lines this browser added since, each in the list the browser has
 * it in. A line that was already here — in the remembered basket, in `sent`, or
 * held back by `held` from the account that just signed out — never comes along,
 * not even with another quantity or tick. The gift flag follows only when it was
 * remembered as off and is on now.
 */
export function carryNewRows(local, remote, remembered, held = [], sent = []) {
  const was = rememberedBasket({ synced: remembered }) || cartSnapshot({});
  const known = new Set([...was.items.map((row) => row.id), ...was.saved, ...rowIds(held), ...rowIds(sent)]);
  const hereItems = (Array.isArray(local?.items) ? local.items : []).filter((row) => row?.id && !known.has(String(row.id)));
  const hereIds = new Set(hereItems.map((row) => String(row.id)));
  const hereSaved = (Array.isArray(local?.saved) ? local.saved : [])
    .filter((row) => row?.id && !known.has(String(row.id)) && !hereIds.has(String(row.id)));
  const carrySaved = new Set(hereSaved.map((row) => String(row.id)));
  const items = unionRows(hereItems, (Array.isArray(remote?.items) ? remote.items : []).filter((row) => row?.id && !carrySaved.has(String(row.id))), CART_MAX);
  const inItems = new Set(items.map((row) => String(row.id)));
  const saved = unionRows(hereSaved, (Array.isArray(remote?.saved) ? remote.saved : [])
    .filter((row) => row?.id && !inItems.has(String(row.id))), SAVED_MAX);
  return {
    items,
    saved: saved.filter((row) => !inItems.has(String(row.id))),
    gift: !was.gift && Boolean(local?.gift) ? true : Boolean(remote?.gift),
  };
}

/**
 * What the browser cart becomes when it meets the account cart on sign-in or
 * page load. `meta` is this browser's sync record { uid, rev, dirty, synced,
 * own }, where `synced` is the basket the account held at `rev` (absent on a
 * record written before it existed) and `own` the ids this browser held back
 * when its last account signed out.
 *
 * - Same account, remembered basket: only what the buyer changed in the browser
 *   since then is applied to the account's cart, so an edit made on another
 *   device survives and a removal made here sticks.
 * - Account cart older than what this browser last saved (replica lag): it is
 *   not used; the browser keeps its cart and saves it when it differs from the
 *   remembered one.
 * - A record without a remembered basket: both carts are joined once, this
 *   browser's copy first, and the remembered basket exists from then on.
 * - A different account last synced here: this account's cart, plus only the
 *   lines this browser added since.
 *
 * Returns { state, save } — `save` means PUT the state back. `paid` are the row
 * ids this page load took out at checkout: only the first join of a record that
 * remembers nothing drops them from the account's side, so a copy added later
 * stays on the page.
 */
export function mergeCartStates(local, remote, meta = {}, uid = '', paid = []) {
  const remoteState = { items: remote?.items || [], saved: remote?.saved || [], gift: Boolean(remote?.gift) };
  const localState = { items: local?.items || [], saved: local?.saved || [], gift: Boolean(local?.gift) };
  const remoteRev = Number(remote?.rev) || 0;
  const knownRev = Number(meta?.rev) || 0;
  const remembered = rememberedBasket(meta);
  const sent = rowIds(meta?.sent);
  if (meta?.uid && meta.uid !== uid) {
    if (!remembered) return { state: remoteState, save: false };
    const state = carryNewRows(localState, remoteState, remembered, meta.own, sent);
    return { state, save: cartStatesDiffer(state, remoteState) };
  }
  if (remembered) {
    if (remoteRev < knownRev) return { state: localState, save: cartStatesDiffer(localState, remembered) };
    const state = joinCartStates(localState, remoteState, remembered, sent);
    return { state, save: cartStatesDiffer(state, remoteState) };
  }
  if (remoteRev >= knownRev) {
    // Checkout took the paid lines out of this page's basket while the account may
    // still hold them: they leave the account's side of the join, and a copy the
    // buyer put back here is a line of its own.
    const paidIds = new Set(rowIds(paid));
    const items = unionRows(localState.items,
      remoteState.items.filter((row) => !paidIds.has(String(row.id))), CART_MAX);
    const inItems = new Set(items.map((row) => String(row.id)));
    const state = {
      items,
      saved: unionRows(localState.saved,
        remoteState.saved.filter((row) => !paidIds.has(String(row.id))), SAVED_MAX)
        .filter((row) => !inItems.has(String(row.id))),
      gift: localState.gift || remoteState.gift,
    };
    return { state, save: cartStatesDiffer(state, remoteState) };
  }
  return { state: localState, save: Boolean(meta?.dirty) };
}

/** Comparable fingerprint of a cart state, to tell real edits from sync echoes. */
export function cartSignature({ items = [], saved = [], gift = false } = {}) {
  return JSON.stringify([items, saved, Boolean(gift)]);
}

function msFrom(value) {
  if (!value) return 0;
  if (typeof value.toDate === 'function') return value.toDate().getTime();
  if (typeof value.seconds === 'number') return value.seconds * 1000;
  const parsed = new Date(value).getTime();
  return Number.isFinite(parsed) ? parsed : 0;
}

/** Cards from paid orders, newest purchase first, one entry per card. */
export function buyAgainCards(orders = [], { limit = 24 } = {}) {
  const sorted = (orders || [])
    .filter((order) => isSoldOrder(order))
    .sort((a, b) => msFrom(b.createdAt) - msFrom(a.createdAt));
  const seen = new Set();
  const out = [];
  for (const order of sorted) {
    for (const item of Array.isArray(order.items) ? order.items : []) {
      const id = String(item?.card?.id || item?.cardId || '').trim();
      if (!id || seen.has(id)) continue;
      seen.add(id);
      out.push({
        cardId: id,
        name: String(item?.card?.name || item?.cardName || ''),
        purchasedAt: msFrom(order.createdAt),
      });
      if (out.length >= limit) return out;
    }
  }
  return out;
}

/** "Purchased Sep 2026". */
export function purchasedLabel(ms) {
  if (!(Number(ms) > 0)) return '';
  const date = new Date(Number(ms));
  return `Purchased ${date.toLocaleDateString('en-US', { month: 'short', year: 'numeric', timeZone: 'UTC' })}`;
}

/** Carousel "Page 1 of 3" from the track's scroll geometry. */
export function carouselPage({ scrollLeft = 0, clientWidth = 0, scrollWidth = 0 } = {}) {
  if (!(clientWidth > 0) || !(scrollWidth > 0)) return { page: 1, pages: 1 };
  const pages = Math.max(1, Math.ceil((scrollWidth - 2) / clientWidth));
  if (scrollLeft + clientWidth >= scrollWidth - 2) return { page: pages, pages };
  return { page: Math.min(pages, Math.floor((scrollLeft + 2) / clientWidth) + 1), pages };
}
