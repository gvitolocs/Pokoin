#!/usr/bin/env node
// End to end: one submission makes one listing, however often it is sent.
//
// What this drives in a real browser: the card desk's sell form, the Quick Sell dialog and
// the MyPokoin Collection desk each send POST /api/marketplace-listings carrying one
// submission key. When an answer never arrives, the next press of that listing carries the
// same key, and the server answers a key it knows: the same body again returns 200 with the
// listing the first send made, another body returns 409 naming that listing, and a 409 that
// names none means the listing was removed meanwhile. The page then says the card is already
// listed and offers to open that listing instead of making a second one. Every check reads
// what is visible on the page — the message line, the link under it, the editor that opens —
// and the journal of the API below says what the server was actually sent.
//
// Start it (this script starts Vite and its own throwaway API; nothing else has to run):
//   node scripts/listing-submission-e2e.mjs
//   E2E_SHOTS=/tmp/shots node scripts/listing-submission-e2e.mjs   # one picture per step
//
// Env: PLAYWRIGHT_CORE (playwright-core module directory, same default as the other
// scripts/*-e2e.mjs), E2E_CHROME (chromium executable; else /usr/bin/google-chrome when it
// exists, else Playwright's own), E2E_SHOTS=<dir> to save screenshots.
//
// Not part of CI: it needs an installed browser and this app's `solid` node_modules, and it
// boots a Vite dev server. The node test groups in scripts/js-test-groups.txt cover the same
// rules without a browser.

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

const SELLER = 'e2e-seller-0000000000001';
const CARD = { id: '220962', name: 'E2e Test Card' };
const OTHER = { id: '777001', name: 'E2e Decoy Card' };
const HELD = { id: '220963', name: 'E2e Held Card' };

// The sentences market/src/listing-submission.js writes, and the sell form's own invalid-ask
// line: a step passes when the page shows exactly these.
const REUSED = 'This card is already listed. Open that listing to change its price. Press the button again only if you want to list another copy.';
const GONE = 'You listed this card a moment ago, but that listing is gone. Press the button again to list it once more.';
const BOARD_LINE = `${REUSED} You find it under MyPokoin.`;
const BAD_ASK = 'Enter a valid price and quantity.';
const KEY_SHAPE = /^[A-Za-z0-9_-]{8,80}$/;

// Amounts whose PKN round trip is an integer in EUR and USD alike, so the desk field, the
// book row and the row editor can be compared by their digits.
const PRICE_A = '13.21';
const PRICE_B = '13.26';
const PRICE_C = '13.31';
const PRICE_QS = '14';
const PRICE_QS2 = '16';
const PRICE_HELD = '15';
const PRICE_HELD2 = '17';

const { chromium } = createRequire(import.meta.url)(PLAYWRIGHT);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const flatten = (value) => String(value || '').replace(/\s+/g, ' ').trim();
const digits = (value) => flatten(value).replace(/[^0-9.]/g, '');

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

const HOLDING = {
  id: 'HELD-1',
  cardId: HELD.id,
  cardName: HELD.name,
  name: HELD.name,
  setName: 'E2e Set',
  collectorNumber: '9/9',
  condition: 'NM',
  language: 'EN',
  quantity: 1,
};

/** A row of the seller's book that this run did not make: the editor must not land here. */
const SEED_ROW = {
  id: 'LSEED',
  cardId: OTHER.id,
  cardName: OTHER.name,
  name: OTHER.name,
  setName: 'E2e Set',
  collectorNumber: '7/7',
  condition: 'NM',
  language: 'EN',
  pricePkn: 999,
  quantityAvailable: 1,
  status: 'active',
  sellerUid: SELLER,
  source: 'pokoin_user_listing',
  createdAt: '2026-12-12T08:00:00Z',
  canonicalPath: `/marketplace/en/cards/${OTHER.id}`,
};

let listingSeq = 0;

/** A listing row, in the shape the Rust API writes its book rows. */
function listingRow(id, sent) {
  return {
    id,
    cardId: String(sent.cardId || ''),
    cardName: sent.cardName || '',
    name: sent.cardName || '',
    setName: sent.setName || '',
    collectorNumber: sent.collectorNumber || '',
    condition: sent.condition || 'NM',
    language: sent.language || 'EN',
    pricePkn: Number(sent.pricePkn) || 0,
    quantityAvailable: Number(sent.quantityAvailable) || 1,
    status: 'active',
    sellerUid: SELLER,
    source: sent.source || 'pokoin_user_listing',
    sourceListingId: sent.sourceListingId || '',
    createdAt: `2026-12-12T09:${id.slice(1).padStart(2, '0')}:00Z`,
    location: sent.location || '',
    canonicalPath: `/marketplace/en/cards/${sent.cardId || ''}`,
  };
}

function cardPage(id) {
  const name = id === HELD.id ? HELD.name : id === OTHER.id ? OTHER.name : CARD.name;
  return {
    cardId: id,
    card: { id, name, set: 'E2e Set', set_name: 'E2e Set', illustrator: 'E2e' },
    neighbors: { prev: [], next: [] },
    listings: [],
    total: 0,
    rarities: [],
    versions: [],
    printings: [],
  };
}

/** The body as one comparable text: the submission key takes no part in it and the
 * order of the fields does not matter, as on the server. */
function bodyShape(sent) {
  const rest = { ...sent };
  delete rest.submissionKey;
  const stable = (value) => {
    if (Array.isArray(value)) return `[${value.map(stable).join(',')}]`;
    if (value && typeof value === 'object') {
      return `{${Object.keys(value).sort().map((name) => `${JSON.stringify(name)}:${stable(value[name])}`).join(',')}}`;
    }
    return JSON.stringify(value === undefined ? null : value);
  };
  return stable(rest);
}

function createApi() {
  const listings = new Map();
  /** key → the listing that key made, the body it came with, and its answer. */
  const made = new Map();
  const gone = new Set();
  const posts = [];
  const hits = new Map();
  const others = new Set();
  let dropNext = false;

  const bookRows = () => [SEED_ROW, ...listings.values()];

  /** What the server hands back for a listing it made: the listing's own fields at the
   * top level, with the CardTrader answer and the targets beside them. */
  function answerFor(id, sent) {
    const targets = {
      pokoin: sent?.targets?.pokoin !== false,
      cardtrader: sent?.targets?.cardtrader === true,
    };
    return {
      ...listings.get(id),
      cardtrader: targets.cardtrader ? { ok: true, pending: true } : { ok: true, skipped: true, reason: 'not_requested' },
      targets,
    };
  }

  /** The server's half of the contract: one listing per key. A send on a known key is
   * that listing again when its body did not move, and a 409 naming it when it did. */
  function postListing(raw, res, send) {
    let sent = {};
    try {
      sent = JSON.parse(raw || '{}');
    } catch (_) {
      return send(400, { error: 'The listing body is not JSON.' });
    }
    const key = String(sent.submissionKey || '');
    const post = { key, body: sent, code: '' };
    posts.push(post);
    const reply = (code, obj) => { post.code = code; return send(code, obj); };
    if (key && !KEY_SHAPE.test(key)) return reply(400, { code: 'submission_key_invalid', error: 'Bad submission key.' });
    const known = key ? made.get(key) : null;
    if (known && known.shape === bodyShape(sent)) {
      // The listing this key made, asked for again: gone means the send can name nothing.
      if (!listings.has(known.id) || gone.has(known.id)) return reply(409, { code: 'submission_listing_gone', error: 'That listing is gone.' });
      return reply(200, known.answer);
    }
    // Another body on a used key: the key stands for the listing it made, whatever
    // became of it, and nothing new is written.
    if (known) return reply(409, { code: 'submission_key_reused', listingId: known.id, error: 'This card is already listed.' });
    const id = `L${++listingSeq}`;
    listings.set(id, listingRow(id, sent));
    const answer = answerFor(id, sent);
    if (key) made.set(key, { id, shape: bodyShape(sent), answer });
    if (dropNext) {
      // The listing stands and the answer never arrives, as before a lost connection.
      dropNext = false;
      post.code = 'dropped';
      return res.destroy();
    }
    return reply(200, answer);
  }

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const route = url.pathname;
    const q = url.searchParams;
    hits.set(route, (hits.get(route) || 0) + 1);
    const chunks = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('error', () => res.destroy());
    req.on('end', () => {
      const send = (code, obj) => {
        if (res.writableEnded) return;
        res.writeHead(code, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(obj));
      };
      if (route === '/api/marketplace-listings') {
        if (req.method === 'POST') return postListing(Buffer.concat(chunks).toString('utf8'), res, send);
        if (q.get('stamp')) return send(200, { stamp: '' });
        if (q.get('action') === 'box-slots') return send(200, { boxes: [] });
        if (q.get('sellerUid')) return send(200, { listings: bookRows(), total: bookRows().length });
        return send(200, { listings: [], total: 0 });
      }
      if (route === '/api/marketplace-card-page') return send(200, cardPage(q.get('cardId') || ''));
      if (route === '/api/marketplace-collection') return send(200, { items: [HOLDING] });
      if (route === '/api/marketplace-seller-settings') return send(200, { shipFromCountry: 'US', acceptsPkn: true });
      if (route === '/api/marketplace-buy-orders') return send(200, { book: [] });
      // Anything else the pages ask gets an empty answer; its name is kept for a failing step.
      if (route.startsWith('/api/')) others.add(`${req.method} ${route}`);
      return send(200, {});
    });
  });

  return {
    server,
    posts,
    others,
    created: () => [...listings.values()],
    idForKey: (key) => made.get(key)?.id || '',
    armDrop: () => { dropNext = true; },
    remove: (id) => { listings.delete(id); gone.add(id); },
    listen: (port) => new Promise((resolve) => server.listen(port, '127.0.0.1', resolve)),
    routeHits: (route) => hits.get(route) || 0,
    /** Waits for one request of *this* page load: a reload asks again, a count alone would not. */
    async waitForRouteHit(route, from, timeoutMs = 8000) {
      const until = Date.now() + timeoutMs;
      while (Date.now() < until) {
        if ((hits.get(route) || 0) > from) return true;
        await sleep(100);
      }
      return false;
    },
  };
}

// ---------------------------------------------------------------- the pages' own selectors

const DESK = 'section.sell-form:not(.is-collapsed):not(.is-drawer)';
const DESK_PRICE = `${DESK} label.sell-field.price input`;
const DESK_LIST = `${DESK} .inventory-targets button.list-btn`;
const DESK_ERROR = `${DESK} p.sell-msg.error`;
const DESK_OK = `${DESK} p.sell-msg.ok`;
const DESK_LINK = `${DESK} p.sell-msg:not(.error):not(.ok) a`;
const QS = '.qs-pop';
const QS_PRICE = `${QS} label.qs-field input`;
const QS_LIST = `${QS} .sell-now-actions button.btn:not(.ghost)`;
const QS_ERROR = `${QS} p.sell-msg.error`;
const QS_LINK = `${QS} p.qs-help a`;
const QS_OK = `${QS} p.sell-msg.ok`;
const COLL_TILE = '[data-testid="collection-physical"] .collection-tile';
const COLL_ERROR = '[data-testid="collection-error"] .desk-alert';
const SHIP_GATE = '.modal-backdrop[aria-label="Ship from country"]';

async function textOf(page, selector) {
  return flatten(await page.locator(selector).first().textContent().catch(() => ''));
}

/** The first message line the sell surface shows, either kind, or '' when none came. */
async function waitForLine(page, selector, timeoutMs = 12_000) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    const text = await textOf(page, selector);
    if (text) return text;
    await sleep(150);
  }
  return '';
}

/** Waits for the page to show one exact line; throws with what it shows instead. */
async function expectLine(page, selector, line, what) {
  const until = Date.now() + 12_000;
  let seen = '';
  while (Date.now() < until) {
    seen = await textOf(page, selector);
    if (seen === line) return;
    await sleep(150);
  }
  throw new Error(`${what}: expected "${line}", the page shows "${seen || '(no line)'}"`);
}

async function dismissCookies(page) {
  const button = page.locator('.cookie-banner button.cookie-essential');
  if (await button.count()) await button.click({ timeout: 3000 }).catch(() => {});
}

const SETTINGS = '/api/marketplace-seller-settings';

/** A reload asks the seller settings again, and the ship-from country must be known
 * before a press, or the gate opens instead of listing. */
async function openPage(page, api, url) {
  const seen = api.routeHits(SETTINGS);
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await dismissCookies(page);
  await api.waitForRouteHit(SETTINGS, seen);
}

async function openDesk(page, api, vitePort, cardId) {
  await openPage(page, api, `http://127.0.0.1:${vitePort}/marketplace/en/cards/${cardId}`);
  await page.waitForSelector('section.sell-form.is-collapsed', { timeout: 20_000 });
}

/** Open the desk's "List yours" form. */
async function openSellForm(page) {
  await page.locator('section.sell-form.is-collapsed button.sell-open:not(.sell-now)').click();
  await page.waitForSelector(DESK, { timeout: 10_000 });
  await sleep(250);
  assert.equal(await page.locator(SHIP_GATE).count(), 0, 'the ship-from gate is in the way');
}

async function askAt(page, selector, value) {
  const field = page.locator(selector).first();
  await field.click();
  await field.fill(value);
}

// ---------------------------------------------------------------- run

async function main() {
  const apiPort = await freePort();
  const vitePort = await freePort();
  const api = createApi();
  await api.listen(apiPort);
  journal = () => [
    '--- api journal ---',
    `POSTs: ${JSON.stringify(api.posts.map((p) => ({
      key: p.key,
      cardId: p.body.cardId,
      pricePkn: p.body.pricePkn,
      qty: p.body.quantityAvailable,
      source: p.body.source,
      answer: p.code,
    })))}`,
    `listings made: ${JSON.stringify(api.created().map((row) => ({
      id: row.id,
      cardId: row.cardId,
      pricePkn: row.pricePkn,
      source: row.source,
    })))}`,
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
  await waitHttp(`http://127.0.0.1:${vitePort}/marketplace`, VITE_BOOT_MS);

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

  // Signed in the way the Chrome side panel signs the desk in (solid/src/stores/auth.js).
  await context.addInitScript((uid) => {
    window.addEventListener('message', (event) => {
      if (event.data && event.data.type === 'POKOIN_EXTENSION_DESK_SESSION_REQUEST') {
        window.postMessage({
          type: 'POKOIN_EXTENSION_DESK_SESSION',
          source: 'pokemon-card-extension',
          token: `seller:${uid}`,
          uid,
          expiresAt: Date.now() + 3600_000,
        }, window.location.origin);
      }
    });
  }, SELLER);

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

  try {
    let firstKey = '';
    let firstListing = '';

    await step('a lost answer to the desk form is settled by the next press, not a second listing', async () => {
      await openDesk(page, api, vitePort, CARD.id);
      await openSellForm(page);
      api.armDrop();
      await askAt(page, DESK_PRICE, PRICE_A);
      await page.locator(DESK_LIST).click();
      const firstLine = await waitForLine(page, DESK_ERROR);
      assert.ok(firstLine, `the dropped send left no line on the form (${api.posts.length} posts)`);
      assert.equal(api.posts.length, 1, 'one request went out');
      firstKey = api.posts[0].key;
      assert.match(firstKey, KEY_SHAPE, 'the request carries a submission key');
      assert.match(String(api.posts[0].body.cardId), new RegExp(CARD.id), 'the request is about this card');
      firstListing = api.idForKey(firstKey);
      assert.ok(firstListing, 'the listing the dropped answer made is on the server');
      assert.equal(api.created().length, 1, 'one listing so far');
      assert.ok(!firstLine.includes(REUSED), 'the first press cannot be told its key was used');

      // Another price on the same listing: a lost answer spends nothing, so the key rides
      // along and the server settles it.
      await askAt(page, DESK_PRICE, PRICE_B);
      await page.locator(DESK_LIST).click();
      await expectLine(page, DESK_ERROR, REUSED, 'the desk after the second press');
      assert.equal(api.posts.length, 2);
      assert.equal(api.posts[1].key, firstKey, 'both requests carried the same submission key');
      assert.notEqual(api.posts[1].body.pricePkn, api.posts[0].body.pricePkn, 'the body did move');
      assert.equal(api.created().length, 1, 'the second request made no listing');
      assert.equal(await page.locator(DESK_LINK).count(), 1, 'the link stands under that line');
      assert.equal(await page.locator(DESK_LINK).getAttribute('href'), `/mypokoin?listing=${firstListing}`);
      assert.equal(await textOf(page, DESK_OK), '', 'nothing was listed');
      await shot(page, '01-desk-key-settled');
    });

    await step('another message spends the link of the listing that exists', async () => {
      assert.equal(await page.locator(DESK_LINK).count(), 1, 'the link stood before this step');
      await askAt(page, DESK_PRICE, 'abc');
      await page.locator(DESK_LIST).click();
      await expectLine(page, DESK_ERROR, BAD_ASK, 'the desk with an invalid ask');
      assert.equal(await page.locator(DESK_LINK).count(), 0, 'no link next to another message');
      assert.equal(api.posts.length, 2, 'an invalid ask sends nothing');
      await shot(page, '02-desk-link-spent');
    });

    await step('pressing again after the key was settled lists another copy under a new key', async () => {
      await askAt(page, DESK_PRICE, PRICE_B);
      await page.locator(DESK_LIST).click();
      assert.equal(await waitForLine(page, DESK_OK), 'Listing created.', 'the desk shows its success line');
      assert.equal(api.posts.length, 3);
      const secondKey = api.posts[2].key;
      assert.match(secondKey, KEY_SHAPE);
      assert.notEqual(secondKey, firstKey, 'a settled key is never sent again');
      assert.equal(api.created().length, 2, 'a second listing, this one asked for');
      assert.equal(await textOf(page, DESK_ERROR), '', 'no error line left');
      assert.equal(await page.locator(DESK_LINK).count(), 0, 'no link next to a success');
      await shot(page, '03-desk-second-copy');
    });

    await step('a lost answer, then the same press again, is one listing told as created', async () => {
      await openDesk(page, api, vitePort, CARD.id);
      await openSellForm(page);
      const postsBefore = api.posts.length;
      const listingsBefore = api.created().length;
      api.armDrop();
      await askAt(page, DESK_PRICE, PRICE_C);
      await page.locator(DESK_LIST).click();
      const droppedLine = await waitForLine(page, DESK_ERROR);
      assert.ok(droppedLine, `the dropped send left no line on the form (${api.posts.length} posts)`);
      assert.equal(api.posts.length, postsBefore + 1, 'one request went out');
      const key = api.posts.at(-1).key;
      const listingId = api.idForKey(key);
      assert.ok(listingId, 'the dropped answer made one listing');
      assert.equal(api.created().length, listingsBefore + 1);

      // Nothing moved between the two presses, so this is the same submission: the server
      // answers it with the listing the first send made, and the form says it listed.
      await page.locator(DESK_LIST).click();
      assert.equal(await waitForLine(page, DESK_OK), 'Listing created.', 'the desk shows its success line');
      assert.equal(api.posts.length, postsBefore + 2);
      assert.equal(api.posts.at(-1).key, key, 'both requests carried the same submission key');
      assert.equal(bodyShape(api.posts.at(-1).body), bodyShape(api.posts.at(-2).body), 'the body did not move');
      assert.equal(api.posts.at(-1).code, 200, 'the server returned the listing it made');
      assert.equal(api.idForKey(key), listingId, 'that key stands for one listing');
      assert.equal(api.created().length, listingsBefore + 1, 'the second press made no listing');
      assert.equal(await textOf(page, DESK_ERROR), '', 'no error line left');
      assert.equal(await page.locator(DESK_LINK).count(), 0, 'nothing to open, the listing was made');
      await shot(page, '04-desk-same-body-listed');
    });

    await step('the link opens exactly that listing in the row editor', async () => {
      await openDesk(page, api, vitePort, CARD.id);
      await openSellForm(page);
      api.armDrop();
      await askAt(page, DESK_PRICE, PRICE_C);
      await page.locator(DESK_LIST).click();
      await waitForLine(page, DESK_ERROR);
      const key = api.posts.at(-1).key;
      const storedPkn = api.posts.at(-1).body.pricePkn;
      const listingId = api.idForKey(key);
      assert.ok(listingId && listingId !== firstListing, 'this press listed a listing of its own');
      // A different price on the same key: the server refuses it, and the listing it names
      // is the one the first send made, with the price that send wrote.
      await askAt(page, DESK_PRICE, PRICE_A);
      await page.locator(DESK_LIST).click();
      await expectLine(page, DESK_ERROR, REUSED, 'the desk before its link is followed');
      assert.equal(api.posts.at(-1).key, key, 'the second press carried the same submission key');
      assert.notEqual(api.posts.at(-1).body.pricePkn, storedPkn, 'the body did move, so the key was refused');
      await shot(page, '05-desk-link-ready');
      await page.locator(DESK_LINK).click();

      await page.waitForFunction((id) => window.location.pathname === '/mypokoin'
        && new URLSearchParams(window.location.search).get('listing') === id, listingId, { timeout: 20_000 });
      await page.waitForSelector('.listing-drawer[role="dialog"]', { timeout: 20_000 });
      assert.equal(await textOf(page, '#listing-drawer-title'), CARD.name, 'the editor is on the card of that listing');
      assert.equal(digits(await page.locator('.listing-drawer label.sell-field.price input').inputValue()), digits(PRICE_C),
        `the editor holds the price of the first press (${storedPkn}), not the one that was refused`);
      await page.waitForSelector(`.inv-tile[data-listing-id="${listingId}"]`, { timeout: 20_000 });
      assert.equal(digits(await textOf(page, `.inv-tile[data-listing-id="${listingId}"] .inv-price`)), digits(PRICE_C),
        'the board row beside it is the same listing');
      const drawer = flatten(await page.locator('.listing-drawer').textContent().catch(() => ''));
      assert.ok(!drawer.includes(OTHER.name), 'not another listing of the seller');
      assert.equal(await page.locator('.listing-drawer').count(), 1, 'one editor open');
      await shot(page, '06-desk-opened-listing');
    });

    await step('a listing that was removed is named as gone, with no link to open', async () => {
      await openDesk(page, api, vitePort, CARD.id);
      await openSellForm(page);
      api.armDrop();
      await askAt(page, DESK_PRICE, PRICE_B);
      await page.locator(DESK_LIST).click();
      await waitForLine(page, DESK_ERROR);
      const key = api.posts.at(-1).key;
      api.remove(api.idForKey(key));
      await page.locator(DESK_LIST).click();
      await expectLine(page, DESK_ERROR, GONE, 'the desk on a gone listing');
      assert.equal(api.posts.at(-1).key, key, 'the same key went out again');
      assert.equal(bodyShape(api.posts.at(-1).body), bodyShape(api.posts.at(-2).body), 'nothing changed between the two sends');
      assert.equal(await page.locator(DESK_LINK).count(), 0, 'a gone listing has nothing to open');
      await shot(page, '07-desk-listing-gone');
    });

    await step('Quick Sell at its own price above the offer keeps one listing per key', async () => {
      await openDesk(page, api, vitePort, CARD.id);
      const before = api.created().length;
      await page.locator('section.sell-form.is-collapsed button.sell-open.sell-now').click();
      await page.waitForSelector(QS, { timeout: 10_000 });
      await askAt(page, QS_PRICE, PRICE_QS);
      api.armDrop();
      await page.locator(QS_LIST).click();
      const firstLine = await waitForLine(page, QS_ERROR);
      assert.ok(firstLine, 'the dropped send left a line in the dialog');
      const key = api.posts.at(-1).key;
      assert.match(key, KEY_SHAPE);
      assert.equal(api.created().length, before + 1, 'the dropped answer made one listing');
      // A higher ask on the same key: the server refuses the send and names the listing.
      await askAt(page, QS_PRICE, PRICE_QS2);
      await page.locator(QS_LIST).click();
      await expectLine(page, QS_ERROR, REUSED, 'Quick Sell after the second press');
      assert.equal(api.posts.at(-1).key, key, 'the second press carried the same key');
      assert.notEqual(api.posts.at(-1).body.pricePkn, api.posts.at(-2).body.pricePkn, 'the ask did move');
      assert.equal(api.created().length, before + 1, 'still one listing from this dialog');
      assert.equal(await page.locator(QS_LINK).count(), 1, 'the dialog offers to open that listing');
      assert.equal(await page.locator(QS_LINK).getAttribute('href'), `/mypokoin?listing=${api.idForKey(key)}`);
      assert.equal(await textOf(page, QS_OK), '');
      await shot(page, '08-quick-sell-key-settled');
    });

    await step('the collection desk names the listing under MyPokoin', async () => {
      await openPage(page, api, `http://127.0.0.1:${vitePort}/mypokoin/collection`);
      await page.waitForSelector(`${COLL_TILE} button.collection-move`, { timeout: 20_000 });
      const button = page.locator(`${COLL_TILE} button.collection-move`);
      await askAt(page, `${COLL_TILE} label.collection-ask input`, PRICE_HELD);
      const before = api.created().length;
      api.armDrop();
      await button.click();
      const firstLine = await waitForLine(page, COLL_ERROR);
      assert.ok(firstLine, 'the dropped send left a line on the board');
      const key = api.posts.at(-1).key;
      assert.match(key, KEY_SHAPE);
      assert.equal(api.posts.at(-1).body.source, 'pokoin_collection');
      assert.equal(api.created().length, before + 1, 'the dropped answer made one listing');
      // A higher ask on the same row: the server refuses the send and names the listing.
      await askAt(page, `${COLL_TILE} label.collection-ask input`, PRICE_HELD2);
      await button.click();
      await expectLine(page, COLL_ERROR, BOARD_LINE, 'the collection board after the second press');
      assert.equal(api.posts.at(-1).key, key, 'that row pressed again with its own key');
      assert.notEqual(api.posts.at(-1).body.pricePkn, api.posts.at(-2).body.pricePkn, 'the ask did move');
      assert.equal(api.created().length, before + 1, 'no second listing from that row');
      assert.ok((await textOf(page, COLL_ERROR)).endsWith('You find it under MyPokoin.'), 'the board names where the listing is');
      assert.equal(await page.locator('[data-testid="collection-error"] a').count(), 0, 'this board shows no link');
      await shot(page, '09-collection-mypokoin-line');
    });

    await step('nothing in the run broke in the browser', async () => {
      assert.deepEqual(pageErrors, [], 'an uncaught error reached the page');
      await shot(page, '10-run-end');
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
