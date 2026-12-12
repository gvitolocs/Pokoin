// The basket store as a page loads it: the real cart.js, read in the same turn
// and edited twice in one turn. Runs as a child process with the browser
// condition, where Solid holds a write back until its next flush, and prints
// one line of JSON.
import { createRequire, registerHooks } from 'node:module';
import { flush } from 'solid-js';

// Vite's @market alias, for Node.
const market = new URL('../../../market/src/', import.meta.url);
registerHooks({
  resolve: (name, context, next) => next(
    name.startsWith('@market/') ? new URL(name.slice('@market/'.length), market).href : name,
    context,
  ),
});

const kept = new Map([
  ['pokoin.cartItems', JSON.stringify([{ id: 'a', qty: 2, pricePkn: 10 }])],
  ['pokoin.cartSaved', JSON.stringify([{ id: 's', qty: 1, pricePkn: 5 }])],
  ['pokoin.cartGift', '1'],
]);
globalThis.localStorage = {
  getItem: (key) => kept.get(key) ?? null,
  setItem: (key, value) => kept.set(key, String(value)),
  removeItem: (key) => kept.delete(key),
};
globalThis.window = { addEventListener() {}, removeEventListener() {} };

// require, because an awaited import would already let the first flush pass.
const cart = createRequire(import.meta.url)('./cart.js');
const shown = () => ({
  items: cart.cartItems().map((row) => `${row.id}=${row.qty}`),
  saved: cart.cartSaved().map((row) => row.id),
  gift: cart.cartGift(),
  count: cart.cartCount(),
});
const setGift = (on) => cart.updateCart((items, saved) => [items, saved, on]);
const settle = async () => { await Promise.resolve(); flush(); };

const report = { first: shown() };

setGift(false);
await settle();
report.giftOff = shown().gift;

setGift(true);
setGift(false);
await settle();
report.giftOnOff = shown().gift;
report.giftStored = kept.get('pokoin.cartGift') ?? '';

// The same list object comes back in one turn, with another one in between.
let before;
cart.updateCart((items) => { before = items; return [[]]; });
cart.updateCart(() => [before]);
await settle();
report.itemsBack = shown().items;

console.log(JSON.stringify(report));
