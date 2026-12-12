import assert from 'node:assert/strict';
import test from 'node:test';
import {
  cartSnapshot,
  cartStatesDiffer,
  carryNewRows,
  joinCartStates,
  mergeCartStates,
} from './cart-model.js';
import { CART_MAX, SAVED_MAX } from './cart-rows.js';

const row = (over = {}) => ({
  id: 'l1',
  listingId: 'l1',
  cardId: '100',
  name: 'Umbreon VMAX',
  sellerUid: 'seller-a',
  pricePkn: 2642,
  qty: 1,
  stock: 3,
  selected: true,
  ...over,
});

/** The remembered basket, in the shape the sync record holds. */
const was = (over = {}) => cartSnapshot({ items: [], saved: [], gift: false, ...over });
const basket = (over = {}) => ({ items: [], saved: [], gift: false, ...over });
const ids = (rows) => rows.map((r) => r.id);

test('the remembered basket holds ids, quantities, ticks, saved ids and the gift flag', () => {
  const snap = cartSnapshot(basket({
    items: [row({ id: 'a', qty: 3, pricePkn: 999 }), row({ id: 'b', selected: false }), { id: 'no-qty' }],
    saved: [row({ id: 's' }), row({ id: 's' }), row({ id: 't' }), { id: '' }],
    gift: true,
  }));
  assert.equal(cartStatesDiffer(snap, snap), false);
  assert.deepEqual(snap, {
    items: [
      { id: 'a', qty: 3, selected: true },
      { id: 'b', qty: 1, selected: false },
      { id: 'no-qty', qty: 1, selected: true },
    ],
    saved: ['s', 't'],
    gift: true,
  });
  // A row's price, stock, picture or order is not a change.
  assert.equal(cartStatesDiffer(
    basket({ items: [row({ id: 'a' }), row({ id: 'b' })] }),
    basket({ items: [row({ id: 'b', stock: 1, pricePkn: 5 }), row({ id: 'a', image: 'x' })] }),
  ), false);
  assert.equal(cartStatesDiffer(basket({ items: [row({ id: 'a', qty: 2 })] }), basket({ items: [row({ id: 'a' })] })), true);
  assert.equal(cartStatesDiffer(basket({ items: [row({ id: 'a' })] }), basket({ items: [row({ id: 'a', selected: false })] })), true);
  assert.equal(cartStatesDiffer(basket({ saved: [row({ id: 's' })] }), basket({ saved: ['s'] })), false);
  assert.equal(cartStatesDiffer(basket({ gift: true }), basket()), true);
});

test('a line added in the browser joins, and its own copy counts where the account has it too', () => {
  const mine = row({ id: 'a', qty: 2, pricePkn: 100 });
  const state = joinCartStates(
    basket({ items: [mine] }),
    basket({ items: [row({ id: 'a', pricePkn: 555 }), row({ id: 'keep' })] }),
    was(),
  );
  assert.deepEqual(ids(state.items), ['a', 'keep']);
  assert.equal(state.items[0], mine);
});

test('a line removed in the browser leaves the joined basket', () => {
  const state = joinCartStates(
    basket({ items: [row({ id: 'a' })] }),
    basket({ items: [row({ id: 'a' }), row({ id: 'gone' }), row({ id: 'new' })] }),
    was({ items: [row({ id: 'a' }), row({ id: 'gone' })] }),
  );
  assert.deepEqual(ids(state.items), ['a', 'new']);
});

test('a quantity or tick changed here keeps this browser copy, even one the account no longer has', () => {
  const { state, save } = mergeCartStates(
    basket({ items: [row({ id: 'a', qty: 4, pricePkn: 100 }), row({ id: 'b', selected: false })] }),
    { ...basket({ items: [] }), rev: 7 },
    { uid: 'u1', rev: 6, synced: was({ items: [row({ id: 'a' }), row({ id: 'b' })] }) },
    'u1',
  );
  assert.deepEqual(ids(state.items), ['a', 'b']);
  assert.equal(state.items[0].qty, 4);
  assert.equal(state.items[1].selected, false);
  assert.equal(save, true);
});

test('an untouched line follows the account: its copy, and its removal', () => {
  const state = joinCartStates(
    basket({ items: [row({ id: 'a', pricePkn: 100 })] }),
    basket({ items: [row({ id: 'a', pricePkn: 777, stock: 1 })] }),
    was({ items: [row({ id: 'a', pricePkn: 100 })] }),
  );
  assert.equal(state.items[0].pricePkn, 777);
  // The account let it go on another device: unchanged here, it follows.
  const dropped = mergeCartStates(
    basket({ items: [row({ id: 'a', pricePkn: 100 })] }),
    { ...basket({ items: [] }), rev: 4 },
    { uid: 'u1', rev: 3, synced: was({ items: [row({ id: 'a', pricePkn: 100 })] }) },
    'u1',
  );
  assert.deepEqual(ids(dropped.state.items), []);
  assert.equal(dropped.save, false);
});

test('a line moved between the two lists lands in the browser list only', () => {
  const mineSaved = row({ id: 'a', pricePkn: 100 });
  const mineCart = row({ id: 'b', qty: 2, pricePkn: 100 });
  const state = joinCartStates(
    basket({ items: [mineCart], saved: [mineSaved] }),
    basket({ items: [row({ id: 'a' }), row({ id: 'b', qty: 1 })], saved: [row({ id: 'b' })] }),
    was({ items: [row({ id: 'a' })], saved: [row({ id: 'b' })] }),
  );
  assert.deepEqual(ids(state.items), ['b']);
  assert.deepEqual(ids(state.saved), ['a']);
  assert.equal(state.items[0], mineCart);
});

test('an untouched saved line follows the account copy, and one the account dropped goes', () => {
  const state = joinCartStates(
    basket({ saved: [row({ id: 's', pricePkn: 100 })] }),
    basket({ saved: [row({ id: 's', pricePkn: 4242 })] }),
    was({ saved: ['s'] }),
  );
  assert.equal(state.saved[0].pricePkn, 4242);
  const dropped = joinCartStates(
    basket({ saved: [row({ id: 's' })] }),
    basket({ saved: [] }),
    was({ saved: ['s'] }),
  );
  assert.deepEqual(ids(dropped.saved), []);
});

test('a saved line added here stays in Saved, and one removed here leaves the account too', () => {
  const state = joinCartStates(
    basket({ saved: [row({ id: 'fresh' })] }),
    basket({ saved: [row({ id: 'drop' }), row({ id: 'other' })] }),
    was({ saved: ['drop'] }),
  );
  assert.deepEqual(ids(state.saved), ['fresh', 'other']);
});

test('a sold-out copy the account dropped is not the buyer removal', () => {
  const sold = row({ id: 'a', pricePkn: 100, unavailable: true, selected: false });
  const { state, save } = mergeCartStates(
    basket({ items: [sold] }),
    { ...basket({ items: [] }), rev: 9 },
    { uid: 'u1', rev: 8, synced: was({ items: [row({ id: 'a', pricePkn: 100 })] }) },
    'u1',
  );
  assert.deepEqual(ids(state.items), []);
  // The untick the live check made is not an edit: nothing to save.
  assert.equal(save, false);
  // A copy added on this browser is the buyer's, sold out or not.
  const mineOwn = joinCartStates(
    basket({ items: [row({ id: 'a', unavailable: true, selected: false })] }),
    basket({ items: [] }),
    was(),
  );
  assert.deepEqual(ids(mineOwn.items), ['a']);
});

test('the gift flag follows the browser when it changed here, the account otherwise', () => {
  const ticked = mergeCartStates(
    basket({ gift: true }),
    { ...basket(), rev: 4 },
    { uid: 'u1', rev: 3, synced: was({ gift: false }) },
    'u1',
  );
  assert.equal(ticked.state.gift, true);
  assert.equal(ticked.save, true);
  const fromAccount = mergeCartStates(
    basket({ gift: false }),
    { ...basket({ gift: true }), rev: 4 },
    { uid: 'u1', rev: 3, synced: was({ gift: false }) },
    'u1',
  );
  assert.equal(fromAccount.state.gift, true);
  assert.equal(fromAccount.save, false);
  const unticked = mergeCartStates(
    basket({ gift: false }),
    { ...basket({ gift: true }), rev: 4 },
    { uid: 'u1', rev: 3, synced: was({ gift: true }) },
    'u1',
  );
  assert.equal(unticked.state.gift, false);
  assert.equal(unticked.save, true);
});

test('the joined basket keeps the browser order first, then the other lines of the account', () => {
  const state = joinCartStates(
    basket({ items: [row({ id: 'b' }), row({ id: 'a' })], saved: [row({ id: 'z' })] }),
    basket({ items: [row({ id: 'a', pricePkn: 777 }), row({ id: 'c' }), row({ id: 'b' })], saved: [row({ id: 'y' })] }),
    was({ items: [row({ id: 'a' })] }),
  );
  assert.deepEqual(ids(state.items), ['b', 'a', 'c']);
  assert.equal(state.items[0].pricePkn, 2642);
  assert.equal(state.items[1].pricePkn, 777);
  assert.deepEqual(ids(state.saved), ['z', 'y']);
});

test('the basket and Saved for later keep their limits', () => {
  const items = Array.from({ length: CART_MAX + 25 }, (_, i) => row({ id: `n${i}` }));
  const saved = Array.from({ length: SAVED_MAX + 35 }, (_, i) => row({ id: `s${i}` }));
  const state = joinCartStates(
    basket({ items, saved }),
    basket({ items: [row({ id: 'late' })], saved: [row({ id: 'late-saved' })] }),
    was(),
  );
  assert.equal(state.items.length, CART_MAX);
  assert.equal(state.saved.length, SAVED_MAX);
});

test('a line is never in both lists of the joined basket', () => {
  const both = joinCartStates(
    basket({ items: [row({ id: 'a' })], saved: [row({ id: 'a' })] }),
    basket({ items: [], saved: [row({ id: 'a' })] }),
    was(),
  );
  assert.deepEqual(ids(both.items), ['a']);
  assert.deepEqual(ids(both.saved), []);
  const savedWins = joinCartStates(
    basket({ items: [], saved: [row({ id: 'a' })] }),
    basket({ items: [row({ id: 'a' })], saved: [] }),
    was(),
  );
  assert.deepEqual(ids(savedWins.items), []);
  assert.deepEqual(ids(savedWins.saved), ['a']);
  // The same rule for the two other ways a basket is joined.
  const oldRecord = mergeCartStates(
    basket({ items: [], saved: [row({ id: 'a' })] }),
    { ...basket({ items: [row({ id: 'a' })] }), rev: 2 },
    { uid: 'u1', rev: 2 },
    'u1',
  );
  assert.deepEqual(ids(oldRecord.state.items), ['a']);
  assert.deepEqual(ids(oldRecord.state.saved), []);
  const otherAccount = carryNewRows(
    basket({ items: [], saved: [row({ id: 'fresh' })] }),
    basket({ items: [row({ id: 'fresh' })], saved: [] }),
    was(),
    [],
  );
  assert.deepEqual(ids(otherAccount.items), []);
  assert.deepEqual(ids(otherAccount.saved), ['fresh']);
});

test('another account takes only the lines this browser added since, in their own list', () => {
  const state = carryNewRows(
    basket({
      items: [row({ id: 'same', qty: 5, selected: false }), row({ id: 'fresh' })],
      saved: [row({ id: 'was-saved' }), row({ id: 'fresh-saved' })],
    }),
    basket({ items: [row({ id: 'theirs' })], saved: [row({ id: 'their-saved' })] }),
    was({ items: [row({ id: 'same' })], saved: ['was-saved'] }),
    [],
  );
  // 'same' was already here: it never travels, not even with another quantity.
  assert.deepEqual(ids(state.items), ['fresh', 'theirs']);
  assert.deepEqual(ids(state.saved), ['fresh-saved', 'their-saved']);
});

test('lines the account that signed out held stay with it', () => {
  const state = carryNewRows(
    basket({ items: [row({ id: 'paid' }), row({ id: 'fresh' })], saved: [row({ id: 'kept' })] }),
    basket({ items: [row({ id: 'theirs' })] }),
    was(),
    ['paid', 'kept'],
  );
  assert.deepEqual(ids(state.items), ['fresh', 'theirs']);
  assert.deepEqual(ids(state.saved), []);
});

test('another account: the gift flag travels only when it was remembered as off', () => {
  const onSince = carryNewRows(
    basket({ gift: true }),
    basket({ gift: false }),
    was({ gift: false }),
    [],
  );
  assert.equal(onSince.gift, true);
  const leftOn = carryNewRows(
    basket({ gift: false }),
    basket({ gift: true }),
    was({ gift: true }),
    [],
  );
  assert.equal(leftOn.gift, true);
});

test('another account joins without saving when this browser brings nothing new', () => {
  const remote = { ...basket({ items: [row({ id: 'theirs' })], gift: false }), rev: 3 };
  const { state, save } = mergeCartStates(
    basket({ items: [row({ id: 'theirs', qty: 9 })] }),
    remote,
    { uid: 'someone-else', rev: 9, synced: was({ items: [row({ id: 'theirs', qty: 9 })] }) },
    'u1',
  );
  assert.deepEqual(ids(state.items), ['theirs']);
  assert.equal(state.items[0], remote.items[0]);
  assert.equal(save, false);
});

test('a record without a remembered basket joins both carts once, this browser copy first', () => {
  const local = basket({ items: [row({ id: 'a' }), row({ id: 'c' })], saved: [row({ id: 's' })] });
  const remote = { ...basket({ items: [row({ id: 'a', pricePkn: 999 }), row({ id: 'b' })] }), rev: 2 };
  const { state, save } = mergeCartStates(local, remote, { uid: 'u1', rev: 2, dirty: true }, 'u1');
  assert.deepEqual(ids(state.items), ['a', 'c', 'b']);
  assert.equal(state.items[0].pricePkn, 2642);
  assert.deepEqual(ids(state.saved), ['s']);
  assert.equal(save, true);
});

test('the same account with an older account cart keeps its own basket, and saves what changed here', () => {
  const synced = was({ items: [row({ id: 'a' })] });
  const edited = mergeCartStates(
    basket({ items: [row({ id: 'a', qty: 3 })] }),
    { ...basket({ items: [row({ id: 'a' })] }), rev: 3 },
    { uid: 'u1', rev: 5, synced },
    'u1',
  );
  assert.equal(edited.state.items[0].qty, 3);
  assert.equal(edited.save, true);
  const untouched = mergeCartStates(
    basket({ items: [row({ id: 'a', pricePkn: 12 })] }),
    { ...basket({ items: [row({ id: 'a' })] }), rev: 3 },
    { uid: 'u1', rev: 5, synced },
    'u1',
  );
  assert.equal(untouched.save, false);
  assert.deepEqual(ids(untouched.state.items), ['a']);
});
