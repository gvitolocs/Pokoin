import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

import {
  BURST_LIMIT,
  JOURNEY_EVENTS,
  SESSION_SLOT,
  VISITOR_SLOT,
  dropJourneyIds,
  journeyRoute,
  journeyRoutePaths,
  resetJourney,
  routePath,
  searchJourney,
  setJourneyRoutes,
  trackJourney,
  trackPageView,
  visitorIdAllowed,
  visitorKeys,
} from './ux-journey.js';
import { COOKIE_CONSENT_ALL, COOKIE_CONSENT_ESSENTIAL, COOKIE_CONSENT_KEY } from './cookie-consent.js';

function memoryStore(initial = {}) {
  const data = { ...initial };
  return {
    getItem: (key) => (Object.hasOwn(data, key) ? data[key] : null),
    setItem: (key, value) => { data[key] = String(value); },
    removeItem: (key) => { delete data[key]; },
    dump: () => ({ ...data }),
  };
}

/** The banner answered "Accept all": the only answer that lets an id exist. */
const acceptedConsent = () => memoryStore({ [COOKIE_CONSENT_KEY]: COOKIE_CONSENT_ALL });

const HEX32 = /^[0-9a-f]{32}$/;

/** The next page_view is measured from here, not from the previous test. */
function fresh() {
  resetJourney();
}

async function settle() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

function captureFetch(t) {
  const original = globalThis.fetch;
  const sent = [];
  globalThis.fetch = (url, init) => {
    sent.push({ url, init, body: JSON.parse(init.body) });
    return Promise.resolve({ ok: true });
  };
  t.after(() => { globalThis.fetch = original; });
  return sent;
}

/** A tab nobody else is in: fresh storage for this test, restored after it. */
function isolatedStorage(t) {
  const stores = { sessionStorage: globalThis.sessionStorage, localStorage: globalThis.localStorage };
  globalThis.sessionStorage = memoryStore();
  globalThis.localStorage = memoryStore();
  t.after(() => {
    globalThis.sessionStorage = stores.sessionStorage;
    globalThis.localStorage = stores.localStorage;
  });
}

/** A stand-in for solid/src/router.js: the patterns every step is measured on. */
const ROUTES = [
  { path: '/marketplace' },
  { path: '/marketplace/search' },
  { path: '/marketplace/eras/:eraId?' },
  { path: '/marketplace/:lang/cards/:cardId/:slug?' },
  { path: '/marketplace/:lang/artists/:artistSlug?' },
  { path: '/marketplace/:lang/users/:username' },
  { path: '/messages/:username' },
  { path: '/join/:code' },
  { path: '/mypokoin/location/:location' },
  { path: '/product/:kind' },
  { path: '/auth' },
  { path: '/cart' },
  { path: '/step/:step' },
  { path: '*404' },
];
setJourneyRoutes(ROUTES);

test('the two keys are minted once, kept, and never the same value', () => {
  const session = memoryStore();
  const local = memoryStore();
  const consent = acceptedConsent();
  const first = visitorKeys({ session, local, nav: {}, consent });
  assert.match(first.sessionId, HEX32);
  assert.match(first.visitorId, HEX32);
  assert.notEqual(first.sessionId, first.visitorId);
  assert.deepEqual(visitorKeys({ session, local, nav: {}, consent }), first);
  assert.equal(session.dump()[SESSION_SLOT], first.sessionId);
  assert.equal(local.dump()[VISITOR_SLOT], first.visitorId);
});

test('a new tab session keeps the visitor and gets a new session', () => {
  const local = memoryStore();
  const consent = acceptedConsent();
  const before = visitorKeys({ session: memoryStore(), local, nav: {}, consent });
  const after = visitorKeys({ session: memoryStore(), local, nav: {}, consent });
  assert.equal(after.visitorId, before.visitorId);
  assert.notEqual(after.sessionId, before.sessionId);
});

test('tracking is off when the browser or the build says so', () => {
  assert.equal(visitorIdAllowed({ nav: { globalPrivacyControl: true }, env: {} }), false);
  assert.equal(visitorIdAllowed({ nav: { doNotTrack: '1' }, env: {} }), false);
  assert.equal(visitorIdAllowed({ nav: {}, env: { VITE_UX_VISITOR_KEY: 'off' } }), false);
  assert.equal(visitorIdAllowed({ nav: { globalPrivacyControl: false, doNotTrack: '0' }, env: {} }), true);
  assert.equal(visitorIdAllowed({ nav: {}, env: { VITE_UX_VISITOR_KEY: 'on' } }), true);

  for (const nav of [{ globalPrivacyControl: true }, { doNotTrack: '1' }]) {
    const local = memoryStore({ [VISITOR_SLOT]: 'left-over-from-an-old-build' });
    const { sessionId, visitorId } = visitorKeys({ session: memoryStore(), local, nav, env: {}, consent: acceptedConsent() });
    assert.equal(visitorId, null, JSON.stringify(nav));
    assert.match(sessionId, HEX32);
    // Nothing new is written for a visitor who opted out.
    assert.deepEqual(Object.keys(local.dump()), [VISITOR_SLOT]);
  }
});

/**
 * A persistent analytics identifier is a cookie, and the banner's "Essential
 * only" is a refusal of it, so both ids exist only under full consent — and the
 * answer is re-read at every step rather than cached.
 */
test('a visitor who has not answered the banner has no id at all', () => {
  const session = memoryStore();
  const local = memoryStore();
  const keys = visitorKeys({ session, local, nav: {}, env: {}, consent: memoryStore(), cookie: '' });
  assert.deepEqual(keys, { sessionId: null, visitorId: null });
  // Nothing is created and nothing is stored: there is no key to withdraw later.
  assert.deepEqual(session.dump(), {});
  assert.deepEqual(local.dump(), {});
});

test('essential-only is an answer but not consent, and has no id either', () => {
  const session = memoryStore();
  const local = memoryStore();
  const consent = memoryStore({ [COOKIE_CONSENT_KEY]: COOKIE_CONSENT_ESSENTIAL });
  const keys = visitorKeys({ session, local, nav: {}, env: {}, consent, cookie: '' });
  assert.deepEqual(keys, { sessionId: null, visitorId: null });
  assert.deepEqual(session.dump(), {});
  assert.deepEqual(local.dump(), {});
  assert.deepEqual(Object.keys(consent.dump()), [COOKIE_CONSENT_KEY], 'the answer is not a journey key');
});

test('unreadable consent is no consent, and an id left behind is still dropped', () => {
  const broken = {
    getItem() { throw new Error('credentialless'); },
    setItem() { throw new Error('credentialless'); },
    removeItem() { throw new Error('credentialless'); },
  };
  assert.deepEqual(
    visitorKeys({ session: broken, local: broken, nav: {}, env: {}, consent: broken }),
    { sessionId: null, visitorId: null },
    'a store that throws is not a reason to key anybody',
  );

  const local = memoryStore({ [VISITOR_SLOT]: 'accepted-on-an-earlier-visit' });
  const session = memoryStore({ [SESSION_SLOT]: 'accepted-on-an-earlier-visit' });
  assert.deepEqual(visitorKeys({ session, local, nav: {}, env: {}, consent: broken }), { sessionId: null, visitorId: null });
  assert.deepEqual(local.dump(), {});
  assert.deepEqual(session.dump(), {});
});

test('accepting all mints both ids and keeps them across calls', () => {
  const session = memoryStore();
  const local = memoryStore();
  const first = visitorKeys({ session, local, nav: {}, env: {}, consent: acceptedConsent() });
  assert.match(first.sessionId, HEX32);
  assert.match(first.visitorId, HEX32);
  assert.deepEqual(visitorKeys({ session, local, nav: {}, env: {}, consent: acceptedConsent() }), first);
  assert.equal(session.dump()[SESSION_SLOT], first.sessionId);
  assert.equal(local.dump()[VISITOR_SLOT], first.visitorId);
});

test('accepting all still does not outvote the privacy switches', () => {
  const { sessionId, visitorId } = visitorKeys({
    session: memoryStore(),
    local: memoryStore(),
    nav: { globalPrivacyControl: true },
    env: {},
    consent: acceptedConsent(),
  });
  assert.equal(visitorId, null, 'the visitor id is still refused');
  assert.match(sessionId, HEX32);
});

test('withdrawing consent deletes the ids it once allowed', () => {
  const session = memoryStore();
  const local = memoryStore();
  const consent = acceptedConsent();
  const keyed = visitorKeys({ session, local, nav: {}, env: {}, consent });
  assert.match(keyed.sessionId, HEX32);
  assert.match(keyed.visitorId, HEX32);

  // The same tab changes its mind: the next step has no ids and the minted pair
  // is gone from its stores, not merely unsent.
  consent.setItem(COOKIE_CONSENT_KEY, COOKIE_CONSENT_ESSENTIAL);
  assert.deepEqual(visitorKeys({ session, local, nav: {}, env: {}, consent }), { sessionId: null, visitorId: null });
  assert.deepEqual(session.dump(), {});
  assert.deepEqual(local.dump(), {});
});

test('a step without consent is still sent, with both keys null', async (t) => {
  const sent = captureFetch(t);
  isolatedStorage(t);
  fresh();
  // handlers/ux_events.rs stores a step whose ids are NULL (the columns are
  // nullable and `parse_ux_event` drops an absent key), so the anonymous count
  // of the journey is kept and only the keys are lost.
  assert.equal(trackJourney('cart_add', {}, { path: '/cart' }), true);
  await settle();
  assert.equal(sent.length, 1);
  assert.equal(sent[0].body.sessionId, null);
  assert.equal(sent[0].body.visitorId, null);
  assert.equal(sent[0].body.eventType, 'cart_add');
});

test('the essential-only button clears the stored ids on the click', () => {
  const banner = fs.readFileSync(new URL('../../solid/src/components/CookieBanner.jsx', import.meta.url), 'utf8');
  assert.match(banner, /acceptCookieConsent\(undefined, COOKIE_CONSENT_ESSENTIAL\);[\s\S]{0,200}?dropJourneyIds\(\);/);

  const session = memoryStore({ [SESSION_SLOT]: 'accepted-earlier' });
  const local = memoryStore({ [VISITOR_SLOT]: 'accepted-earlier' });
  dropJourneyIds({ session, local });
  assert.deepEqual(session.dump(), {});
  assert.deepEqual(local.dump(), {});
});

test('a page_view is one event per route change', async (t) => {
  const sent = captureFetch(t);
  const session = globalThis.sessionStorage;
  globalThis.sessionStorage = memoryStore();
  t.after(() => { globalThis.sessionStorage = session; });
  fresh();

  assert.equal(trackPageView('/marketplace/it/cards/813624?lang=it'), true);
  assert.equal(trackPageView('/marketplace/it/cards/813624'), false, 'the same route is not a new view');
  assert.equal(trackPageView('/marketplace/it/cards/813624#/reviews'), false);
  await settle();
  assert.equal(sent.length, 1);

  assert.equal(trackPageView('/marketplace/search?q=pikachu'), true);
  assert.equal(trackPageView('/marketplace/search'), false, 'the query string was never a new route');
  await settle();
  assert.equal(sent.length, 2);
  assert.deepEqual(sent.map((event) => event.body.path), ['/marketplace/it/cards/:cardId', '/marketplace/search']);
  assert.deepEqual(sent.map((event) => event.body.eventType), ['page_view', 'page_view']);

  // Back to a route that was already seen is a new view of it.
  assert.equal(trackPageView('/marketplace/it/cards/813624'), true);
  await settle();
  assert.equal(sent.length, 3);
});

test('a step reports the route pattern, never a pathname that names someone', async (t) => {
  const sent = captureFetch(t);
  globalThis.sessionStorage = memoryStore();
  fresh();
  // The four routes the review named: a seller, a conversation, an invite, a
  // shelf. The person, code and label in them have no way into the payload.
  const people = [
    ['/marketplace/en/users/alice', '/marketplace/en/users/:username'],
    ['/messages/alice', '/messages/:username'],
    ['/join/CODE42', '/join/:code'],
    ['/mypokoin/location/Kitchen', '/mypokoin/location/:location'],
    // A slug, a card id and a deck id are data too.
    ['/marketplace/it/artists/tomokazu-komiya', '/marketplace/it/artists/:artistSlug'],
    ['/marketplace/it/cards/813624/mewtwo-ex', '/marketplace/it/cards/:cardId/:slug'],
    ['/product/graded', '/product/graded'],
    ['/marketplace/eras/platinum', '/marketplace/eras/platinum'],
    // A game prefix stays (it is a TCG, not a person) and the rest is a pattern.
    ['/one-piece/marketplace/en/users/yuki', '/one-piece/marketplace/en/users/:username'],
  ];
  for (const [url, pattern] of people) {
    assert.equal(journeyRoute(url), pattern, url);
    assert.equal(trackPageView(url), true, url);
    await settle();
  }
  const paths = sent.map((event) => event.body.path);
  assert.deepEqual(paths, people.map(([, pattern]) => pattern));
  const wire = JSON.stringify(sent.map((event) => event.body));
  for (const leak of ['alice', 'CODE42', 'Kitchen', 'yuki', 'mewtwo', '813624', 'tomokazu']) {
    assert.ok(!wire.includes(leak), `the wire carries ${leak}`);
  }

  // No pattern, no path: a URL the app has no route for says nothing about a route.
  fresh();
  assert.equal(journeyRoute('/random/thing/here'), '');
  assert.equal(journeyRoute('https://evil.test/marketplace'), '');
  assert.equal(trackPageView('/random/thing/here'), false);
  assert.equal(trackJourney('cart_add', {}, { path: '/random/thing/here' }), true);
  await settle();
  assert.equal(sent.at(-1).body.path, '', 'an unmatched route sends an empty path');
});

/**
 * The client and the server agree on one class for a filled parameter
 * (`clean_path` in handlers/ux_events.rs keeps `[a-z0-9_-]{1,40}`). A value inside
 * it survives; a value outside it becomes its placeholder, because sending
 * something the server would refuse loses the whole path, not one segment.
 */
test('a filled parameter is the class the server keeps', () => {
  // The reviewer's value: an underscore is a slug character, on both sides.
  assert.equal(journeyRoute('/marketplace/eras/weiss_schwarz'), '/marketplace/eras/weiss_schwarz');
  assert.equal(journeyRoute('/product/weiss_schwarz'), '/product/weiss_schwarz');
  // A game's URL slug is hyphenated and its id is not (market/src/game.js), so the
  // prefix arrives here as `weiss-schwarz` and the class covers both spellings.
  assert.equal(journeyRoute('/weiss-schwarz/product/graded'), '/weiss-schwarz/product/graded');
  // Outside the class: placeholder, not path, not NULL.
  assert.equal(journeyRoute('/product/Weiss_Schwarz'), '/product/:kind');
  assert.equal(journeyRoute('/product/wei ss'), '/product/:kind');
  assert.equal(journeyRoute('/product/dots.not.allowed'), '/product/:kind');
  assert.equal(journeyRoute(`/product/${'a'.repeat(41)}`), '/product/:kind');
  // Only the allowlisted parameters are ever filled; the rest stay `:name`.
  assert.equal(journeyRoute('/marketplace/it/cards/weiss_schwarz'), '/marketplace/it/cards/:cardId');
});

test('a route with no path is not a view', async (t) => {
  const sent = captureFetch(t);
  fresh();
  for (const path of ['', '   ', 'marketplace/cart', 'https://pokoin.com/marketplace', null]) {
    assert.equal(trackPageView(path), false, String(path));
  }
  await settle();
  assert.deepEqual(sent, []);
});

test('a route table is flattened deepest first, with the wildcard last', () => {
  const paths = journeyRoutePaths([
    { path: '/' },
    { path: '/marketplace', children: [{ path: ':lang', children: [{ path: 'users/:username' }] }] },
    { path: 'cart' },
    { path: '*404' },
  ]);
  assert.ok(paths.includes('/marketplace/:lang/users/:username'), JSON.stringify(paths));
  assert.ok(paths.includes('/marketplace/:lang'), JSON.stringify(paths));
  assert.ok(paths.includes('/cart'), JSON.stringify(paths));
  assert.equal(paths[0], '/marketplace/:lang/users/:username', 'the deepest pattern matches first');
  assert.ok(paths.at(-1).includes('*'), 'the wildcard only catches what no literal route did');
});

test('a list render with no query is not a search', async (t) => {
  const sent = captureFetch(t);
  fresh();
  for (const query of ['', '   ', '\n\t ', null, undefined, 7, {}]) {
    assert.equal(searchJourney(query, 24), false, JSON.stringify(query));
  }
  await settle();
  assert.deepEqual(sent, []);

  // The first real keystroke that returns nothing is a search, and says so.
  assert.equal(searchJourney('charizard x', 0, { tab: 'singles' }), true);
  await settle();
  assert.equal(sent.length, 1);
  assert.deepEqual(sent[0].body.metadata, {
    query: 'charizard x',
    resultCount: 0,
    zeroResults: true,
    tab: 'singles',
  });
});

test('a search query reaches the server at most 80 characters long', async (t) => {
  const sent = captureFetch(t);
  fresh();
  searchJourney(`pikachu ${'ralph'.repeat(40)}`, 1234);
  await settle();
  assert.equal(sent[0].body.metadata.query.length, 80);
  assert.equal(sent[0].body.metadata.zeroResults, false);
});

test('the payload of every journey step carries the keys and nothing else', async (t) => {
  const sent = captureFetch(t);
  const session = globalThis.sessionStorage;
  globalThis.sessionStorage = memoryStore();
  // This one measures the keys a step carries, so the browser starts from the
  // answer that allows them: the banner's "Accept all".
  const local = globalThis.localStorage;
  globalThis.localStorage = acceptedConsent();
  t.after(() => {
    globalThis.sessionStorage = session;
    globalThis.localStorage = local;
  });

  for (const eventType of JOURNEY_EVENTS) {
    fresh();
    assert.equal(
      trackJourney(eventType, { type: 'desk', query: 'charizard' }, { path: '/cart', cardId: 813624 }),
      true,
      eventType,
    );
    await settle();
    assert.equal(sent.length, JOURNEY_EVENTS.indexOf(eventType) + 1, eventType);
    const body = sent.at(-1).body;
    assert.deepEqual(Object.keys(body).sort(), ['cardId', 'eventType', 'metadata', 'path', 'sessionId', 'visitorId']);
    assert.equal(body.eventType, eventType);
    assert.equal(body.path, '/cart');
    assert.equal(body.cardId, 813624);
    assert.match(body.sessionId, HEX32);
    assert.match(body.visitorId, HEX32);
    assert.deepEqual(body.metadata, { type: 'desk', query: 'charizard' });
  }
});

test('no event field can name an account', async (t) => {
  const sent = captureFetch(t);
  fresh();
  trackJourney('signup_completed', {
    type: 'auth',
    uid: 'uid-9f3a7c21b4e0',
    email: 'collector@example.test',
    displayName: 'Giuseppe',
    sellerName: 'Nez Cards',
    message: "TypeError: x is not a function\n    at Auth (chrome://src/Auth.jsx:88:4)",
  }, { path: '/auth' });
  trackJourney('error_shown', { code: ' seller_no_pkn ', stack: 'at Desk (1:1)' }, { path: '/sell' });
  await settle();

  const wire = JSON.stringify(sent.map((event) => event.body));
  for (const leak of ['uid', 'email', 'collector@example.test', 'displayName', 'sellerName', 'TypeError', 'stack', 'chrome://']) {
    assert.ok(!wire.includes(leak), `the wire carries ${leak}`);
  }
  assert.deepEqual(sent[0].body.metadata, { type: 'auth' });
  assert.deepEqual(sent[1].body.metadata, { code: 'seller_no_pkn' });
  // signedIn is the API's answer to its own token check, never a client claim.
  assert.equal(Object.hasOwn(sent[0].body, 'signedIn'), false);
  assert.equal(Object.hasOwn(sent[0].body, 'uid'), false);
});

test('a step name the server does not know is dropped here first', async (t) => {
  const sent = captureFetch(t);
  fresh();
  for (const name of ['view', 'search', 'cartAdd', '', 'click', undefined, null, 7]) {
    assert.equal(trackJourney(name, {}, { path: '/x' }), false, String(name));
  }
  await settle();
  assert.deepEqual(sent, []);
});

test('a page that emits more than the burst limit stops, until the next route', async (t) => {
  const sent = captureFetch(t);
  globalThis.sessionStorage = memoryStore();
  fresh();
  const accepted = [];
  for (let step = 0; step < BURST_LIMIT + 8; step += 1) {
    accepted.push(trackJourney('cart_add', {}, { path: `/step/${step}` }));
  }
  await settle();
  assert.equal(accepted.filter(Boolean).length, BURST_LIMIT);
  assert.equal(sent.length, BURST_LIMIT);
  assert.deepEqual(sent.map((event) => event.body.path), Array(BURST_LIMIT).fill('/step/:step'));

  // The cap stops one page stuck in a loop; it must not silence the steps that
  // come after a navigation, nor the ones the reports count as journeys ending.
  assert.equal(trackJourney('checkout_started', {}, { path: '/cart' }), false, 'the cap still holds mid-page');
  assert.equal(trackJourney('checkout_completed', {}, { path: '/cart' }), true, 'a milestone is never capped');
  assert.equal(trackPageView('/auth'), true, 'a new route is a new allowance');
  await settle();
  assert.equal(sent.at(-1).body.eventType, 'page_view');
  assert.equal(sent.at(-2).body.eventType, 'checkout_completed');
  assert.equal(trackJourney('cart_add', {}, { path: '/cart' }), true, 'the allowance refilled');
  await settle();
  assert.equal(sent.length, BURST_LIMIT + 3);

  // A card hint is a number the API can bind; a blank or negative one is dropped.
  fresh();
  trackJourney('listing_started', {}, { path: '/sell', cardId: 0 });
  trackJourney('listing_started', {}, { path: '/sell', cardId: -3 });
  trackJourney('listing_started', {}, { path: '/sell', cardId: '813624' });
  trackJourney('listing_started', {}, { path: '/sell', cardId: 813624 });
  await settle();
  assert.deepEqual(sent.slice(-4).map((event) => event.body.cardId), [undefined, undefined, 813624, 813624]);
});

test('a milestone is reported once per browser tab, by a key that is never sent', async (t) => {
  const sent = captureFetch(t);
  isolatedStorage(t);
  fresh();

  // The Stripe return lands on /orders?eur_session=…&order=813624, and a reload
  // of that URL lands on the same paid order.
  assert.equal(trackJourney('checkout_completed', { type: 'stripe' }, { path: '/orders', reportKey: 'stripe:813624' }), true);
  assert.equal(trackJourney('checkout_completed', { type: 'stripe' }, { path: '/orders', reportKey: 'stripe:813624' }), false,
    'the same payment is not reported twice');
  assert.equal(trackJourney('checkout_completed', { type: 'stripe' }, { path: '/orders', reportKey: 'stripe:999999' }), true,
    'a different order is');
  await settle();
  assert.equal(sent.length, 2);

  // The key lives in sessionStorage and never on the wire.
  const saved = JSON.parse(globalThis.sessionStorage.getItem('pokoin.ux.reported.v1') || '[]');
  assert.deepEqual(saved, ['stripe:813624', 'stripe:999999']);
  const wire = JSON.stringify(sent.map((event) => event.body));
  assert.ok(!wire.includes('stripe:'), 'the report key is not sent');
  assert.ok(!wire.includes('813624'), 'the order id behind it is not sent either');

  // A new tab session forgets it: the storage is what spans reloads, not the module.
  globalThis.sessionStorage = memoryStore();
  fresh();
  assert.equal(trackJourney('checkout_completed', { type: 'stripe' }, { path: '/orders', reportKey: 'stripe:813624' }), true);
  await settle();
  assert.equal(sent.length, 3);
});

test('a users-tab search sends the tab and the count, never the name', async (t) => {
  const sent = captureFetch(t);
  isolatedStorage(t);
  fresh();
  assert.equal(searchJourney('alice', 3, { tab: 'users' }), true);
  assert.equal(searchJourney('collector@example.test', 0, { tab: 'users' }), true);
  assert.equal(searchJourney('alice', 12, { tab: 'singles' }), true);
  assert.equal(searchJourney('collector@example.test', 1, { tab: 'singles' }), true);
  await settle();
  assert.equal(sent.length, 4, 'every search still counts as a search');
  assert.deepEqual(sent.slice(0, 3).map((event) => event.body.metadata), [
    { resultCount: 3, zeroResults: false, tab: 'users' },
    { resultCount: 0, zeroResults: true, tab: 'users' },
    { query: 'alice', resultCount: 12, zeroResults: false, tab: 'singles' },
  ]);
  assert.deepEqual(sent[3].body.metadata, { resultCount: 1, zeroResults: false, tab: 'singles' },
    'an email is a query nobody typed looking for a card');
  const wire = JSON.stringify(sent.map((event) => event.body));
  assert.ok(!wire.includes('collector@example.test'), 'an email is never on the wire');
  const usersWire = JSON.stringify(sent.slice(0, 2).map((event) => event.body));
  assert.ok(!usersWire.includes('alice'), 'a name typed on the users tab is not on the wire');
});

test('the privacy switch is read again before every step', async (t) => {
  const sent = captureFetch(t);
  const original = globalThis.navigator;
  const nav = { globalPrivacyControl: false };
  Object.defineProperty(globalThis, 'navigator', { value: nav, configurable: true, writable: true });
  isolatedStorage(t);
  // The switch this test measures is the privacy one, so the banner is already
  // answered with "Accept all" and an id is allowed to exist until GPC says no.
  globalThis.localStorage.setItem(COOKIE_CONSENT_KEY, COOKIE_CONSENT_ALL);
  t.after(() => {
    Object.defineProperty(globalThis, 'navigator', { value: original, configurable: true, writable: true });
  });

  fresh();
  assert.equal(trackJourney('cart_add', {}, { path: '/cart' }), true);
  await settle();
  const keyed = sent[0].body.visitorId;
  assert.match(keyed, HEX32, 'the visitor is keyed while the switch is off');

  // The visitor turns "do not track" on mid-session: the id that is already in
  // storage stops going out with the next step.
  nav.globalPrivacyControl = true;
  assert.equal(visitorIdAllowed({ env: {} }), false);
  assert.equal(trackJourney('checkout_started', {}, { path: '/cart' }), true);
  await settle();
  assert.equal(sent[1].body.visitorId, null, 'a cached visitor id is not sent once the switch is on');
  assert.equal(globalThis.localStorage.getItem(VISITOR_SLOT), keyed, 'the local key itself is untouched');
});

test('the send is keepalive, to the api origin, and never retried', async (t) => {
  const calls = [];
  const original = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    calls.push({ url, init });
    return Promise.reject(new Error('offline'));
  };
  t.after(() => { globalThis.fetch = original; });
  fresh();
  trackJourney('cart_add', { type: 'add_to_cart' }, { path: '/marketplace/card/1' });
  await settle();
  await settle();
  assert.equal(calls.length, 1, 'a failed send is not retried');
  assert.equal(calls[0].url, 'https://api.pokoin.com/api/marketplace-ux-event');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.keepalive, true);
  assert.equal(calls[0].init.headers['Content-Type'], 'application/json');
});

test('a beacon carries a signed-out step and the token carries a signed-in one', async (t) => {
  const originalFetch = globalThis.fetch;
  const originalBeacon = globalThis.navigator?.sendBeacon;
  const originalDocument = globalThis.document;
  const beacons = [];
  const fetches = [];
  globalThis.navigator.sendBeacon = (url, payload) => { beacons.push({ url, type: payload?.type }); return true; };
  globalThis.fetch = (url, init) => { fetches.push({ url, init }); return Promise.resolve({ ok: true }); };
  t.after(() => {
    globalThis.fetch = originalFetch;
    if (originalBeacon) globalThis.navigator.sendBeacon = originalBeacon; else delete globalThis.navigator.sendBeacon;
    globalThis.document = originalDocument;
  });

  fresh();
  trackJourney('signin_completed', {}, { path: '/auth' });
  await settle();
  assert.equal(beacons.length, 1);
  assert.equal(fetches.length, 0);
  assert.equal(beacons[0].url, 'https://api.pokoin.com/api/marketplace-ux-event');
  assert.equal(beacons[0].type, 'application/json');

  // With the cached token the header is the only way the API can answer
  // "signed in?", so this step goes by fetch instead.
  const token = { token: 'eyJhbGci'.padEnd(120, 'x'), uid: 'uid-9f3a7c21b4e0', expiresAt: Date.now() + 60_000 };
  globalThis.document = { cookie: `pokoin.auth.token=${encodeURIComponent(JSON.stringify(token))}` };
  fresh();
  trackJourney('checkout_completed', {}, { path: '/checkout' });
  await settle();
  assert.equal(beacons.length, 1);
  assert.equal(fetches.length, 1);
  assert.equal(fetches[0].init.headers.Authorization, `Bearer ${token.token}`);
  assert.ok(!fetches[0].init.body.includes('uid-9f3a7c21b4e0'));
});

test('a route is a path with no query and a sane length', () => {
  assert.equal(routePath('/marketplace/search?q=charizard&lang=it#results'), '/marketplace/search');
  assert.equal(routePath(`/${'x'.repeat(400)}`).length, 200);
  assert.equal(routePath(undefined), '');
  assert.equal(routePath(42), '');
});
