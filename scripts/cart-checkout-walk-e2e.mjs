#!/usr/bin/env node
// End to end: the browser's basket and the account's basket meet by what changed
// since the last sync, and the result survives a reload.
//
// What this drives in a real browser: the cart, checkout and order pages of one buyer
// as the basket moves. A throwaway API answers the saved addresses, the seller
// settings, the card listings the live re-check reads, POST /api/marketplace-checkout-quote
// and GET/PUT /api/marketplace-cart-sync — keeping the account basket with a revision,
// answering an old baseRev with 409 and the current basket, and able to hold a GET
// answer back while the buyer edits.
//
// The walk: a signed-out cart asks to sign in and its card reaches the account once
// the desk session is back; a card the account gained shows up beside it; a card moved
// out of Saved while the answer is on its way is never taken back out of the basket;
// the Stripe return drops the paid card here and on the account and keeps the unticked
// one; and the desktop cart walks to a pressable "Pay with Stripe".
//
// Start it (this script starts Vite and its own throwaway API; nothing else has to run):
//   node scripts/cart-checkout-walk-e2e.mjs
//   E2E_SHOTS=$HOME/scratch/shots node scripts/cart-checkout-walk-e2e.mjs   # one picture per step
//
// Env: PLAYWRIGHT_CORE (playwright-core module directory, same default as the other
// scripts/*-e2e.mjs), E2E_CHROME (chromium executable; else /usr/bin/google-chrome when it
// exists, else Playwright's own), E2E_SHOTS=<dir> to save screenshots.
//
// Not part of CI: it needs an installed browser and this app's `solid` node_modules, and it
// boots a Vite dev server. market/src/cart-join.test.js and market/src/cart-sync-engine.test.js
// walk the same rules without a browser.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { createRequire } from 'node:module';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repo = path.resolve(here, '..');
const projects = path.resolve(repo, '..');
const PLAYWRIGHT = process.env.PLAYWRIGHT_CORE || path.join(projects, 'pokemon-card-extension', 'node_modules', 'playwright-core');
const SOLID = path.join(repo, 'solid');
const SHOTS = process.env.E2E_SHOTS || '';

const RUN_MS = 300_000;
const STEP_MS = 45_000;
const VITE_BOOT_MS = 60_000;
const DEADLINE = Date.now() + RUN_MS;

const BUYER = 'e2e-walk-0000000000001';
const SELLER = 'e2e-walk-seller-0000002';
const SELLER_NAME = 'e2e-walk-seller';

const CART_SYNC_PATH = '/api/marketplace-cart-sync';
const ADDRESSES_PATH = '/api/account-addresses';
const SETTINGS_PATH = '/api/marketplace-seller-settings';
const LISTINGS_PATH = '/api/marketplace-listings';
const QUOTE_PATH = '/api/marketplace-checkout-quote';

// The storage this browser carries between the steps, named as the site names them
// (market/src/cart-rows.js, market/src/cart-row-edits.js, market/src/auth-session.js).
const CART_KEY = 'pokoin.cartItems';
const SAVED_KEY = 'pokoin.cartSaved';
const GIFT_KEY = 'pokoin.cartGift';
const RECORD_KEY = 'pokoin.cartSync';
const CHECKOUT_KEY = 'pokoin.cartCheckout';
const SESSION_KEY = 'pokoin.auth.session';
// Which account answers the desk-session handshake: no key, no session, signed out.
const ACCOUNT_KEY = 'pokoin.e2e.account';

// How long the account answer is held back in the step that edits while it is
// on its way: long enough that the press is provably before the join.
const HELD_ANSWER_MS = 1500;

// One saved address, mailed to Denmark: the seller ships from Italy and IT → DK is
// a lane the rate table knows, so the cart and checkout pages price a parcel.
const ADDRESSES = [
  { id: 'addr-1', fullName: 'E2e Walker', addressLine1: '1 Test Road', postalCode: '1050', city: 'Kobenhavn', countryCode: 'DK', isDefault: true },
];

const CARDS = {
  a: { cardId: '771204', listingId: 'walk-a', name: 'E2e Walk Card A' },
  b: { cardId: '771205', listingId: 'walk-b', name: 'E2e Walk Card B' },
  c: { cardId: '771206', listingId: 'walk-c', name: 'E2e Walk Card C' },
};

/** A cart row as market/src/cart-rows.js stores it, and the live listing that backs it. */
function cartRow(key, { selected = true, qty = 1 } = {}) {
  const card = CARDS[key];
  return {
    id: card.listingId,
    listingId: card.listingId,
    sellerUid: SELLER,
    sellerName: SELLER_NAME,
    sellerCountry: 'IT',
    cardId: card.cardId,
    name: card.name,
    card: { id: card.cardId, name: card.name },
    href: `/marketplace/en/cards/${card.cardId}`,
    image: '',
    pricePkn: 200,
    addedPricePkn: 200,
    qty,
    stock: 3,
    condition: 'NM',
    selected,
    sellerAcceptsPkn: true,
  };
}

function listingRow(key) {
  const card = CARDS[key];
  return {
    id: card.listingId,
    listingId: card.listingId,
    cardId: card.cardId,
    sellerUid: SELLER,
    sellerName: SELLER_NAME,
    sellerCountry: 'IT',
    quantityAvailable: 3,
    pricePkn: 200,
    status: 'live',
    condition: 'NM',
  };
}

/** The remembered basket in a sync record, in the shape market/src/cart-model.js writes. */
function remembered({ items = [], saved = [], gift = false }) {
  return {
    items: items.map((row) => ({ id: row.id, qty: Number(row.qty) || 1, selected: row.selected !== false })),
    saved: saved.map((row) => row.id),
    gift: Boolean(gift),
  };
}

const { chromium } = createRequire(import.meta.url)(PLAYWRIGHT);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sorted = (list) => [...list].sort();

const children = [];
function start(name, cmd, args, opts) {
  const child = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], ...opts });
  const log = [];
  child.stdout.on('data', (d) => log.push(String(d)));
  child.stderr.on('data', (d) => log.push(String(d)));
  child.log = log;
  child.name = name;
  children.push(child);
  return child;
}

async function waitHttp(url, timeoutMs) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    try {
      const res = await fetch(url);
      if (res.status < 500) return;
    } catch (_) {
      // not up yet
    }
    await sleep(300);
  }
  throw new Error(`timeout waiting for ${url}`);
}

/** A port the system hands out free, so two runs never fight over one. */
function freePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

/** The pages live in the Solid app; its own vite when installed, else the repo's copy. */
function viteBin() {
  for (const dir of [SOLID, path.join(repo, 'market')]) {
    const bin = path.join(dir, 'node_modules', 'vite', 'bin', 'vite.js');
    if (fs.existsSync(bin)) return bin;
  }
  throw new Error('vite is not installed here (npm install in solid/)');
}

function chromePath() {
  if (process.env.E2E_CHROME) return process.env.E2E_CHROME;
  return fs.existsSync('/usr/bin/google-chrome') ? '/usr/bin/google-chrome' : undefined;
}

async function shot(page, name) {
  if (!SHOTS) return;
  fs.mkdirSync(SHOTS, { recursive: true });
  await page.screenshot({ path: path.join(SHOTS, `${name}.png`), fullPage: false });
}

const results = [];
let journal = () => '(the api never started)';
let dumpPage = async () => '';
let clearErrors = () => {};
let journalPrinted = false;

function printJournal() {
  if (journalPrinted) return;
  journalPrinted = true;
  console.error(journal());
}

/** One step, one picture, one time limit: the run ends at the latest on its 5th minute. */
async function step(name, fn) {
  const t0 = Date.now();
  const left = DEADLINE - Date.now();
  if (left <= 0) throw new Error(`the whole run passed its ${RUN_MS / 1000} s`);
  const limitMs = Math.min(STEP_MS, left);
  let timer;
  const limit = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${name}: over the ${limitMs} ms step limit`)), limitMs);
  });
  try {
    // A step judges the errors its own page threw, not one another step met.
    clearErrors();
    await Promise.race([Promise.resolve().then(fn), limit]);
    results.push({ name, ok: true, ms: Date.now() - t0 });
    console.log(`ok   ${name} (${Date.now() - t0} ms)`);
  } catch (error) {
    results.push({ name, ok: false, error: error.message });
    console.log(`FAIL ${name}: ${error.message}`);
    printJournal();
    console.error(`--- what the page showed ---\n${await dumpPage()}`);
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

// ---------------------------------------------------------------- the API this run answers with

/**
 * The row as the service keeps and answers it: `clean_cart_row` in
 * pokoin-rust/crates/commerce/src/domain/cart.rs drops the nested `card`, adds
 * `href` and fills the fields a browser row may leave out. So the account's rows
 * are never the text this browser sent, and the join has to read ids, quantities,
 * ticks, saved ids and the gift flag.
 */
function serverRow(row) {
  const price = Number(row.pricePkn) || 0;
  const clamped = (value, fallback) => Math.min(99, Math.max(1, Number(value) || fallback));
  return {
    id: String(row.id),
    listingId: String(row.listingId || ''),
    sellerUid: String(row.sellerUid || ''),
    cardId: String(row.cardId),
    name: String(row.name || 'Card'),
    image: String(row.image || ''),
    href: row.href || `/marketplace/en/cards/${row.cardId}`,
    pricePkn: price,
    addedPricePkn: Number(row.addedPricePkn) || price,
    addedAt: Number(row.addedAt) || 0,
    sellerAcceptsPkn: row.sellerAcceptsPkn !== false,
    qty: clamped(row.qty, 1),
    stock: clamped(row.stock, 1),
    selected: row.selected !== false,
    unavailable: Boolean(row.unavailable),
    condition: String(row.condition || ''),
    language: String(row.language || ''),
    reverse: false,
    firstEdition: false,
    graded: false,
    gradingCompany: '',
    grade: '',
    signed: false,
    sealed: false,
    setName: '',
    collectorNumber: '',
    sellerName: String(row.sellerName || ''),
    sellerUsername: '',
    sellerCountry: String(row.sellerCountry || '').toUpperCase(),
    nftAvailable: false,
    reserveAvailable: false,
    game: String(row.game || ''),
  };
}

function createApi() {
  const others = new Set();
  const quotes = [];
  const gets = [];
  const puts = [];
  const conflicts = [];
  let cart = { items: [], saved: [], gift: false, rev: 1 };
  let heldMs = 0;
  let answered = 0;

  const snapshot = () => ({ ...cart, items: cart.items.map((r) => ({ ...r })), saved: cart.saved.map((r) => ({ ...r })) });

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const route = url.pathname;
    const chunks = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('error', () => res.destroy());
    req.on('end', () => {
      const send = (code, obj) => {
        if (res.writableEnded) return;
        res.writeHead(code, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(obj));
      };
      const body = () => {
        try {
          return JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
        } catch (_) {
          return {};
        }
      };
      if (route === CART_SYNC_PATH && req.method === 'GET') {
        gets.push(url.search);
        const answer = () => {
          answered += 1;
          send(200, snapshot());
        };
        if (heldMs) return setTimeout(answer, heldMs);
        return answer();
      }
      if (route === CART_SYNC_PATH && req.method === 'PUT') {
        const sent = body();
        if (Number(sent.baseRev) !== cart.rev) {
          conflicts.push({ asked: sent.baseRev, is: cart.rev });
          return send(409, { error: 'The account cart changed underneath this save.', cart: snapshot() });
        }
        puts.push({
          baseRev: sent.baseRev,
          items: (sent.items || []).map(serverRow),
          saved: (sent.saved || []).map(serverRow),
          gift: Boolean(sent.gift),
        });
        const last = puts.at(-1);
        cart = { items: last.items, saved: last.saved, gift: last.gift, rev: cart.rev + 1 };
        return send(200, snapshot());
      }
      if (route === ADDRESSES_PATH) return send(200, { addresses: ADDRESSES });
      if (route === SETTINGS_PATH) {
        if (url.searchParams.has('sellers')) return send(200, { pknRefused: [] });
        return send(200, { pknPaused: { purchases: false, payouts: false, topUps: false } });
      }
      // The live re-check's listings: the very listing the cart row points at, in stock at
      // the price the row carries, so no line is unticked, repriced or taken out.
      if (route === LISTINGS_PATH) {
        const cardId = url.searchParams.get('cardId');
        const key = Object.keys(CARDS).find((name) => CARDS[name].cardId === cardId);
        return send(200, { listings: key ? [listingRow(key)] : [] });
      }
      if (route === QUOTE_PATH && req.method === 'POST') {
        const sent = body();
        quotes.push(sent);
        // One parcel IT → DK: the total before the balance voucher and what the card pays.
        return send(200, {
          itemsSubtotalCents: 1200,
          shippingTotalCents: 130,
          buyerMarkupCents: 36,
          insuranceCents: 0,
          grandTotalCents: 1366,
          chargeCents: sent?.usePknDiscount === true ? 1346 : 1366,
          preview: false,
          shipments: [{ fromCountry: 'IT', toCountry: 'DK', amountCents: 130 }],
          pknVoucher: { pkn: 40, eurCents: 20 },
          ...(sent?.usePknDiscount === true ? { pknDiscount: { applied: true, pkn: 40, eurCents: 20 } } : {}),
          sellerOrigins: { [SELLER]: 'IT' },
        });
      }
      // Anything else the pages ask gets an empty answer; its name is kept for a failing step.
      if (route.startsWith('/api/')) others.add(`${req.method} ${route}`);
      return send(200, {});
    });
  });

  /** Waits until the page has asked this many times; a count that never grows is a failure. */
  async function waitFor(list, count, timeoutMs = 15_000) {
    const until = Date.now() + timeoutMs;
    while (Date.now() < until) {
      if (list.length >= count) return true;
      await sleep(100);
    }
    return false;
  }

  return {
    server,
    others,
    quotes,
    gets,
    puts,
    conflicts,
    listen: (port) => new Promise((resolve) => server.listen(port, '127.0.0.1', resolve)),
    /** The account basket as this stand-in keeps it. */
    ids: () => cart.items.map((row) => row.id),
    savedIds: () => cart.saved.map((row) => row.id),
    rev: () => cart.rev,
    answeredGets: () => answered,
    holdAnswer: (ms) => { heldMs = ms; },
    /** The account cart as of a sync, with the revision the browser last agreed to. */
    setCart: ({ items = [], saved = [], gift = false }) => {
      cart = { items: items.map(serverRow), saved: saved.map(serverRow), gift: Boolean(gift), rev: cart.rev + 1 };
      answered = 0;
    },
    /** A different device adds a card to the account basket. */
    deviceAdd: (row) => {
      cart = { ...cart, items: [...cart.items, serverRow(row)], rev: cart.rev + 1 };
    },
    waitForGets: (count) => waitFor(gets, count),
    waitForPuts: (count) => waitFor(puts, count),
  };
}

// ---------------------------------------------------------------- the page's own selectors

const signInCta = (page) => page.locator('a.bk-checkout', { hasText: 'Sign in to check out' });
const proceedCta = (page) => page.locator('a.bk-checkout', { hasText: 'Proceed to checkout' });
const payButton = (page) => page.getByRole('button', { name: 'Pay with Stripe' });
const basketTitles = (page) => page.locator('section.bk-basket a.bk-title').allTextContents();
const savedTitles = (page) => page.locator('.bk-saved a.bk-saved-title').allTextContents();
const checkoutNames = (page) => page.locator('.bag-row.summary strong.bag-name').allTextContents();
const moveCta = (page, name) => page.locator('.bk-saved', { hasText: name }).locator('button', { hasText: 'Move to cart' });
const lineBox = (page, name) => page.getByRole('checkbox', { name: `Buy ${name} at checkout` });

async function dismissCookies(page) {
  const button = page.locator('.cookie-banner button.cookie-essential');
  if (await button.count()) await button.click({ timeout: 3000 }).catch(() => {});
}

/** One fee line the server priced, by its label. */
async function feeLine(page, label) {
  return page.evaluate((wanted) => {
    for (const row of document.querySelectorAll('.fee-lines > div')) {
      const head = row.querySelector('dt');
      if (head && head.textContent.trim() === wanted) return (row.querySelector('dd')?.textContent || '').trim();
    }
    return '';
  }, label).catch(() => '');
}

async function waitForFeeLine(page, label, timeoutMs = 20_000) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    const value = await feeLine(page, label);
    if (value) return value;
    await sleep(150);
  }
  return '';
}

/** Waits until the basket lists exactly these card names, in any order. */
async function waitForList(read, names, timeoutMs = 20_000) {
  const until = Date.now() + timeoutMs;
  const want = sorted(names);
  let seen = [];
  while (Date.now() < until) {
    seen = sorted(await read().catch(() => []));
    if (seen.join('|') === want.join('|')) return true;
    await sleep(150);
  }
  return false;
}

const shown = (names) => (sorted(names).join(' + ') || 'nothing').replace(/E2e Walk /g, '');

/** What this browser's sync record says, read out of the page. */
const readRecord = (page) => page.evaluate((key) => {
  try {
    return JSON.parse(localStorage.getItem(key) || 'null');
  } catch (_) {
    return null;
  }
}, RECORD_KEY);

// ---------------------------------------------------------------- run

async function main() {
  const apiPort = await freePort();
  const vitePort = await freePort();
  const api = createApi();
  await api.listen(apiPort);
  journal = () => [
    '--- api journal ---',
    `cart GETs: ${api.gets.length}`,
    `cart PUTs: ${api.puts.length}`,
    ...api.puts.map((sent, index) => `  ${index + 1}. baseRev ${sent.baseRev} → items=${sent.items.map((r) => r.id).join('+') || 'none'} saved=${sent.saved.map((r) => r.id).join('+') || 'none'} gift=${sent.gift}`),
    `stale baseRev refused: ${api.conflicts.length}${api.conflicts.map((c) => ` (asked ${c.asked}, account at ${c.is})`).join('')}`,
    `quote requests: ${api.quotes.length}`,
    `other api paths answered with {}: ${[...api.others].join(', ') || 'none'}`,
  ].join('\n');

  start('vite', process.execPath, [viteBin(), '--port', String(vitePort), '--strictPort', '--host', '127.0.0.1'], {
    cwd: SOLID,
    // POKOIN_API_PROXY is where Vite forwards /api (solid/vite.config.js);
    // VITE_POKOIN_API_ORIGIN is what makes the SPA ask /api at all instead of
    // api.pokoin.com (market/src/extension-auth-bridge.js).
    env: {
      ...process.env,
      PORT: String(vitePort),
      POKOIN_API_PROXY: `http://127.0.0.1:${apiPort}`,
      VITE_POKOIN_API_ORIGIN: `http://127.0.0.1:${vitePort}`,
    },
  });
  await waitHttp(`http://127.0.0.1:${vitePort}/cart`, VITE_BOOT_MS);
  const base = `http://127.0.0.1:${vitePort}`;

  const browser = await chromium.launch({
    headless: true,
    executablePath: chromePath(),
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: 'en-US' });
  // Nothing leaves the machine: foreign hosts are aborted, and so are the three paths
  // Vite forwards to production (solid/vite.config.js) — aborted here, Vite never gets
  // them and nothing is asked of rpc, cardscan or the image CDN.
  const VITE_TO_PRODUCTION = ['/chain', '/cardscan/identify', '/card-images'];
  await context.route((target) => {
    const url = new URL(target);
    if (!/^https?:$/.test(url.protocol)) return false;
    if (!['127.0.0.1', 'localhost', '::1'].includes(url.hostname)) return true;
    return VITE_TO_PRODUCTION.some((via) => url.pathname === via || url.pathname.startsWith(`${via}/`));
  }, (route) => route.abort('blockedbyclient'));

  // The desk session, signed in or out by one storage key: a step that leaves the key
  // away never answers the handshake the app shell asks (solid/src/stores/auth.js), so
  // the page is a signed-out visitor with a cart on disk and no bearer to sync with.
  await context.addInitScript((key) => {
    window.addEventListener('message', (event) => {
      if (!event || event.data?.type !== 'POKOIN_EXTENSION_DESK_SESSION_REQUEST') return;
      let uid = '';
      try {
        uid = localStorage.getItem(key) || '';
      } catch (_) {
        uid = '';
      }
      if (!uid) return;
      window.postMessage({
        type: 'POKOIN_EXTENSION_DESK_SESSION',
        source: 'pokemon-card-extension',
        token: `buyer:${uid}`,
        uid,
        expiresAt: Date.now() + 3600_000,
      }, window.location.origin);
    });
  }, ACCOUNT_KEY);

  const page = await context.newPage();
  page.setDefaultTimeout(15_000);
  page.setDefaultNavigationTimeout(25_000);
  dumpPage = async () => String(await page.evaluate(() => document.body.innerText).catch(() => '(the page is gone)')).slice(0, 1500);
  const pageErrors = [];
  clearErrors = () => { pageErrors.length = 0; };
  page.on('pageerror', (error) => {
    pageErrors.push(error.message);
    console.log('pageerror', error.message);
  });
  page.on('console', (message) => {
    if (message.type() === 'error') console.log('console', message.text().slice(0, 300));
  });

  // One load before anything is seeded: this origin's localStorage only exists once a
  // page of it is open, and every step writes its basket into it from here on.
  await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });

  /** This browser's storage for the next load: the basket, the record, the session. */
  async function seed({ items = [], saved = [], record = null, checkout = null, signedIn = false } = {}) {
    await page.evaluate((input) => {
      const k = input.keys;
      localStorage.setItem(k.cart, JSON.stringify(input.items));
      localStorage.setItem(k.saved, JSON.stringify(input.saved));
      localStorage.removeItem(k.gift);
      if (input.record) localStorage.setItem(k.record, JSON.stringify(input.record));
      else localStorage.removeItem(k.record);
      if (input.checkout) localStorage.setItem(k.checkout, JSON.stringify(input.checkout));
      else localStorage.removeItem(k.checkout);
      if (input.uid) {
        localStorage.setItem(k.account, input.uid);
      } else {
        localStorage.removeItem(k.account);
        // A signed-out visitor: no cached session for the pages to paint as an account.
        localStorage.removeItem(k.session);
        for (const cookie of ['pokoin.auth.session.cookie', 'pokoin.auth.token']) {
          document.cookie = `${cookie}=; Path=/; Max-Age=0`;
        }
      }
      localStorage.removeItem('pokoin.recents');
      localStorage.removeItem('pokoin.watchlist');
    }, {
      keys: {
        cart: CART_KEY,
        saved: SAVED_KEY,
        gift: GIFT_KEY,
        record: RECORD_KEY,
        checkout: CHECKOUT_KEY,
        account: ACCOUNT_KEY,
        session: SESSION_KEY,
      },
      items,
      saved,
      record,
      checkout,
      uid: signedIn ? BUYER : '',
    });
  }

  try {
    await step('a signed-out cart asks to sign in, and its card reaches the account once signed in', async () => {
      api.setCart({ items: [] });
      // The last visit's record, with the card added after it: the account never saw it.
      await seed({
        items: [cartRow('a')],
        record: { uid: BUYER, rev: api.rev(), dirty: false, synced: remembered({ items: [] }) },
      });
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name]), `the signed-out cart shows ${shown(await basketTitles(page))}`);
      await signInCta(page).waitFor({ state: 'visible' });
      assert.equal(await signInCta(page).getAttribute('href'), '/auth?from=%2Fcheckout');
      assert.equal(api.puts.length, 0, 'a signed-out cart was sent to the account');
      await shot(page, '01-signed-out-cart');
      await signInCta(page).click();
      await page.waitForURL(/\/auth\?from=%2Fcheckout/);
      await shot(page, '02-asked-to-sign-in');

      // Signed in the way the Chrome side panel signs the desk in.
      await seed({
        items: [cartRow('a')],
        record: { uid: BUYER, rev: api.rev(), dirty: false, synced: remembered({ items: [] }) },
        signedIn: true,
      });
      api.quotes.length = 0;
      await page.goto(`${base}/checkout`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      await page.locator('h1.page-title').first().waitFor({ state: 'visible', timeout: 25_000 });
      assert.ok(sorted(await checkoutNames(page)).includes(CARDS.a.name), `checkout lists ${shown(await checkoutNames(page))}`);
      assert.ok(await waitForFeeLine(page, 'Total'), 'checkout priced no total');
      assert.equal(api.quotes.length, 1, `checkout asked ${api.quotes.length} quotes for one visit`);
      await payButton(page).waitFor({ state: 'visible' });
      assert.equal(await payButton(page).isDisabled(), false, 'the pay button cannot be pressed');
      assert.ok(await api.waitForPuts(1), 'the account was never asked to hold the card');
      assert.deepEqual(api.ids(), ['walk-a']);
      const record = await readRecord(page);
      assert.equal(record.uid, BUYER);
      assert.deepEqual(record.synced.items.map((row) => row.id), ['walk-a']);
      await shot(page, '03-signed-in-checkout');
    });

    await step('a card the account gained is there beside this browser card', async () => {
      const before = api.puts.length;
      api.deviceAdd(cartRow('b'));
      assert.deepEqual(sorted(api.ids()), ['walk-a', 'walk-b']);
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name, CARDS.b.name]), `the cart shows ${shown(await basketTitles(page))}`);
      // Two quiet seconds: meeting a card the account added is nothing to send back.
      await sleep(2500);
      assert.equal(api.puts.length, before, 'the visit sent its own cart back over the account card');
      assert.deepEqual(sorted((await readRecord(page)).synced.items.map((row) => row.id)), ['walk-a', 'walk-b']);
      await shot(page, '04-account-card-added');
    });

    await step('a card moved out of Saved while the account answer is on its way stays moved', async () => {
      api.setCart({ items: [cartRow('a')], saved: [cartRow('c')] });
      api.holdAnswer(HELD_ANSWER_MS);
      await seed({
        items: [cartRow('a')],
        saved: [cartRow('c')],
        record: { uid: BUYER, rev: api.rev(), dirty: false, synced: remembered({ items: [cartRow('a')], saved: [cartRow('c')] }) },
        signedIn: true,
      });
      const askedBefore = api.gets.length;
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name]), 'the cart never painted');
      assert.ok(await api.waitForGets(askedBefore + 1), 'the account cart was never asked');
      assert.equal(api.answeredGets(), 0, 'the account answered before the press, so nothing was edited during it');
      const before = api.puts.length;
      await moveCta(page, CARDS.c.name).click();
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name, CARDS.c.name]), 'the moved card did not reach the basket at once');
      assert.ok(await waitForList(() => savedTitles(page), []), 'the card is still in Saved for later');
      await shot(page, '05-moved-while-answering');
      // The held answer lands: the join follows the move instead of undoing it.
      assert.ok(await api.waitForPuts(before + 1), 'the move was never sent to the account');
      assert.deepEqual(sorted(api.ids()), ['walk-a', 'walk-c']);
      assert.deepEqual(api.savedIds(), [], 'the account kept the card in Saved for later');
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name, CARDS.c.name]), 'the answer took the moved card back out of the basket');
      assert.ok(await waitForList(() => savedTitles(page), []), 'the answer put the card back in Saved');
      api.holdAnswer(0);
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name, CARDS.c.name]), `after a reload the cart shows ${shown(await basketTitles(page))}`);
      assert.ok(await waitForList(() => savedTitles(page), []), 'after a reload the card is back in Saved');
      assert.deepEqual(pageErrors, [], 'the page threw while the answer was held back');
      await shot(page, '06-moved-after-reload');
    });

    await step('back from Stripe drops the paid card here and on the account, and keeps the unticked one', async () => {
      api.setCart({ items: [cartRow('a'), cartRow('b', { selected: false })] });
      await seed({
        items: [cartRow('a'), cartRow('b', { selected: false })],
        record: {
          uid: BUYER,
          rev: api.rev(),
          dirty: false,
          synced: remembered({ items: [cartRow('a'), cartRow('b', { selected: false })] }),
        },
        checkout: { ids: ['walk-a'], at: Date.now() },
        signedIn: true,
      });
      const before = api.puts.length;
      await page.goto(`${base}/orders?eur_session=cs_e2e_walk_0001&order=813624`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      assert.ok(await api.waitForPuts(before + 1), 'settling the paid card sent nothing to the account');
      assert.deepEqual(api.ids(), ['walk-b'], 'the account still holds the paid card');
      // Still on the orders page: it says what happened, and only once.
      assert.match(await page.locator('main').innerText(), /Payment submitted\./, 'the orders page never said the payment went in');
      assert.doesNotMatch(await page.locator('main').innerText(), /Something went wrong/, 'the orders page shows its error screen');
      assert.equal(await page.evaluate((key) => localStorage.getItem(key), CHECKOUT_KEY), null, 'the paid rows are still noted in storage');
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.b.name]), `after the Stripe return the cart shows ${shown(await basketTitles(page))}`);
      assert.equal(await lineBox(page, CARDS.b.name).isChecked(), false, 'the card that stayed is ticked');
      assert.deepEqual((await readRecord(page)).synced.items.map((row) => row.id), ['walk-b']);
      await shot(page, '07-paid-card-gone');
      // The next load agrees: the paid card does not come back.
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.b.name]), `a second load shows ${shown(await basketTitles(page))}`);
      assert.deepEqual(api.ids(), ['walk-b']);
      assert.deepEqual(pageErrors, [], 'the page threw on the way back from Stripe');
      await shot(page, '08-paid-card-still-gone');
    });

    await step('the desktop cart walks to a pressable Pay with Stripe', async () => {
      // A ticked card of its own, and this browser's record agreeing with the account:
      // the walk is about the cart → checkout → pay path, not about a join.
      api.setCart({ items: [cartRow('a')] });
      await seed({
        items: [cartRow('a')],
        record: { uid: BUYER, rev: api.rev(), dirty: false, synced: remembered({ items: [cartRow('a')] }) },
        signedIn: true,
      });
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${base}/cart`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      assert.ok(await waitForList(() => basketTitles(page), [CARDS.a.name]), 'the desktop cart never painted');
      await proceedCta(page).waitFor({ state: 'visible' });
      api.quotes.length = 0;
      await proceedCta(page).click();
      await page.waitForURL(/\/checkout/);
      assert.ok(await waitForFeeLine(page, 'Total'), 'checkout priced no total');
      // The quiet second the join and the live re-check take: a visit asks once.
      await sleep(1500);
      assert.equal(api.quotes.length, 1, `checkout asked ${api.quotes.length} quotes for one visit`);
      await payButton(page).waitFor({ state: 'visible' });
      assert.equal(await payButton(page).isDisabled(), false, 'the pay button cannot be pressed');
      assert.deepEqual(pageErrors, [], 'the page threw on the way to the pay button');
      await shot(page, '09-desktop-checkout');
    });
  } finally {
    await browser.close().catch(() => {});
    for (const child of children) child.kill('SIGTERM');
    api.server.close();
  }
}

let exitCode = 0;
const watchdog = setTimeout(() => {
  console.error(`FAIL the whole run passed its ${RUN_MS / 1000} s`);
  printJournal();
  for (const child of children) child.kill('SIGTERM');
  process.exit(1);
}, RUN_MS);

try {
  await main();
} catch (error) {
  exitCode = 1;
  console.error(error);
  for (const child of children) {
    console.error(`--- ${child.name} log tail ---\n${child.log.slice(-30).join('')}`);
  }
} finally {
  clearTimeout(watchdog);
  const passed = results.filter((r) => r.ok).length;
  console.log(`\n${passed}/${results.length} steps passed`);
  process.exit(exitCode);
}
