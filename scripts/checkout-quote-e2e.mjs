#!/usr/bin/env node
// End to end: /checkout asks the quote API once per change, and not for a change
// that did not happen.
//
// What this drives in a real browser: the checkout page of a signed-in buyer whose
// cart holds one ticked card. A throwaway API answers the saved addresses, the seller
// settings (the pause, and the sellers who take no PKN), the account cart and
// POST /api/marketplace-checkout-quote, counting every quote request and keeping its body.
// The page asks once for the first price and then only for a chosen address, a ticked
// balance box, a refused quote, a "Try again" press, a refused card payment or a tab
// that comes back to a quote older than five minutes — and a 409 on the Stripe session
// re-prices once without anything ever reaching Stripe, whether it is the purchases
// pause or a changed listing price.
//
// Start it (this script starts Vite and its own throwaway API; nothing else has to run):
//   node scripts/checkout-quote-e2e.mjs
//   E2E_SHOTS=/tmp/shots node scripts/checkout-quote-e2e.mjs   # one picture per step
//
// Env: PLAYWRIGHT_CORE (playwright-core module directory, same default as the other
// scripts/*-e2e.mjs), E2E_CHROME (chromium executable; else /usr/bin/google-chrome when it
// exists, else Playwright's own), E2E_SHOTS=<dir> to save screenshots.
//
// Not part of CI: it needs an installed browser and this app's `solid` node_modules, and it
// boots a Vite dev server. solid/src/lib/checkout-quote.test.js walks the same rules without
// a browser.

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

const RUN_MS = 180_000;
const STEP_MS = 30_000;
const VITE_BOOT_MS = 60_000;
const DEADLINE = Date.now() + RUN_MS;

const BUYER = 'e2e-buyer-0000000000002';
const SELLER = 'e2e-seller-0000000000003';
const SELLER_NAME = 'e2e-seller';
const CARD = { id: '771204', name: 'E2e Checkout Card' };

const ADDRESSES_PATH = '/api/account-addresses';
const SETTINGS_PATH = '/api/marketplace-seller-settings';
const CART_SYNC_PATH = '/api/marketplace-cart-sync';
const QUOTE_PATH = '/api/marketplace-checkout-quote';
const SESSION_PATH = '/api/create-order-checkout-session';

// The sentence market/src/pkn-pause.js writes, and one this run's API refuses a
// quote with: a step passes when the page shows exactly these.
const PKN_PAUSED = 'PKN payment is paused at the moment; card payment works.';
const QUOTE_REFUSED = 'The shipping lane is closed at the moment.';
// The text orders.rs writes when the listing price moved, and the clause
// market/src/checkout-model.js adds to any 409 the session route answers with.
const PRICE_CHANGED = 'Listing price changed. Refresh your cart.';
const SESSION_REFUSED = `${PRICE_CHANGED} Refresh the card in your cart and try again — nothing was charged.`;

// Two saved addresses, both mailed to Denmark: the seller ships from Italy and IT → DK is
// a lane the rate table knows (market/src/shipping-rates.json, it-dk-small), so only the
// address moves between the two steps that change it.
const ADDRESSES = [
  { id: 'addr-1', fullName: 'E2e Buyer', addressLine1: '1 Test Road', postalCode: '1050', city: 'Kobenhavn', countryCode: 'DK', isDefault: true },
  { id: 'addr-2', fullName: 'E2e Buyer', addressLine1: '2 Test Road', postalCode: '1050', city: 'Kobenhavn', countryCode: 'DK', isDefault: false },
];

// The cart as market/src/cart-rows.js reads it: one row, ticked, from one seller.
const CART_ROW = {
  id: 'row-1',
  listingId: 'listing-1',
  sellerUid: SELLER,
  sellerName: SELLER_NAME,
  sellerCountry: 'IT',
  cardId: CARD.id,
  name: CARD.name,
  card: { id: CARD.id, name: CARD.name },
  href: `/marketplace/en/cards/${CARD.id}`,
  image: '',
  pricePkn: 200,
  addedPricePkn: 200,
  qty: 1,
  stock: 1,
  condition: 'NM',
  selected: true,
  sellerAcceptsPkn: true,
};

const { chromium } = createRequire(import.meta.url)(PLAYWRIGHT);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const flatten = (value) => String(value || '').replace(/\s+/g, ' ').trim();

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
let journalPrinted = false;

function printJournal() {
  if (journalPrinted) return;
  journalPrinted = true;
  console.error(journal());
}

/** One step, one picture, one time limit: the run ends at the latest on its 3rd minute. */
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
 * What the page prices: one parcel IT → DK, and the server's own balance voucher.
 * `grandTotalCents` is the total before the discount and `chargeCents` what the card
 * pays after it, which is how checkout-model.js reads the two. While purchases are
 * paused the server offers no voucher and applies no discount whatever the request
 * asks (marketplace_checkout_quote in pokoin-rust/crates/commerce/src/handlers/addresses.rs).
 */
function quoteAnswer(sent, paused) {
  const discounted = !paused && sent?.usePknDiscount === true;
  const discountEurCents = discounted ? 20 : 0;
  const grandTotalCents = 1366;
  return {
    itemsSubtotalCents: 1200,
    shippingTotalCents: 130,
    buyerMarkupCents: 36,
    insuranceCents: 0,
    grandTotalCents,
    chargeCents: grandTotalCents - discountEurCents,
    preview: false,
    shipments: [{ fromCountry: 'IT', toCountry: 'DK', amountCents: 130 }],
    pknVoucher: paused ? { pkn: 0, eurCents: 0 } : { pkn: 40, eurCents: 20 },
    ...(discounted ? { pknDiscount: { applied: true, pkn: 40, eurCents: 20 } } : {}),
    // The seller's own country: the parcels read it and the request must not move.
    sellerOrigins: { [SELLER]: 'IT' },
  };
}

function createApi() {
  const others = new Set();
  const quotes = [];
  const sessions = [];
  let refuseNextQuote = false;
  // Set once by a step: the next session is refused with a changed listing price,
  // which is not the pause and leaves the purchases open.
  let refuseNextSession = false;
  // Set once this stand-in has refused a session with pkn_paused: its quotes then offer
  // no PKN discount, as the real server does while purchases are paused.
  let purchasesPaused = false;
  // The account cart this stand-in keeps. An empty answer is read back as an empty
  // account cart and replaces the browser's (market/src/cart-model.js), so it starts
  // with the one row and a PUT stores what the page saved.
  let cart = { items: [CART_ROW], saved: [], gift: false, rev: 1 };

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
      if (route === ADDRESSES_PATH) return send(200, { addresses: ADDRESSES });
      // One path, told apart by its `sellers` query. The pause is answered as
      // market/src/pkn-pause.js reads it and stays off: the pause reaches the page
      // only through the refusal that pauses purchases, so no step before it is
      // about a paused account.
      if (route === SETTINGS_PATH) {
        if (url.searchParams.has('sellers')) return send(200, { pknRefused: [] });
        return send(200, { pknPaused: { purchases: false, payouts: false, topUps: false } });
      }
      if (route === QUOTE_PATH && req.method === 'POST') {
        const sent = body();
        quotes.push(sent);
        if (refuseNextQuote) {
          refuseNextQuote = false;
          return send(422, { error: QUOTE_REFUSED });
        }
        return send(200, quoteAnswer(sent, purchasesPaused));
      }
      if (route === SESSION_PATH && req.method === 'POST') {
        sessions.push(body());
        if (refuseNextSession) {
          refuseNextSession = false;
          return send(409, { error: PRICE_CHANGED });
        }
        purchasesPaused = true;
        return send(409, { code: 'pkn_paused', error: PKN_PAUSED });
      }
      if (route === CART_SYNC_PATH) {
        if (req.method === 'PUT') {
          const sent = body();
          cart = { items: sent.items || [], saved: sent.saved || [], gift: Boolean(sent.gift), rev: cart.rev + 1 };
        }
        return send(200, cart);
      }
      // Anything else the pages ask gets an empty answer; its name is kept for a failing step.
      if (route.startsWith('/api/')) others.add(`${req.method} ${route}`);
      return send(200, {});
    });
  });

  /** Waits until the page has asked this many times; a count that never grows is a failure. */
  async function waitFor(count, list, timeoutMs = 12_000) {
    const until = Date.now() + timeoutMs;
    while (Date.now() < until) {
      if (list.length >= count) return true;
      await sleep(100);
    }
    return false;
  }

  return {
    server,
    quotes,
    sessions,
    others,
    refuseNextQuote: () => { refuseNextQuote = true; },
    refuseNextSession: () => { refuseNextSession = true; },
    listen: (port) => new Promise((resolve) => server.listen(port, '127.0.0.1', resolve)),
    waitForQuotes: (count) => waitFor(count, quotes),
    waitForSessions: (count) => waitFor(count, sessions),
  };
}

// ---------------------------------------------------------------- the page's own selectors

function addressPanel(page) {
  return page.locator('section.desk-panel').filter({ hasText: 'Shipping address' });
}

const addressSelect = (page) => addressPanel(page).locator('select').first();
const balanceBox = (page) => page.locator('label.checkout-pkn-voucher input[type="checkbox"]').first();
const payButton = (page) => page.getByRole('button', { name: 'Pay with Stripe' });
const retryButton = (page) => page.getByRole('button', { name: 'Try again' });

async function dismissCookies(page) {
  const button = page.locator('.cookie-banner button.cookie-essential');
  if (await button.count()) await button.click({ timeout: 3000 }).catch(() => {});
}

/**
 * One fee line the server priced, by its label. The branch without a quote calls its
 * last line "Estimated total", so an empty "Total" here means the page has no quote.
 */
async function feeLine(page, label) {
  return page.evaluate((wanted) => {
    for (const row of document.querySelectorAll('.fee-lines > div')) {
      const head = row.querySelector('dt');
      if (head && head.textContent.trim() === wanted) return (row.querySelector('dd')?.textContent || '').trim();
    }
    return '';
  }, label).catch(() => '');
}

async function waitForFeeLine(page, label, timeoutMs = 15_000) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    const value = await feeLine(page, label);
    if (value) return value;
    await sleep(150);
  }
  return '';
}

/** Every alert the page shows at this moment, in order. */
async function alertTexts(page) {
  const alerts = page.locator('.desk-alert');
  const shown = [];
  for (let index = 0; index < await alerts.count(); index += 1) {
    shown.push(flatten(await alerts.nth(index).textContent()));
  }
  return shown;
}

/** Waits for one alert; a page whose alert never reads that is a failure. */
async function expectAlert(page, line, what) {
  const until = Date.now() + 12_000;
  while (Date.now() < until) {
    const shown = await alertTexts(page);
    if (shown.includes(line)) return;
    await sleep(150);
  }
  throw new Error(`${what}: expected the alert "${line}", the page shows ${(await alertTexts(page)).join(' / ') || '(no alert)'}`);
}

/** What one quote request moved: the fields the page's request body carries. */
function quoteShape(sent) {
  return JSON.stringify({
    shippingAddressId: sent?.shippingAddressId || '',
    toCountry: sent?.toCountry || '',
    shippingService: sent?.shippingService || '',
    tracked: Boolean(sent?.tracked),
    insurance: Boolean(sent?.insurance),
    usePknDiscount: Boolean(sent?.usePknDiscount),
    items: (sent?.items || []).length,
  });
}

// ---------------------------------------------------------------- run

async function main() {
  const apiPort = await freePort();
  const vitePort = await freePort();
  const api = createApi();
  await api.listen(apiPort);
  journal = () => [
    '--- api journal ---',
    `quote requests: ${api.quotes.length}`,
    ...api.quotes.map((sent, index) => `  ${index + 1}. ${quoteShape(sent)}`),
    `stripe sessions refused: ${api.sessions.length}`,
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
  await waitHttp(`http://127.0.0.1:${vitePort}/checkout`, VITE_BOOT_MS);

  const browser = await chromium.launch({
    headless: true,
    executablePath: chromePath(),
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US' });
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

  // The cart before any page script runs: solid/src/stores/cart.js reads these keys
  // when its module loads, so the row is there for /checkout to price.
  await context.addInitScript((row) => {
    try {
      localStorage.setItem('pokoin.cartItems', JSON.stringify([row]));
      localStorage.removeItem('pokoin.cartSaved');
      localStorage.removeItem('pokoin.cart.pknDiscount');
      localStorage.removeItem('pokoin.cart.insurance');
    } catch (_) {
      /* no storage: the run cannot price a cart */
    }
  }, CART_ROW);

  // Signed in the way the Chrome side panel signs the desk in (solid/src/stores/auth.js).
  await context.addInitScript((uid) => {
    window.addEventListener('message', (event) => {
      if (event.data && event.data.type === 'POKOIN_EXTENSION_DESK_SESSION_REQUEST') {
        window.postMessage({
          type: 'POKOIN_EXTENSION_DESK_SESSION',
          source: 'pokemon-card-extension',
          token: `buyer:${uid}`,
          uid,
          expiresAt: Date.now() + 3600_000,
        }, window.location.origin);
      }
    });
  }, BUYER);

  const page = await context.newPage();
  page.setDefaultTimeout(12_000);
  page.setDefaultNavigationTimeout(20_000);
  dumpPage = async () => String(await page.evaluate(() => document.body.innerText).catch(() => '(the page is gone)')).slice(0, 1200);
  const pageErrors = [];
  page.on('pageerror', (error) => {
    pageErrors.push(error.message);
    console.log('pageerror', error.message);
  });
  page.on('console', (message) => {
    if (message.type() === 'error') console.log('console', message.text().slice(0, 300));
  });

  // The total the page priced before anything was refused: "the total is back" means
  // this number is on the page again.
  let pricedTotal = '';

  try {
    await step('the page opens, prices the one card once and stays quiet', async () => {
      await page.goto(`http://127.0.0.1:${vitePort}/checkout`, { waitUntil: 'domcontentloaded' });
      await dismissCookies(page);
      // The desk is behind RequireSignIn: this heading is there once the session
      // gate opened, so a stall is named here instead of looking like a quote bug.
      await page.locator('h1.page-title').first().waitFor({ state: 'visible', timeout: 20_000 });
      assert.ok(await api.waitForQuotes(1), `no quote request arrived (${api.quotes.length})`);
      pricedTotal = await waitForFeeLine(page, 'Total');
      assert.ok(pricedTotal, 'the page shows no total');
      await payButton(page).waitFor({ state: 'visible' });
      assert.equal(await payButton(page).isDisabled(), false, 'the pay button cannot be pressed');
      // Six quiet seconds: one answer, one request. Both saved addresses mail from the
      // same Italian seller to Denmark, so anything asked here is the same request again.
      await sleep(6000);
      assert.equal(
        api.quotes.length,
        1,
        `six quiet seconds after the first answer the page asked ${api.quotes.length} times for the same request`,
      );
      assert.deepEqual(pageErrors, [], 'the page threw while it opened');
      await shot(page, '01-first-quote');
    });

    await step('another saved address asks once more, with that address in the body', async () => {
      const before = api.quotes.length;
      await addressSelect(page).selectOption('addr-2');
      assert.ok(await api.waitForQuotes(before + 1), `choosing the second address asked nothing (${api.quotes.length})`);
      assert.equal(api.quotes.at(-1).shippingAddressId, 'addr-2', 'the body carries the other address');
      const after = api.quotes.length;
      await sleep(2000);
      assert.equal(api.quotes.length, after, 'two quiet seconds asked again');
      await shot(page, '02-second-address');
    });

    await step('ticking the balance box asks once more, with the discount in the body', async () => {
      const before = api.quotes.length;
      await balanceBox(page).waitFor({ state: 'visible' });
      await balanceBox(page).check();
      assert.ok(await api.waitForQuotes(before + 1), `ticking the balance box asked nothing (${api.quotes.length})`);
      assert.equal(api.quotes.at(-1).usePknDiscount, true, 'the body asks for the discount');
      // The server's discount is its own two lines: the total stays, the card charge drops.
      const discount = await waitForFeeLine(page, 'PKN balance discount');
      assert.ok(discount, 'the server priced no discount, so the page shows no discount line');
      const charge = await waitForFeeLine(page, 'Card charge');
      assert.ok(charge && charge !== pricedTotal, `the card charge is "${charge || '(none)'}"`);
      const after = api.quotes.length;
      await sleep(2000);
      assert.equal(api.quotes.length, after, 'two quiet seconds asked again');
      await shot(page, '03-balance-box');
    });

    await step('a refused quote shows its text and the Try again button, then nothing', async () => {
      const before = api.quotes.length;
      api.refuseNextQuote();
      await addressSelect(page).selectOption('addr-1');
      assert.ok(await api.waitForQuotes(before + 1), `the change asked nothing (${api.quotes.length})`);
      assert.equal(api.quotes.at(-1).shippingAddressId, 'addr-1', 'the body carries the first address');
      await expectAlert(page, QUOTE_REFUSED, 'the page after a refused quote');
      await retryButton(page).waitFor({ state: 'visible' });
      await shot(page, '04-quote-refused');
      // Three quiet seconds: a dropped quote is not asked for again on its own.
      const after = api.quotes.length;
      await sleep(3000);
      assert.equal(api.quotes.length, after, 'the quiet seconds asked again');
    });

    await step('Try again asks once more and the total is back', async () => {
      const before = api.quotes.length;
      await retryButton(page).click();
      assert.ok(await api.waitForQuotes(before + 1), `Try again asked nothing (${api.quotes.length})`);
      const total = await waitForFeeLine(page, 'Total');
      assert.equal(total, pricedTotal, 'the total came back as it was');
      const shown = await alertTexts(page);
      assert.ok(!shown.includes(QUOTE_REFUSED), `the refused-quote text is still on the page: ${shown.join(' / ') || '(no alert)'}`);
      assert.equal(await retryButton(page).count(), 0, 'the Try again button is still on the page');
      await shot(page, '05-try-again');
    });

    await step('a 409 on the session asks once more and leaves its message on the page', async () => {
      const before = api.quotes.length;
      api.refuseNextSession();
      await payButton(page).click();
      assert.ok(await api.waitForSessions(1), `the Stripe session was never asked (${api.sessions.length})`);
      await expectAlert(page, SESSION_REFUSED, 'the page after the refused session');
      assert.ok(await api.waitForQuotes(before + 1), `the refusal asked for no new quote (${api.quotes.length})`);
      // This refusal is not the pause, so the quote on the page stays while the new
      // one is on its way.
      const total = await waitForFeeLine(page, 'Total');
      assert.equal(total, pricedTotal, 'the total went with the refusal');
      const after = api.quotes.length;
      await sleep(2000);
      assert.equal(api.quotes.length, after, 'two quiet seconds asked again');
      const shown = await alertTexts(page);
      assert.ok(shown.includes(SESSION_REFUSED), `the message left the page: ${shown.join(' / ') || '(no alert)'}`);
      assert.equal(await payButton(page).isDisabled(), false, 'the pay button cannot be pressed again');
      await shot(page, '06-price-changed');
    });

    await step('a refused card payment asks once more and never reaches Stripe', async () => {
      const before = api.quotes.length;
      await payButton(page).click();
      assert.ok(await api.waitForSessions(2), `the Stripe session was never asked (${api.sessions.length})`);
      await expectAlert(page, PKN_PAUSED, 'the page after the refusal');
      assert.ok(await api.waitForQuotes(before + 1), `the refusal asked for no new quote (${api.quotes.length})`);
      const total = await waitForFeeLine(page, 'Total');
      assert.equal(total, pricedTotal, 'the total is back');
      // The new quote offers no voucher while purchases are paused, so the box and its
      // discount line are gone and the card can still be pressed.
      assert.equal(await page.locator('label.checkout-pkn-voucher').count(), 0, 'the balance box is still on the page');
      assert.equal(await feeLine(page, 'PKN balance discount'), '', 'the discount line is still on the page');
      assert.equal(await payButton(page).isDisabled(), false, 'the pay button cannot be pressed');
      const after = api.quotes.length;
      await sleep(2000);
      assert.equal(api.quotes.length, after, 'two quiet seconds asked again');
      assert.equal(api.sessions.length, 2, 'the Stripe session was asked more than once');
      assert.ok(
        page.url().startsWith(`http://127.0.0.1:${vitePort}`),
        `the page left for ${page.url()}`,
      );
      assert.deepEqual(pageErrors, [], 'the page threw while it paid');
      await shot(page, '07-card-refused');
    });

    // Six minutes in the background and back to the foreground: one more request.
    // Playwright's clock stands in for the six minutes, and document.visibilityState —
    // read-only in the page — is shadowed here so the run can say when the tab went
    // away and came back.
    await step('back in the foreground after six minutes asks once', async () => {
      const before = api.quotes.length;
      await page.clock.install(await page.evaluate(() => Date.now()));
      await page.evaluate(() => {
        let state = 'visible';
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
        window.__e2eVisibility = (next) => {
          state = next;
          document.dispatchEvent(new Event('visibilitychange'));
        };
      });
      await page.evaluate(() => window.__e2eVisibility('hidden'));
      await page.clock.runFor(6 * 60 * 1000);
      await page.evaluate(() => window.__e2eVisibility('visible'));
      await page.clock.runFor(2000);
      assert.ok(await api.waitForQuotes(before + 1), `coming back asked nothing (${api.quotes.length})`);
      const after = api.quotes.length;
      await page.clock.runFor(5000);
      await sleep(1000);
      assert.equal(api.quotes.length, after, 'five quiet seconds asked again');
      assert.deepEqual(pageErrors, [], 'the page threw while it came back');
      await shot(page, '08-back-in-the-foreground');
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
