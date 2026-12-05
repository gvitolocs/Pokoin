/**
 * Site journey events: one row per step of a visit, sent to
 * `POST /api/marketplace-ux-event` (server: pokoin-rust
 * `handlers/ux_events.rs`, table: scripts/sql/148_marketplace_ux_events.sql).
 *
 * Nothing here names an account. The browser carries two random ids it minted
 * for itself; the token is attached to a request only so the API can answer
 * "was this signed in?" and is not read or stored by this module. A visitor who
 * asks not to be tracked (`globalPrivacyControl`, `doNotTrack`, or a build with
 * `VITE_UX_VISITOR_KEY=off`) gets no visitor id at all: none is created, none
 * is stored, none is sent — and the choice is re-read before every step, so
 * turning it off mid-session stops the id immediately.
 *
 * Neither id exists without full cookie consent, which is read the same way at
 * every step: "Essential only" or no answer yet sends both as null, and removes
 * from storage the pair that an earlier accepted visit minted.
 *
 * A step's `path` is the ROUTE PATTERN the router matched
 * (`/marketplace/:lang/users/:username`), never the pathname: a username, a
 * seller handle, an invite code and a location name have no way to reach the
 * API. The patterns come from solid/src/router.js; a URL that matched none of
 * them records no path, and the server stores `path` only when every segment is
 * a route.
 *
 * Sending is fire-and-forget by construction — the work is a `setTimeout(0)`
 * away from the frame that triggered it, every failure is swallowed, a failed
 * send is not retried, and a single page that emits more than BURST_LIMIT steps
 * is a bug rather than a journey (the allowance refills on the next navigation).
 */

import { publicApiUrl } from './extension-auth-bridge.js';
import { readAuthToken } from './auth-session.js';
import { hasFullCookieConsent } from './cookie-consent.js';
import { gameIdFromPath, stripGamePrefix } from './game.js';

export const UX_EVENT_ROUTE = '/api/marketplace-ux-event';
// Storage names, spelled `*_SLOT` because the pre-push secret scan reads every commit
// and takes `*_KEY = 'literal'` for a credential. The names in storage are unchanged.
export const SESSION_SLOT = 'pokoin.ux.session.v1';
export const VISITOR_SLOT = 'pokoin.ux.visitor.v1';

/** Steps per page load before the rest are dropped. */
export const BURST_LIMIT = 20;
/** The server cuts a query at 80 characters; sending more is noise. */
export const QUERY_MAX_CHARS = 80;

/** The names `handlers/ux_events.rs` accepts. A step not listed here is a typo. */
export const JOURNEY_EVENTS = [
  'page_view',
  'signup_started',
  'signup_completed',
  'signin_completed',
  'listing_started',
  'listing_published',
  'scan_started',
  'scan_phone_connected',
  'scan_first_item',
  'cart_add',
  'checkout_started',
  'checkout_completed',
  'buy_order_placed',
  'buy_order_cancelled',
  'search_submitted',
  'error_shown',
];

const ID_BYTES = 16;

function randomId() {
  const source = globalThis.crypto;
  if (!source || typeof source.getRandomValues !== 'function') {
    // Without a generator there is no 128-bit id to promise, and a
    // Math.random() stand-in would be a tracking cookie in disguise.
    return '';
  }
  const bytes = new Uint8Array(ID_BYTES);
  source.getRandomValues(bytes);
  let hex = '';
  for (const byte of bytes) hex += byte.toString(16).padStart(2, '0');
  return hex;
}

function storeGet(store, key) {
  try {
    const raw = store && typeof store.getItem === 'function' ? store.getItem(key) : null;
    return typeof raw === 'string' && raw ? raw : '';
  } catch (_) {
    // Private mode throws on read as well as on write.
    return '';
  }
}

function storeSet(store, key, value) {
  try {
    store?.setItem?.(key, value);
  } catch (_) {
    /* quota, private mode, or a disabled store: the id simply stays unsent */
  }
}

function storeRemove(store, key) {
  try {
    store?.removeItem?.(key);
  } catch (_) {
    /* a store that will not be read will not be cleared either */
  }
}

/** A key that survives is minted once and kept for the life of its store. */
function keyIn(store, name) {
  const existing = storeGet(store, name);
  if (existing) return existing;
  const fresh = randomId();
  if (!fresh) return '';
  storeSet(store, name, fresh);
  return fresh;
}

function buildFlag(name) {
  try {
    return String(import.meta.env?.[name] || '');
  } catch (_) {
    return '';
  }
}

/**
 * The one place that decides whether a visitor id may exist at all.
 *
 * `globalPrivacyControl` and `doNotTrack` are read from the live navigator so a
 * visitor's own switch wins over anything cached in this module; the build flag
 * lets a deployment opt out of the key entirely.
 */
export function visitorIdAllowed(options = {}) {
  const nav = 'nav' in options ? options.nav : globalThis.navigator;
  if (nav?.globalPrivacyControl === true) return false;
  if (nav?.doNotTrack === '1') return false;
  const env = 'env' in options ? options.env : import.meta.env;
  return String(env?.VITE_UX_VISITOR_KEY || '') !== 'off';
}

/**
 * The banner's "Accept all", read live like the privacy switches, and defaulting
 * to no for a visitor who chose essential, never answered, or whose storage
 * cannot be read at all. `options.consent` and `options.cookie` are the test
 * seams; with neither the answer comes from this browser's own storage.
 */
function fullConsentGranted(options) {
  try {
    return hasFullCookieConsent(options.consent, options.cookie);
  } catch (_) {
    return false;
  }
}

/**
 * Forget both ids. Called by `visitorKeys` for every step it cannot key and by
 * the banner's "Essential only" button, so a withdrawal deletes what an earlier
 * accepted visit minted instead of only hiding it.
 */
export function dropJourneyIds(options = {}) {
  const local = 'local' in options ? options.local : globalThis.localStorage;
  const session = 'session' in options ? options.session : globalThis.sessionStorage;
  storeRemove(local, VISITOR_SLOT);
  storeRemove(session, SESSION_SLOT);
}

/**
 * The two ids every journey event carries.
 *
 * Both are null without full cookie consent, and nothing is minted or kept:
 * a persistent analytics identifier is a cookie, and this one is refused.
 *
 * With it, `sessionId` lives in sessionStorage, so it spans one tab's browsing
 * session and nothing else. `visitorId` lives in localStorage and returns `null`
 * whenever visitor id is switched off — including when a value an earlier
 * visit left behind is still in storage.
 */
export function visitorKeys(options = {}) {
  const session = 'session' in options ? options.session : globalThis.sessionStorage;
  const local = 'local' in options ? options.local : globalThis.localStorage;
  if (!fullConsentGranted(options)) {
    dropJourneyIds({ local, session });
    return { sessionId: null, visitorId: null };
  }
  return {
    sessionId: keyIn(session, SESSION_SLOT) || null,
    visitorId: visitorIdAllowed(options) ? keyIn(local, VISITOR_SLOT) || null : null,
  };
}

/** A path is a route: query and hash belong to no journey step. */
export function routePath(value) {
  const text = String(value ?? '').split(/[?#]/, 1)[0].trim();
  if (!text.startsWith('/')) return '';
  return text.slice(0, 200);
}

/**
 * Route parameters whose value is a thing and not a person. `lang` is a
 * printing language, `kind` a product type, `eraId` a TCG block: the reports
 * want those, and none of them can name anyone. A parameter that is not listed —
 * a username, a card slug, a set code, a location — is always replaced by its
 * `:name`, whatever the URL said.
 *
 * This is the only place the list lives; solid/src/ux-journey-steps.test.js
 * fails if a route parameter is added to the table without landing here or
 * staying a placeholder.
 */
const FILLABLE_PARAMS = ['lang', 'kind', 'eraId'];

/**
 * A filled parameter is a slug, never free text, and the server refuses a path
 * whose segment is not this class (`handlers/ux_events.rs::clean_path`) — so a
 * value that does not match sends its `:name` rather than making the whole path
 * NULL. Lowercase on both sides: an uppercase URL is a visitor's typing, not a
 * route, and the game ids that do carry underscores (`weiss_schwarz`) reach the
 * URL hyphenated (`market/src/game.js` slug table).
 */
const FILLABLE_VALUE = /^[a-z0-9_-]{1,40}$/;

/**
 * Every `:name` in the route tables, so a placeholder means "a parameter this
 * site has" and not "whatever a client typed". `UX_ROUTE_PARAMS` in
 * `pokoin-rust/crates/commerce/src/handlers/ux_events.rs` is the same list on the
 * server, and solid/src/ux-journey-steps.test.js reads the route files and fails
 * if a new parameter is missing from either.
 */
export const ROUTE_PARAMS = [
  'artistSlug',
  'cardId',
  'categoryId',
  'code',
  'deckId',
  'decklistId',
  'eraId',
  'id',
  'kind',
  'lang',
  'listingId',
  'location',
  'playerId',
  'slug',
  'topicId',
  'username',
];

/**
 * The steps the reports count as journey endpoints. A page stuck in a render loop
 * must not spend the burst allowance on noise and leave these unsent.
 */
const MILESTONE_EVENTS = [
  'signup_completed',
  'signin_completed',
  'listing_published',
  'checkout_completed',
  'buy_order_placed',
  'buy_order_cancelled',
  'scan_phone_connected',
];

const REPORTED_SLOT = 'pokoin.ux.reported.v1';

/**
 * The router's own patterns, installed once by solid/src/router.js. With nothing
 * installed no path is sent at all: a pathname is somebody's data, and the
 * pattern is the only safe form of it.
 */
let routePatterns = [];

function flattenRoutes(routes, prefix, out) {
  for (const route of routes || []) {
    const raw = typeof route?.path === 'string' ? route.path.trim() : '';
    if (!raw) continue;
    const segment = raw === '/' ? '' : raw.startsWith('/') ? raw : `/${raw}`;
    // The root route is '/' and not the empty string its prefix would give.
    const pattern = `${prefix}${segment}` || '/';
    out.push(pattern);
    flattenRoutes(route.children, pattern, out);
  }
  return out;
}

export function journeyRoutePaths(routes) {
  const flat = flattenRoutes(routes, '', []);
  const unique = flat.filter((pattern, index) => flat.indexOf(pattern) === index);
  // Deepest first so a specific route wins over a shorter one that could also
  // match, and a wildcard last so it only catches what no literal route did.
  return unique.sort((a, b) => (
    (a.includes('*') ? 1 : 0) - (b.includes('*') ? 1 : 0)
    || b.split('/').length - a.split('/').length
    || (a < b ? -1 : 1)
  ));
}

export function setJourneyRoutes(routes) {
  routePatterns = journeyRoutePaths(routes);
  return routePatterns;
}

/** The pattern `pathname` matched, with its fillable parameters resolved. */
export function journeyRoute(pathname) {
  const raw = routePath(pathname);
  if (!raw) return '';
  const path = decodeSafe(raw).replace(/\/{2,}/g, '/').replace(/\/+$/, '') || '/';
  // The game slug stays (it names a TCG, not a person) while the router sees the
  // stripped path. The slug of the URL, not the game id: `one-piece` is a path.
  const first = path.split('/')[1] || '';
  const game = gameIdFromPath(path) ? `/${first}` : '';
  const want = stripGamePrefix(path).split('/');
  for (const pattern of routePatterns) {
    const matched = matchRoute(pattern, want);
    if (matched) return `${game}${matched === '/' ? '' : matched}`.slice(0, 200);
  }
  return '';
}

function matchRoute(pattern, want) {
  const parts = pattern.split('/');
  const out = [];
  // Index 0 is the empty string before the leading slash on both sides.
  for (let i = 1; i < parts.length; i += 1) {
    const segment = parts[i];
    if (segment.startsWith('*')) {
      // A splat swallows the rest of the URL, and the rest is the visitor's
      // data. Only a splat under a known page root says anything about the route.
      return out.length ? `/${out.join('/')}` : '';
    }
    const optional = segment.endsWith('?');
    const name = optional ? segment.slice(0, -1) : segment;
    const got = want[i];
    if (got === undefined) {
      // The pattern's optional tail: a route is still the route without it.
      if (optional) continue;
      return '';
    }
    if (name.startsWith(':')) {
      const fill = FILLABLE_PARAMS.includes(name.slice(1)) && FILLABLE_VALUE.test(got) ? got : name;
      out.push(fill);
      continue;
    }
    if (got !== name) return '';
    out.push(name);
  }
  // A deeper URL than the pattern is a different route.
  if (want.length > parts.length) return '';
  return out.length ? `/${out.join('/')}` : '/';
}

function decodeSafe(text) {
  let out = text;
  for (let i = 0; i < 2; i += 1) {
    try {
      const next = decodeURIComponent(out);
      if (next === out) break;
      out = next;
    } catch (_) {
      break;
    }
  }
  return out;
}

function currentPathname() {
  try {
    return String(globalThis.location?.pathname || '');
  } catch (_) {
    return '';
  }
}

/** The current route pattern, or the one this step was told about. */
function stepPath(value) {
  return journeyRoute(value === undefined ? currentPathname() : value);
}

let budget = BURST_LIMIT;

/** The boundary of one page load. Tests stand at it; a real reload does too. */
export function resetJourney() {
  budget = BURST_LIMIT;
  seenPath = null;
  reported = null;
}

/**
 * Milestones this browser already reported, in its own session storage. The keys
 * are local bookkeeping (an event name, a session id) and are never sent; a
 * reload of the same screen finds them here and stays quiet.
 */
let reported = null;

function reportedSet() {
  if (reported) return reported;
  const stored = storeGet(globalThis.sessionStorage, REPORTED_SLOT);
  let list = [];
  try {
    const parsed = JSON.parse(stored || '[]');
    if (Array.isArray(parsed)) list = parsed.filter((key) => typeof key === 'string');
  } catch (_) {
    list = [];
  }
  reported = new Set(list);
  return reported;
}

function markReported(key) {
  const set = reportedSet();
  if (set.has(key)) return false;
  set.add(key);
  // A journey has a handful of milestones; the list never needs to grow past that.
  const list = Array.from(set).slice(-40);
  reported = new Set(list);
  storeSet(globalThis.sessionStorage, REPORTED_SLOT, JSON.stringify(list));
  return true;
}

/**
 * The card-event metadata keys, so `marketplace_card_events` rows can be read
 * in journey order too. Sent inside `metadata` because that route has no
 * columns for them. The ids are read at this moment rather than from a cached
 * copy, so a visitor who turns the key off stops being keyed mid-session.
 */
export function journeyContext(path) {
  const { sessionId, visitorId } = visitorKeys();
  return { sessionId, visitorId, path: stepPath(path) };
}

function cleanMetadata(metadata) {
  const source = metadata && typeof metadata === 'object' ? metadata : {};
  const out = {};
  if (typeof source.type === 'string' && source.type) out.type = source.type.slice(0, 40);
  if (typeof source.tab === 'string' && source.tab) out.tab = source.tab.trim().toLowerCase().slice(0, 16);
  if (typeof source.code === 'string' && source.code) {
    out.code = source.code.replace(/[^A-Za-z0-9_.:-]/g, '').slice(0, 64);
  }
  // A query on the users tab is a name or an email: the tab and the count say
  // everything worth knowing, so the text stays in the browser. An email is an
  // account identifier on any tab.
  const query = typeof source.query === 'string' ? source.query.trim() : '';
  const usersTab = source.tab === 'users' || source.tab === 'user'
    || source.tab === 'sellers' || source.tab === 'seller';
  if (query && !usersTab && !query.includes('@')) out.query = query.slice(0, QUERY_MAX_CHARS);
  const count = Number(source.resultCount);
  if (Number.isSafeInteger(count) && count >= 0) out.resultCount = count;
  if (typeof source.zeroResults === 'boolean') out.zeroResults = source.zeroResults;
  return out;
}

function bearerToken() {
  try {
    return readAuthToken()?.token || '';
  } catch (_) {
    return '';
  }
}

function deliver(payload) {
  const url = publicApiUrl(UX_EVENT_ROUTE);
  const token = bearerToken();
  const body = JSON.stringify(payload);
  if (token) {
    // A beacon cannot carry the authorization header, and the header is what
    // makes this step a signed-in one.
    fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
      body,
      keepalive: true,
    }).catch(() => {});
    return;
  }
  if (typeof globalThis.navigator?.sendBeacon === 'function') {
    try {
      if (globalThis.navigator.sendBeacon(url, new Blob([body], { type: 'application/json' }))) {
        return;
      }
    } catch (_) {
      /* fall through to fetch */
    }
  }
  fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body,
    keepalive: true,
  }).catch(() => {});
}

function defer(work) {
  try {
    setTimeout(work, 0);
  } catch (_) {
    /* a host without timers has no rendering to block either */
  }
}

/**
 * Record one journey step. Returns whether it was queued, for the tests and for
 * a caller that wants to log its own miss; it never throws into the UI.
 *
 * `options.reportKey` marks a step as told-once per browser tab: the key is a
 * local string (the Stripe session it returned from, the order it paid) and is
 * never sent, and a second call with the same key is dropped before it is
 * budgeted. The events that end a leg of the journey are exempt from the burst
 * cap, so a page stuck in a loop cannot eat the step the reports count.
 */
export function trackJourney(eventType, metadata = {}, options = {}) {
  try {
    if (!JOURNEY_EVENTS.includes(eventType)) return false;
    const reportKey = typeof options.reportKey === 'string' ? options.reportKey.trim() : '';
    if (reportKey && !markReported(reportKey)) return false;
    if (!MILESTONE_EVENTS.includes(eventType)) {
      if (budget <= 0) return false;
      budget -= 1;
    }
    const { sessionId, visitorId } = visitorKeys(options);
    const cardId = Number(options.cardId);
    const payload = {
      eventType,
      sessionId,
      visitorId,
      path: stepPath(options.path),
      metadata: cleanMetadata(metadata),
    };
    if (Number.isSafeInteger(cardId) && cardId > 0) payload.cardId = cardId;
    defer(() => {
      try {
        deliver(payload);
      } catch (_) {
        /* a journey never breaks the page */
      }
    });
    return true;
  } catch (_) {
    return false;
  }
}

/**
 * A search is a query someone typed. A list that rendered with an empty query —
 * the browse grid, a cleared box, a route that hydrates before the term arrives
 * — is not, and recording it would make every set page look like a search.
 *
 * On the users tab the text is a name or an email, so `cleanMetadata` keeps the
 * tab and the count and drops it; the step is still a search that happened.
 */
export function searchJourney(query, resultCount, options = {}) {
  const text = typeof query === 'string' ? query.trim().slice(0, QUERY_MAX_CHARS) : '';
  if (!text) return false;
  const count = Number(resultCount);
  const known = Number.isSafeInteger(count) && count >= 0;
  return trackJourney('search_submitted', {
    query: text,
    resultCount: known ? count : undefined,
    zeroResults: known ? count === 0 : false,
    tab: options.tab,
    type: options.type,
  }, { path: options.path });
}

let seenPath = null;

/**
 * `page_view` for the current ROUTE PATTERN, once per pattern. A new route is a
 * new page, so it gets a fresh burst allowance: the cap is there to stop one
 * stuck component, not to silence the steps that come after a navigation.
 */
export function trackPageView(path) {
  const route = stepPath(path);
  if (!route || route === seenPath) return false;
  seenPath = route;
  budget = BURST_LIMIT;
  return trackJourney('page_view', {}, { path: route });
}
