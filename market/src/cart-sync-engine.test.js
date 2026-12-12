import assert from 'node:assert/strict';
import { mock, test } from 'node:test';
import {
  CART_KEY,
  CART_MAX,
  GIFT_KEY,
  SAVED_KEY,
  SAVED_MAX,
  fromAccountRows,
} from './cart-rows.js';
import { createCartStorage } from './cart-storage.js';
import { cartSnapshot } from './cart-model.js';
import { createAccountCartSync } from './cart-sync-engine.js';

const RECORD = 'pokoin.cartSync';
const TOKEN = 'bearer-token-for-the-cart-sync-api';

const row = (over = {}) => ({
  id: 'l1',
  listingId: 'l1',
  cardId: '100',
  name: 'Umbreon VMAX',
  sellerUid: 'seller-a',
  sellerName: 'nez',
  pricePkn: 2642,
  image: 'https://cdn.test/local.png',
  qty: 1,
  stock: 3,
  selected: true,
  ...over,
});

const ids = (rows) => (rows || []).map((r) => r.id);
const seed = (state) => JSON.stringify(state);
const remembered = ({ items = [], saved = [], gift = false }) => cartSnapshot({ items, saved, gift });

/**
 * The row as the service stores and answers it: `clean_cart_row` in
 * pokoin-rust/crates/commerce/src/domain/cart.rs keeps these fields, drops the
 * nested `card`, fills the rest with its defaults and adds `href`. An answer is
 * therefore never the text the browser sent, so a comparison of the two baskets
 * can only read ids, quantities, ticks, saved ids and the gift flag.
 */
function serverRow(over = {}) {
  const given = row(over);
  const price = Number(given.pricePkn) || 0;
  const clamped = (value, fallback) => Math.min(99, Math.max(1, Number(value) || fallback));
  return {
    id: String(given.id),
    listingId: String(given.listingId || ''),
    sellerUid: String(given.sellerUid || ''),
    cardId: String(given.cardId),
    name: String(given.name || 'Card'),
    image: String(given.image || ''),
    href: given.href || `/marketplace/en/cards/${given.cardId}`,
    pricePkn: price,
    addedPricePkn: Number(given.addedPricePkn) || price,
    addedAt: Number(given.addedAt) || 0,
    sellerAcceptsPkn: given.sellerAcceptsPkn !== false,
    qty: clamped(given.qty, 1),
    stock: clamped(given.stock, 1),
    selected: given.selected !== false,
    unavailable: Boolean(given.unavailable),
    condition: String(given.condition || ''),
    language: String(given.language || ''),
    reverse: false,
    firstEdition: false,
    graded: false,
    gradingCompany: '',
    grade: '',
    signed: false,
    sealed: false,
    setName: '',
    collectorNumber: '',
    sellerName: String(given.sellerName || ''),
    sellerUsername: '',
    sellerCountry: String(given.sellerCountry || '').toUpperCase(),
    nftAvailable: false,
    reserveAvailable: false,
    game: String(given.game || ''),
  };
}
const accountCart = ({ items = [], saved = [], gift = false, rev = 1 } = {}) => ({
  items: items.map(serverRow),
  saved: saved.map(serverRow),
  gift: Boolean(gift),
  rev,
});

function createStorage(seedValues = {}, throwOn = () => false) {
  const map = new Map(Object.entries(seedValues));
  return {
    get length() { return map.size; },
    key: (index) => [...map.keys()][index] ?? null,
    getItem(key) {
      if (throwOn('read', key)) throw new Error('blocked');
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      if (throwOn('write', key)) throw new Error('QuotaExceededError');
      map.set(key, String(value));
    },
    removeItem(key) {
      if (throwOn('write', key)) throw new Error('QuotaExceededError');
      map.delete(key);
    },
    keys: () => [...map.keys()],
    record: () => JSON.parse(map.get(RECORD) || 'null'),
  };
}

function createBus(extra = {}) {
  const handlers = new Map();
  return {
    ...extra,
    addEventListener(name, fn) {
      if (!handlers.has(name)) handlers.set(name, new Set());
      handlers.get(name).add(fn);
    },
    removeEventListener(name, fn) { handlers.get(name)?.delete(fn); },
    dispatch(name) { for (const fn of [...(handlers.get(name) || [])]) fn({ type: name }); },
  };
}

/**
 * The site one or more tabs share: a localStorage stand-in, an account cart with
 * the server's rev and baseRev rules, and a fetch that answers at once or after
 * 1500 ms of fake clock.
 */
function setup({ account, storage = {}, delay = 0, getFailures = 0, throwOn = () => false } = {}) {
  const env = {
    calls: [],
    delay,
    getFailures,
    // Saves the account carries out without an answer, and saves that never land.
    lostSaves: 0,
    failSaves: 0,
    clashes: 0,
    paid: [],
    token: TOKEN,
    account: accountCart({ ...account, rev: account?.rev }),
    onConflict: null,
  };
  env.answer = () => ({ ...env.account, items: env.account.items.map((r) => ({ ...r })), saved: env.account.saved.map((r) => ({ ...r })) });
  /** Another device saves: the basket and its revision move under the tabs. */
  env.deviceSave = ({ items, saved = [], gift = false }) => {
    env.account = accountCart({ items, saved, gift, rev: env.account.rev + 1 });
  };
  env.storage = createStorage(storage, throwOn);
  globalThis.localStorage = env.storage;
  globalThis.window = createBus({
    setTimeout: (fn, ms) => setTimeout(fn, ms),
    clearTimeout: (id) => clearTimeout(id),
    location: { hostname: 'pokoin.com', origin: 'https://pokoin.com' },
  });
  globalThis.document = createBus({ visibilityState: 'visible' });
  globalThis.fetch = (url, init = {}) => {
    const method = init.method || 'GET';
    const body = init.body ? JSON.parse(init.body) : null;
    env.calls.push({ url: String(url), method, body });
    const answer = () => {
      if (method === 'GET') {
        if (env.getFailures > 0) {
          env.getFailures -= 1;
          return Promise.reject(new TypeError('offline'));
        }
        return jsonResponse(200, env.answer());
      }
      const current = env.account.rev;
      if (Number(body.baseRev) !== current) {
        env.clashes += 1;
        const conflict = jsonResponse(409, { error: 'conflict', cart: env.answer() });
        env.onConflict?.();
        return conflict;
      }
      if (env.failSaves > 0) {
        // The request never reached the account.
        env.failSaves -= 1;
        return Promise.reject(new TypeError('offline'));
      }
      env.account = accountCart({ items: body.items, saved: body.saved, gift: body.gift, rev: current + 1 });
      if (env.lostSaves > 0) {
        // The account holds the basket; only its answer never came back.
        env.lostSaves -= 1;
        return Promise.reject(new TypeError('offline'));
      }
      return jsonResponse(200, env.answer());
    };
    return env.delay
      ? new Promise((resolve) => { setTimeout(() => resolve(answer()), env.delay); })
      : Promise.resolve().then(answer);
  };
  return env;
}

const jsonResponse = (status, body) => ({ ok: status < 400, status, text: async () => JSON.stringify(body) });

/**
 * A tab: the real storage half (market/src/cart-storage.js) and the real engine,
 * wired as solid/src/stores/cart.js wires them — the same `apply` clamps and
 * flushes the write, the same paid lines of this page load.
 */
function createTab(env) {
  const cart = createCartStorage({ publish() {} });
  const tab = { cart, uid: '' };

  tab.engine = createAccountCartSync({
    state: cart.state,
    apply: (next) => {
      cart.commit(next.items.slice(0, CART_MAX), next.saved.slice(0, SAVED_MAX), Boolean(next.gift));
      cart.flushWrite();
    },
    normalize: fromAccountRows,
    bearer: async () => (tab.uid ? env.token : ''),
    refresh: cart.refresh,
    persisted: cart.persisted,
    paidIds: () => env.paid || [],
  });

  Object.defineProperties(tab, {
    items: { get: () => cart.state().items },
    saved: { get: () => cart.state().saved },
    gift: { get: () => cart.state().gift },
  });

  tab.count = () => tab.items.length;
  /** A buyer's edit on this tab: rows to storage, then the engine. A function gets the basket lines and answers the new ones. */
  tab.edit = (next) => {
    cart.edit((items, saved, gift) => (typeof next === 'function'
      ? [next(items), saved, gift]
      : [next.items ?? items, next.saved ?? saved, next.gift ?? gift]));
    tab.engine.changed(tab.uid);
  };
  tab.signIn = (uid) => {
    tab.uid = uid;
    return tab.engine.begin(uid);
  };
  tab.signOut = () => {
    tab.uid = '';
    return tab.engine.begin('');
  };
  tab.watch = (uid) => {
    tab.uid = uid;
    return tab.engine.watch(uid);
  };
  return tab;
}

/** Fake clock forward, with room for the awaited chains every answer wakes up. */
async function settle(rounds = 8) {
  for (let i = 0; i < rounds; i += 1) {
    mock.timers.tick(1700);
    for (let j = 0; j < 30; j += 1) await Promise.resolve();
  }
}

/** Each case runs with the answer at once and with the answer 1500 ms later. */
function timed(title, fn) {
  for (const delay of [0, 1500]) {
    test(`${title} (answer ${delay ? 'after 1500 ms' : 'at once'})`, async (t) => {
      mock.timers.enable({ apis: ['setTimeout'] });
      t.after(() => {
        mock.timers.reset();
        delete globalThis.localStorage;
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.fetch;
      });
      await fn({ delay });
    });
  }
}

const getCalls = (env) => env.calls.filter((c) => c.method === 'GET').length;
const putCalls = (env) => env.calls.filter((c) => c.method === 'PUT');
const sentIds = (rows) => (rows || []).map((r) => r.id);
const puts = (env) => putCalls(env).map((c) => sentIds(c.body.items));
const putSaved = (env) => putCalls(env).map((c) => sentIds(c.body.saved));

timed('a line added while signed out stays and reaches the account', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 1 },
    storage: { [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'new' })]), [SAVED_KEY]: '[]' },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), ['a', 'new']);
  assert.deepEqual(ids(env.account.items), ['a', 'new']);
  assert.deepEqual(ids(env.storage.record().synced.items), ['a', 'new']);
  assert.equal(env.storage.record().uid, 'u1');
});

timed('a line added before the first answer never leaves the page and reaches the account', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 2 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 2, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.watch('u1');
  tab.signIn('u1');
  tab.edit({ items: [row({ id: 'a' }), row({ id: 'now' })] });
  mock.timers.tick(200);
  for (let j = 0; j < 10; j += 1) await Promise.resolve();
  assert.equal(tab.count(), 2);
  await settle();
  assert.equal(tab.count(), 2);
  assert.deepEqual(ids(tab.items), ['a', 'now']);
  assert.deepEqual(puts(env), [['a', 'now']]);
  assert.deepEqual(ids(env.account.items), ['a', 'now']);
});

timed('a line deleted on another device, untouched here, is gone', async ({ delay }) => {
  const env = setup({
    account: { items: [], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 2, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), []);
  assert.equal(putCalls(env).length, 0);
  assert.deepEqual(ids(env.storage.record().synced.items), []);
});

timed('another account: new lines come along, old ones and the signed-out basket do not', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'theirs' })], saved: [serverRow({ id: 'their-saved' })], rev: 2 },
    storage: {
      [RECORD]: seed({
        uid: 'u1',
        rev: 6,
        dirty: true,
        synced: remembered({ items: [row({ id: 'old' })], saved: [row({ id: 'old-saved' })], gift: true }),
        own: ['unsaved'],
      }),
      [CART_KEY]: seed([row({ id: 'old', qty: 5 }), row({ id: 'unsaved' }), row({ id: 'fresh' })]),
      [SAVED_KEY]: seed([row({ id: 'old-saved' }), row({ id: 'fresh-saved' })]),
      [GIFT_KEY]: '1',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u2');
  await settle();
  assert.deepEqual(ids(tab.items), ['fresh', 'theirs']);
  assert.deepEqual(ids(tab.saved), ['fresh-saved', 'their-saved']);
  const put = putCalls(env)[0];
  assert.deepEqual(sentIds(put.body.items), ['fresh', 'theirs']);
  assert.deepEqual(sentIds(put.body.saved), ['fresh-saved', 'their-saved']);
  // Remembered as on for the other account: it does not travel.
  assert.equal(put.body.gift, false);
  assert.equal(env.account.gift, false);
});

timed('another account: a gift ticked here for the first time comes along', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'theirs' })], gift: false, rev: 2 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 6, dirty: true, synced: remembered({ items: [row({ id: 'old' })] }) }),
      [CART_KEY]: seed([row({ id: 'old' }), row({ id: 'fresh' })]),
      [SAVED_KEY]: '[]',
      [GIFT_KEY]: '1',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u2');
  await settle();
  assert.deepEqual(ids(tab.items), ['fresh', 'theirs']);
  assert.equal(env.account.gift, true);
});

timed('signing out in the open page holds this browser ids for the account leaving', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], saved: [serverRow({ id: 's' })], rev: 4 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 4, dirty: false, synced: remembered({ items: [row({ id: 'a' })], saved: [row({ id: 's' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' })]),
      [SAVED_KEY]: seed([row({ id: 's' })]),
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit({ items: [...tab.items, row({ id: 'paid' })] });
  await settle();
  tab.signOut();
  assert.deepEqual(env.storage.record().own, ['a', 'paid', 's']);
  assert.equal(env.storage.record().uid, 'u1');
});

timed('paid rows removed before the first answer stay out of the account', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'paid' }), serverRow({ id: 'keep' })], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false, synced: remembered({ items: [row({ id: 'paid' }), row({ id: 'keep' })] }) }),
      [CART_KEY]: seed([row({ id: 'keep' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), ['keep']);
  assert.deepEqual(puts(env), [['keep']]);
  assert.deepEqual(ids(env.account.items), ['keep']);
  assert.deepEqual(ids(env.storage.record().synced.items), ['keep']);
});

timed('a failed first request is tried again on the next event, once', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 2 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 2, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'new' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
    getFailures: 1,
  });
  const tab = createTab(env);
  tab.watch('u1');
  tab.signIn('u1');
  await settle();
  assert.equal(getCalls(env), 1);
  assert.equal(putCalls(env).length, 0);
  assert.deepEqual(ids(tab.items), ['a', 'new']);
  globalThis.window.dispatch('online');
  globalThis.window.dispatch('online');
  mock.timers.tick(10);
  for (let j = 0; j < 10; j += 1) await Promise.resolve();
  // Two events, one attempt: the retry that is already running is not doubled.
  assert.equal(getCalls(env), 2);
  await settle();
  assert.equal(getCalls(env), 2);
  assert.deepEqual(puts(env), [['a', 'new']]);
  assert.deepEqual(ids(env.account.items), ['a', 'new']);
});

timed('a failed first request is tried again after a reload instead', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 2 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 2, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'new' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
    getFailures: 1,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.equal(putCalls(env).length, 0);
  assert.equal(tab.count(), 2);
  const reloaded = createTab(env);
  reloaded.signIn('u1');
  await settle();
  assert.deepEqual(ids(reloaded.items), ['a', 'new']);
  assert.deepEqual(ids(env.account.items), ['a', 'new']);
});

timed('a 409 keeps both devices changes', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 4 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 4, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.equal(putCalls(env).length, 0);
  // Another device ticks through the basket while this page sits open.
  env.deviceSave({ items: [serverRow({ id: 'a', qty: 2 }), serverRow({ id: 'theirs' })] });
  tab.edit({ items: [row({ id: 'a' }), row({ id: 'b', qty: 3 })] });
  await settle();
  assert.deepEqual(puts(env), [['a', 'b'], ['a', 'b', 'theirs']]);
  assert.deepEqual(ids(tab.items), ['a', 'b', 'theirs']);
  assert.equal(env.account.items.find((r) => r.id === 'b').qty, 3);
  assert.equal(env.account.items.find((r) => r.id === 'a').qty, 2);
  assert.deepEqual(ids(env.storage.record().synced.items), ['a', 'b', 'theirs']);
  assert.equal(env.storage.record().dirty, false);
});

timed('a second 409 loses nothing and leaves the difference known', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 4 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 4, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  env.deviceSave({ items: [serverRow({ id: 'a' }), serverRow({ id: 'b' }), serverRow({ id: 'theirs' })] });
  let bumped = false;
  env.onConflict = () => {
    if (bumped) return;
    bumped = true;
    env.account = accountCart({ ...env.answer(), rev: env.account.rev + 1 });
  };
  tab.edit({ items: [row({ id: 'a' }), row({ id: 'b', qty: 3 })] });
  await settle();
  // Both tries met a newer basket: this tab keeps its copy and waits.
  assert.deepEqual(ids(tab.items), ['a', 'b', 'theirs']);
  assert.equal(putCalls(env).length, 2);
  const record = env.storage.record();
  assert.equal(record.dirty, true);
  assert.deepEqual(ids(record.synced.items), ['a', 'b', 'theirs']);
  env.onConflict = null;
  tab.edit({ items: [...tab.items, row({ id: 'later' })] });
  await settle();
  assert.deepEqual(ids(env.account.items), ['a', 'b', 'theirs', 'later']);
  assert.equal(env.account.items.find((r) => r.id === 'b').qty, 3);
  assert.equal(env.storage.record().dirty, false);
});

timed('two tabs on one storage: the other tab line stays', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'x' })], rev: 2 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 2, dirty: false, synced: remembered({ items: [row({ id: 'x' })] }) }),
      [CART_KEY]: seed([row({ id: 'x' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const b = createTab(env);
  b.signIn('u1');
  await settle();
  const a = createTab(env);
  a.signIn('u1');
  await settle();
  // A adds and saves; B edits its memory, which starts from what A wrote.
  a.edit({ items: [row({ id: 'x' }), row({ id: 'from-a' })] });
  await settle();
  assert.deepEqual(ids(env.account.items), ['x', 'from-a']);
  b.edit((items) => [...items, row({ id: 'from-b' })]);
  await settle();
  assert.deepEqual(ids(env.account.items), ['x', 'from-a', 'from-b']);
  assert.deepEqual(ids(b.items), ['x', 'from-a', 'from-b']);
});

timed('storage that throws on every write still lets an edit reach the account', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
    throwOn: (op) => op === 'write',
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit({ items: [row({ id: 'a' })] });
  await settle();
  assert.ok(ids(tab.items).includes('a'));
  // Rows and record on disk are both old and still fit each other: the account is
  // the one that learns what the buyer did here.
  assert.deepEqual(ids(env.account.items), ['a']);
  assert.ok(putCalls(env).length >= 1, 'a blocked storage held the save back');
  assert.equal(env.storage.record().rev, 3);
});

timed('storage that throws only for the rows saves the cart but remembers nothing new', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
    throwOn: (op, key) => op === 'write' && (key === CART_KEY || key === SAVED_KEY),
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit({ items: [row({ id: 'a' }), row({ id: 'b' }), row({ id: 'new' })] });
  await settle();
  assert.deepEqual(ids(env.account.items), ['a', 'b', 'new']);
  assert.deepEqual(ids(tab.items), ['a', 'b', 'new']);
  // A basket this tab cannot vouch for is no remembered basket at all.
  assert.equal(env.storage.record().synced, null);
});

timed('rows missing from storage keep the account basket', async ({ delay }) => {
  await missingRows({ delay, broken: false });
});

timed('unreadable rows in storage keep the account basket', async ({ delay }) => {
  await missingRows({ delay, broken: true });
});

async function missingRows({ delay, broken }) {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], saved: [serverRow({ id: 's' })], rev: 4 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 4, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })], saved: [row({ id: 's' })] }) }),
      [SAVED_KEY]: '[]',
      ...(broken ? { [CART_KEY]: seed({ not: 'a list' }) } : {}),
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  // A basket storage does not hold is not an emptied cart: nothing is removed.
  assert.deepEqual(ids(tab.items), ['a', 'b']);
  assert.deepEqual(ids(tab.saved), ['s']);
  assert.equal(putCalls(env).length, 0);
  assert.deepEqual(ids(env.account.items), ['a', 'b']);
  assert.deepEqual(ids(env.account.saved), ['s']);
}

timed('a deleted line and a reload before the save stays deleted', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 5 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 5, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }),
      [CART_KEY]: seed([row({ id: 'a' }), row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit({ items: [row({ id: 'a' })] });
  // The page reloads before the debounced save runs.
  const reloaded = createTab(env);
  reloaded.signIn('u1');
  await settle();
  assert.deepEqual(ids(reloaded.items), ['a']);
  assert.deepEqual(ids(env.account.items), ['a']);
  assert.deepEqual(ids(env.storage.record().synced.items), ['a']);
});

timed('a quantity changed here beats the same line deleted there', async ({ delay }) => {
  const env = setup({
    account: { items: [], rev: 6 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 5, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a', qty: 4 })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), ['a']);
  assert.deepEqual(puts(env), [['a']]);
  assert.equal(putCalls(env)[0].body.items[0].qty, 4);
  assert.equal(env.account.items[0].qty, 4);
});

timed('a sold-out line the account dropped stays gone', async ({ delay }) => {
  const env = setup({
    account: { items: [], rev: 6 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 5, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a', unavailable: true, selected: false })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), []);
  assert.equal(putCalls(env).length, 0);
  assert.deepEqual(ids(env.account.items), []);
});

timed('an old record joins once and is remembered from then on', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false }),
      [CART_KEY]: seed([row({ id: 'b' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(ids(tab.items), ['b', 'a']);
  assert.deepEqual(ids(env.account.items), ['b', 'a']);
  assert.deepEqual(ids(env.storage.record().synced.items), ['b', 'a']);
  // The next visit follows the remembered basket: a deletion here is a deletion.
  const next = createTab(env);
  next.signIn('u1');
  await settle();
  assert.equal(putCalls(env).length, 1);
  next.edit({ items: [row({ id: 'b' })] });
  await settle();
  assert.deepEqual(puts(env), [['b', 'a'], ['b']]);
  assert.deepEqual(ids(env.account.items), ['b']);
});

timed('an old record for another account takes this account cart as it is', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'theirs' })], rev: 4 },
    storage: {
      [RECORD]: seed({ uid: 'someone-else', rev: 9, dirty: false }),
      [CART_KEY]: seed([row({ id: 'mine' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u2');
  await settle();
  assert.deepEqual(ids(tab.items), ['theirs']);
  assert.equal(putCalls(env).length, 0);
});

timed('a quiet visit sends one GET and no PUT, price and picture aside', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a', pricePkn: 9999 })], rev: 3 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false, synced: remembered({ items: [row({ id: 'a', pricePkn: 100 })] }) }),
      [CART_KEY]: seed([row({ id: 'a', pricePkn: 100, image: 'https://cdn.test/stale.png' })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.equal(getCalls(env), 1);
  assert.equal(putCalls(env).length, 0);
  assert.equal(tab.items[0].pricePkn, 9999);
  // The visit after it is quiet too: the remembered basket matches the account.
  const again = createTab(env);
  again.signIn('u1');
  await settle();
  assert.equal(getCalls(env), 2);
  assert.equal(putCalls(env).length, 0);
});

timed('the same account with an older account cart keeps its own basket', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a', qty: 3 })], rev: 5 },
    storage: {
      [RECORD]: seed({ uid: 'u1', rev: 5, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) }),
      [CART_KEY]: seed([row({ id: 'a', qty: 3 })]),
      [SAVED_KEY]: '[]',
    },
    delay,
  });
  // Only the first answer is the old copy: a replica still serving the basket from
  // before this browser saved, while the account itself is where the record says.
  const stale = accountCart({ items: [serverRow({ id: 'a', qty: 1 })], rev: 2 });
  const answered = env.answer;
  let asks = 0;
  env.answer = () => {
    asks += 1;
    return asks === 1 ? { ...stale, items: stale.items.map((r) => ({ ...r })) } : answered();
  };
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.equal(tab.items[0].qty, 3);
  assert.deepEqual(puts(env), [['a']]);
  assert.equal(putCalls(env)[0].body.items[0].qty, 3);
  assert.equal(putCalls(env)[0].body.baseRev, 5);
  assert.equal(env.account.items[0].qty, 3);
  assert.equal(env.storage.record().dirty, false);
  assert.deepEqual(env.storage.record().synced.items, [{ id: 'a', qty: 3, selected: true }]);
});

/** A's basket, already remembered at `rev`, with the rows on disk to match. */
const settled = (rev = 1) => seed({ uid: 'u1', rev, dirty: false, synced: remembered({ items: [row({ id: 'a' })] }) });
const aOnDisk = { [CART_KEY]: seed([row({ id: 'a' })]), [SAVED_KEY]: '[]' };
const sortedIds = (rows) => [...ids(rows)].sort();

timed('rows gone from storage with a record that remembers them: the account keeps its lines', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'b' })], rev: 3 },
    storage: { [RECORD]: seed({ uid: 'u1', rev: 3, dirty: false, synced: remembered({ items: [row({ id: 'a' }), row({ id: 'b' })] }) }) },
    delay,
  });
  const tab = createTab(env);
  tab.signIn('u1');
  tab.edit((items) => [...items, row({ id: 'n' })]);
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'b', 'n']);
});

timed('a save whose answer is lost, then the line removed: it stays out of the account', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  env.lostSaves = 1;
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.deepEqual(ids(env.account.items), ['a', 'x']);
  assert.equal(env.lostSaves, 0);
  tab.edit((items) => items.filter((r) => r.id !== 'x'));
  await settle();
  assert.deepEqual(ids(env.account.items), ['a']);
});

timed('a reload after that lost answer does not bring the line back', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  env.lostSaves = 1;
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.deepEqual(ids(env.account.items), ['a', 'x']);
  tab.edit((items) => items.filter((r) => r.id !== 'x'));
  // The page reloads before the removal is sent.
  const again = createTab(env);
  again.signIn('u1');
  await settle();
  assert.deepEqual(ids(again.items), ['a']);
  assert.deepEqual(ids(env.account.items), ['a']);
});

timed('a line added and removed while its save is on its way ends out of the account', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit((items) => [...items, row({ id: 'x' })]);
  // The save goes out, its answer is still to come.
  mock.timers.tick(900);
  for (let j = 0; j < 30 && !putCalls(env).length; j += 1) await Promise.resolve();
  assert.equal(putCalls(env).length, 1);
  tab.edit((items) => items.filter((r) => r.id !== 'x'));
  await settle();
  assert.deepEqual(ids(tab.items), ['a']);
  assert.deepEqual(sortedIds(env.account.items), ['a']);
});

timed('a quantity changed here survives two 409s and goes with the next try', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'theirs' })], rev: 2 },
    storage: { [RECORD]: settled(2), ...aOnDisk },
    delay,
  });
  const tab = createTab(env);
  tab.watch('u1');
  tab.signIn('u1');
  await settle();
  env.deviceSave({ items: [row({ id: 'a' }), row({ id: 'theirs' }), row({ id: 'other' })] });
  // The other device is faster than both of this tab's saves.
  let beats = 0;
  env.onConflict = () => {
    if (beats >= 2) return;
    beats += 1;
    env.deviceSave({ items: [row({ id: 'a' }), row({ id: 'theirs' }), row({ id: 'other' })] });
  };
  tab.edit((items) => items.map((r) => ({ ...r, qty: 3 })));
  await settle();
  assert.equal(tab.items.find((r) => r.id === 'a').qty, 3);
  assert.equal(putCalls(env).length, 2);
  globalThis.window.dispatch('online');
  await settle();
  assert.equal(env.account.items.find((r) => r.id === 'a').qty, 3);
  assert.deepEqual(sortedIds(env.account.items), ['a', 'other', 'theirs']);
});

timed('an account at a lower rev than the record still takes the edits', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })], rev: 1 }, storage: { [RECORD]: settled(5), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  tab.edit((items) => [...items, row({ id: 'y' })]);
  await settle();
  assert.equal(env.clashes, 1);
  assert.deepEqual(sortedIds(env.account.items), ['a', 'x', 'y']);
});

timed('a record another account owns is not this tab to move', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  env.storage.setItem(RECORD, seed({ uid: 'u2', rev: 9, dirty: false, synced: remembered({ items: [row({ id: 'b' })] }) }));
  const before = putCalls(env).length;
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.equal(putCalls(env).length, before);
  assert.equal(env.storage.record().uid, 'u2');
  assert.equal(env.storage.record().rev, 9);
});

timed('a line paid for in this page stays out of the first join', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'p' })], rev: 1 },
    storage: { [CART_KEY]: '[]', [SAVED_KEY]: '[]' },
    delay,
  });
  env.paid = ['p'];
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(sortedIds(tab.items), ['a']);
  assert.deepEqual(sortedIds(env.account.items), ['a']);
});

timed('a paid line added again here is the buyer own line', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' }), serverRow({ id: 'p' })], rev: 1 },
    storage: { [CART_KEY]: seed([row({ id: 'p' })]), [SAVED_KEY]: '[]' },
    delay,
  });
  env.paid = ['p'];
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  assert.deepEqual(sortedIds(tab.items), ['a', 'p']);
  assert.deepEqual(sortedIds(env.account.items), ['a', 'p']);
});

timed('an account that signs in during the first answer gets only its own basket', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'b' })], rev: 4 }, storage: { [CART_KEY]: '[]', [SAVED_KEY]: '[]' }, delay });
  // The first request is the first account's: its basket arrives after the other one signed in.
  const first = accountCart({ items: [serverRow({ id: 'a' })], rev: 1 });
  const own = env.answer;
  let asks = 0;
  env.answer = () => { asks += 1; return asks === 1 ? first : own(); };
  const tab = createTab(env);
  tab.signIn('u1');
  for (let j = 0; j < 30 && !getCalls(env); j += 1) await Promise.resolve();
  assert.equal(getCalls(env), 1);
  tab.signIn('u2');
  await settle();
  assert.deepEqual(ids(tab.items), ['b']);
  assert.deepEqual(ids(env.account.items), ['b']);
  assert.equal(putCalls(env).length, 0);
  assert.equal(env.storage.record().uid, 'u2');
});

timed('signed out and in again during the first answer, then a line added', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  tab.signOut();
  tab.signIn('u1');
  await settle();
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'x']);
});

timed('a save that never landed is made up when the same account comes back', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  env.failSaves = 1;
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.deepEqual(ids(env.account.items), ['a']);
  tab.signOut();
  tab.signIn('u1');
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'x']);
});

timed('a guest cart on a storage that never writes reaches the account', async ({ delay }) => {
  const env = setup({
    account: { items: [serverRow({ id: 'a' })], rev: 1 },
    storage: { [CART_KEY]: '[]', [SAVED_KEY]: '[]' },
    delay,
    throwOn: (op) => op === 'write',
  });
  const tab = createTab(env);
  tab.edit((items) => [...items, row({ id: 'g' })]);
  tab.signIn('u1');
  await settle();
  tab.edit((items) => [...items, row({ id: 'h' })]);
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'g', 'h']);
});

timed('one edit is one save', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })] }, storage: { [RECORD]: settled(), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.signIn('u1');
  await settle();
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.equal(putCalls(env).length, 1);
  assert.deepEqual(puts(env), [['a', 'x']]);
});

timed('a retry that fails offline after a 409 goes out with the next online', async ({ delay }) => {
  const env = setup({ account: { items: [serverRow({ id: 'a' })], rev: 2 }, storage: { [RECORD]: settled(2), ...aOnDisk }, delay });
  const tab = createTab(env);
  tab.watch('u1');
  tab.signIn('u1');
  await settle();
  env.deviceSave({ items: [serverRow({ id: 'a' }), serverRow({ id: 'theirs' })] });
  // The conflict is answered, the save after it never reaches the account.
  env.onConflict = () => { env.failSaves = 1; };
  tab.edit((items) => [...items, row({ id: 'x' })]);
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'theirs']);
  assert.deepEqual(sortedIds(tab.items), ['a', 'theirs', 'x']);
  globalThis.window.dispatch('online');
  await settle();
  assert.deepEqual(sortedIds(env.account.items), ['a', 'theirs', 'x']);
});
