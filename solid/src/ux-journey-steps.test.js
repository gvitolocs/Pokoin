import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');
const journey = read('../../market/src/ux-journey.js');
const track = read('../../market/src/track.js');
const buyOrders = read('../../market/src/buy-orders.js');
const handler = read('../../pokoin-rust/crates/commerce/src/handlers/ux_events.rs');
const cart = read('../../pokoin-rust/crates/commerce/src/handlers/cart.rs');
const appMain = read('../../pokoin-rust/apps/api/src/main.rs');
const app = read('./App.jsx');
const auth = read('./pages/Auth.jsx');
const search = read('./pages/Search.jsx');
const scan = read('./pages/ScanDesk.jsx');
const checkout = read('./pages/Checkout.jsx');
const buy = read('./pages/Buy.jsx');
const orders = read('./pages/Orders.jsx');
const listingForm = read('./components/desk/ListingForm.jsx');
const router = read('./router.js');
const limits = read('../../pokoin-rust/crates/api-common/src/security.rs');

const SURFACES = { app, auth, search, scan, checkout, buy, orders, listingForm, track, buyOrders };

function names_between(source, marker) {
  const block = source.match(new RegExp(`${marker}[^=\\n]*=[^\\[]*\\[[^\\]]*\\]`));
  assert.ok(block, `${marker} not found`);
  return [...block[0].matchAll(/'([^']+)'|"([^"]+)"/g)].map((m) => m[1] || m[2]).filter(Boolean);
}

const clientEvents = names_between(journey, 'export const JOURNEY_EVENTS');
const serverEvents = names_between(handler, 'pub const UX_EVENT_TYPES');

/**
 * PH-C047: the journey is only real where a page actually takes the step. These
 * tests hold the two lists — the client's and the server's — and every call site
 * in the same place, because an event the server refuses or a step nobody emits
 * is invisible until someone reads the table.
 */
test('the client names exactly the steps the server accepts', () => {
  assert.deepEqual([...clientEvents].sort(), [...serverEvents].sort());
});

test('every accepted step is taken by some surface', () => {
  const emitted = new Set();
  // The module's own helpers take the page_view and search_submitted steps.
  for (const source of [...Object.values(SURFACES), journey]) {
    for (const match of source.matchAll(/trackJourney\(\s*'([a-z_]+)'/g)) emitted.add(match[1]);
  }
  assert.deepEqual(
    serverEvents.filter((name) => !emitted.has(name)),
    [],
  );
});

test('a call site only names a metadata key the server keeps', () => {
  const allowed = new Set(
    names_between(handler, 'const UX_METADATA_KEYS'),
  );
  for (const [file, source] of Object.entries(SURFACES)) {
    for (const call of source.matchAll(/trackJourney\(\s*'[a-z_]+',\s*\{([\s\S]*?)\}/g)) {
      for (const key of call[1].matchAll(/(?:^|[,{\s])([A-Za-z_][A-Za-z0-9_]*)\s*:/g)) {
        assert.ok(allowed.has(key[1]), `${file}: metadata key "${key[1]}" would be dropped by the server`);
      }
    }
  }
});

test('a route paints one page_view per path, including the path it booted on', () => {
  assert.match(app, /trackPageView\(seenPath\)/);
  assert.match(app, /seenPath = pathname;\s*trackPageView\(pathname\)/);
  // The placeholder repaints on the same failure: one error is one step.
  assert.match(app, /if \(routeErrorTracked !== props\.error\) \{/);
  assert.match(app, /trackJourney\('error_shown',\s*\{\s*type: 'route_error'/);
});

test('an account is recorded as created on the verification link, not on the form', () => {
  assert.match(auth, /trackJourney\('signup_started', \{ type: 'email' \}\)/);
  assert.match(auth, /await signInWithCustomToken\(firebaseAuth, result\.customToken\);\s*[\s\S]{0,300}trackJourney\('signup_completed', \{ type: 'email_verify' \}/);
  assert.match(auth, /trackJourney\('signin_completed', \{ type: 'password' \}\)/);
  assert.match(auth, /trackJourney\('signin_completed', \{ type: 'google' \}\)/);
  assert.match(auth, /trackJourney\('signin_completed', \{ type: 'google_redirect' \}\)/);
  assert.match(auth, /trackJourney\('error_shown', \{ type: where, code: String\(err\?\.code \|\| fallback\) \}\)/);
});

test('a listing begins at the first field the seller changes and not at the desk painting', () => {
  assert.match(listingForm, /if \(dirty && !isEditing\(\) && !listingStarted\) \{/);
  assert.match(listingForm, /trackJourney\('listing_started', \{ type: drawer\(\) \? 'drawer' : 'desk' \}/);
  assert.match(listingForm, /listingStarted = false;/);
  assert.match(listingForm, /if \(!editing\) \{\s*trackJourney\('listing_published'/);
});

test('a scan batch counts one first card and one phone pairing', () => {
  assert.match(scan, /firstScanSeen = false;\s*trackJourney\('scan_started'/);
  assert.match(scan, /if \(!firstScanSeen\) \{\s*firstScanSeen = true;\s*trackJourney\('scan_first_item'/);
  assert.match(scan, /if \(!wasPhoneConnected\) trackJourney\('scan_phone_connected'/);
});

test('cart and search steps ride the events that already exist', () => {
  assert.match(track, /const context = journeyContext\(\);/);
  assert.match(track, /\.\.\.context,/);
  assert.match(track, /if \(action\.eventType === 'cart_add'\) \{/);
  // A search is a query someone typed: an empty browse is not one, and neither
  // is a restored snapshot.
  assert.match(search, /snap\.cards\[0\] && req\.query\.trim\(\)/);
  assert.match(search, /searchJourney\(req\.query, next\.length, \{ tab: req\.tab \}\)/);
});

test('checkout records the pay attempt and the paid order on the page that knows them', () => {
  assert.match(checkout, /trackJourney\('checkout_started', \{ type: 'pkn' \}\)/);
  assert.match(checkout, /trackJourney\('checkout_started', \{ type: 'stripe' \}\)/);
  assert.match(checkout, /trackJourney\('checkout_completed', \{ type: 'pkn' \}/);
  // Stripe's return only means the tab came back; the row turns paid on the
  // webhook, and that is the step.
  assert.match(orders, /order && isSoldOrder\(order\) \? order\.id : ''/);
  assert.match(orders, /trackJourney\('checkout_completed', \{ type: 'stripe' \}/);
  assert.doesNotMatch(orders + checkout, /checkout_completed[\s\S]{0,80}type: 'stripe'[\s\S]{0,40}window\.location\.assign/);
  // A PKN top-up is paid when the session is confirmed against the balance.
  assert.match(buy, /trackJourney\('checkout_started', \{ type: 'topup' \}\)/);
  assert.match(buy, /trackJourney\('checkout_completed', \{ type: 'topup' \}/);
});

test('a buy offer is recorded once the api has taken it', () => {
  assert.match(buyOrders, /const result = await getJson\(BASE, authed\(token, \{ method: 'POST'/);
  assert.match(buyOrders, /trackJourney\('buy_order_placed', \{ type: 'buy_offer' \}, \{ cardId: Number\(body\?\.cardId\) \}\)/);
  assert.match(buyOrders, /trackJourney\('buy_order_cancelled', \{ type: 'buy_offer' \}\)/);
});

test('every error surface names the code it showed rather than the sentence', () => {
  for (const file of ['app', 'auth', 'search', 'scan', 'checkout', 'buy', 'listingForm']) {
    assert.match(SURFACES[file], /trackJourney\('error_shown'/);
    assert.match(SURFACES[file], /code: /);
  }
  assert.match(checkout, /type: 'checkout_pkn'/);
  assert.match(checkout, /type: 'checkout_stripe'/);
  assert.match(scan, /type: 'scan_start'/);
  assert.match(search, /type: 'search'/);
  assert.match(listingForm, /type: 'listing_save'/);
});

/**
 * Round 2. A `path` is the only field of a step that a URL can reach, and a URL
 * carries people: /marketplace/en/users/alice is a person, /join/CODE is an
 * invite. So the client sends the ROUTE PATTERN the router matched and the
 * server keeps only what still looks like one.
 */
test('a step reports the router pattern, and the router table is its source', () => {
  assert.match(router, /import \{ setJourneyRoutes \} from '@market\/ux-journey\.js';/);
  assert.match(router, /setJourneyRoutes\(ROUTES\);/);
  assert.match(router, /routes: ROUTES,/);
  // The client maps every step through the table and fills only what cannot be
  // a person: a language, a product kind, a TCG block. A search tab is a query
  // parameter, not a route one, so it is not in the list.
  assert.deepEqual(names_between(journey, 'const FILLABLE_PARAMS'), ['lang', 'kind', 'eraId']);
  assert.match(journey, /path: stepPath\(options\.path\)/);
  assert.match(journey, /return \{ sessionId, visitorId, path: stepPath\(path\) \}/);
  assert.match(journey, /const route = stepPath\(path\);/);
});

test('the server refuses a path whose segment sits where a person lives', () => {
  assert.deepEqual(
    [...names_between(handler, 'const PATH_PERSON_SEGMENTS')].sort(),
    ['join', 'location', 'messages', 'players', 'profile', 'seller', 'sellers', 'u', 'users'],
  );
  // A placeholder is a route; a slug is only a route while nothing before it says
  // otherwise; anything else is data, and the column is Option — data is NULL.
  assert.match(handler, /if slug && PATH_PERSON_SEGMENTS\.contains\(&previous\) \{/);
  assert.match(handler, /fn clean_path\(value: Option<&Value>\) -> Option<String> \{/);
  assert.match(handler, /pub path: Option<String>,/);
});

/**
 * A query on the users tab is a name, and an email is a name on any tab. The
 * review found both being stored; the OWNER RULE is that nothing but two random
 * ids can identify anyone, so the text stops at the browser and the server
 * refuses it again if a client sends it anyway.
 */
test('an account search keeps its count and loses its text on both sides', () => {
  assert.match(journey, /const usersTab = source\.tab === 'users'/);
  assert.match(journey, /if \(query && !usersTab && !query\.includes\('@'\)\)/);
  assert.ok(
    names_between(handler, 'const UX_USERS_TABS').includes('users'),
    'the server names the accounts tab too',
  );
  assert.match(handler, /let users_tab = UX_USERS_TABS\.contains\(&tab\.as_str\(\)\)/);
  assert.match(handler, /"query" if users_tab => \{\}/);
  assert.match(handler, /\.filter\(\|text\| !text\.contains\('@'\)\)/);
  // The tab and the count are still recorded, so the funnel is not blind.
  assert.match(search, /searchJourney\(req\.query, next\.length, \{ tab: req\.tab \}\)/);
});

/**
 * The burst cap is a loop breaker. It was a session-wide allowance, so twenty
 * steps of browsing silently deleted the checkout the reports are built on.
 */
test('the cap counts one page and never a journey ending', () => {
  assert.match(journey, /if \(!MILESTONE_EVENTS\.includes\(eventType\)\) \{/);
  assert.match(journey, /seenPath = route;\s*budget = BURST_LIMIT;/);
  const milestones = names_between(journey, 'const MILESTONE_EVENTS');
  for (const name of milestones) {
    assert.ok(clientEvents.includes(name), `${name} is not a journey step`);
  }
  assert.deepEqual(milestones, [
    'signup_completed',
    'signin_completed',
    'listing_published',
    'checkout_completed',
    'buy_order_placed',
    'buy_order_cancelled',
    'scan_phone_connected',
  ]);
});

/**
 * Stripe leaves its session id in the URL and the paid order in the row, so
 * every reload of that screen used to pay it again. What was already reported
 * is remembered in this tab's sessionStorage, under a key that is never sent.
 */
test('a payment or a signup is reported once per browser tab', () => {
  assert.match(journey, /const REPORTED_SLOT = 'pokoin\.ux\.reported\.v1';/);
  assert.match(journey, /if \(reportKey && !markReported\(reportKey\)\) return false;/);
  assert.match(buy, /trackJourney\('checkout_completed', \{ type: 'topup' \}, \{ reportKey: `topup:\$\{id\}` \}\)/);
  assert.match(orders, /trackJourney\('checkout_completed', \{ type: 'stripe' \}, \{ reportKey: `stripe:\$\{orderId\}` \}\)/);
  assert.match(checkout, /\{ reportKey: id \? `pkn:\$\{id\}` : '' \}/);
  assert.match(auth, /trackJourney\('signup_completed', \{ type: 'email_verify' \}, \{ reportKey: 'signup' \}\)/);
  // A seller publishes more than one listing in a tab, so that step is keyed on
  // nothing: the cap exemption is all it gets.
  assert.match(listingForm, /trackJourney\('listing_published'/);
  assert.doesNotMatch(listingForm, /listing_published[\s\S]{0,120}reportKey/);
});

/**
 * A visitor id that was cached at page load kept being sent after the visitor
 * turned tracking off. There is no cache any more.
 */
test('the privacy switch is read again for every step', () => {
  assert.doesNotMatch(journey, /cachedKeys/);
  assert.doesNotMatch(journey, /function journeyKeys\(\)/);
  assert.match(journey, /const \{ sessionId, visitorId \} = visitorKeys\(options\);/);
  assert.match(journey, /const \{ sessionId, visitorId \} = visitorKeys\(\);/);
});

/**
 * The route answers 204 and writes later, on a connection from the shared
 * commerce writer pool. Unbounded, a flood of steps was a way to starve the
 * writes that move money.
 */
test('the write behind a 204 is bounded, counted and rate limited', () => {
  assert.match(handler, /const UX_INSERT_PERMITS: usize = 16;/);
  assert.match(handler, /fn ux_insert_permits\(\) -> &'static Arc<Semaphore>/);
  assert.match(handler, /let Ok\(permit\) = ux_insert_permits\(\)\.clone\(\)\.try_acquire_owned\(\) else \{/);
  assert.match(handler, /fn note_ux_insert_dropped\(dropped: u64, queued: u64\) \{/);
  assert.match(handler, /if now - guard\.0 < 60_000 \{/);
  // No request data in that line: a log about dropped telemetry must not become
  // the place the telemetry went instead.
  const dropLog = handler.match(/fn note_ux_insert_dropped[\s\S]*?\n\}/);
  assert.ok(dropLog, 'the drop counter has one reporter');
  assert.match(dropLog[0], /tracing::warn!\(dropped, queued,/);
  assert.doesNotMatch(dropLog[0], /session|visitor|query|event_type|pathname/);
  // The entry is written the way rustfmt wants it, not in the dense one-line
  // shape of its neighbours, because check-fast fails on a line this change
  // added — the file's own formatting debt is pre-existing and not mine to walk.
  assert.match(limits, /path: "\/api\/marketplace-ux-event",\s+scope: "ux-event-ip",/);
});

/**
 * A card gesture is only next to the steps around it if the row keeps the keys
 * that put them together. `market/src/track.js` sends them in metadata; this is
 * the server half of that sentence.
 */
test('the card-events handler keeps the three journey keys it is sent', () => {
  assert.match(cart, /"sessionId" \| "visitorId" => \{/);
  assert.match(cart, /raw\.as_str\(\)\.and_then\(super::ux_events::clean_id\)/);
  assert.match(cart, /super::ux_events::clean_path\(Some\(raw\)\)/);
  // Same rules, not a copy of them: the journey module owns both.
  assert.match(handler, /pub\(crate\) fn clean_path/);
  assert.match(handler, /pub fn clean_id\(value: &str\) -> Option<String>/);
});

/**
 * Commerce is the domain a visitor's steps are written into, and the step is sent
 * even when this process has no commerce database. The fallback table is what such
 * a request gets; a route missing from it answers something else entirely.
 */
test('the disabled-commerce table lists the journey route beside the card route', () => {
  assert.match(appMain, /"\/api\/marketplace-event",\n\s+"\/api\/marketplace-ux-event",/);
});

/**
 * A `:name` in a stored path is a promise that this site has that route. The list
 * lives twice — once for the client that sends it, once for the server that
 * believes it — and both are the route tables' own parameters, no more and no
 * less: a new parameter with no entry is a path that goes NULL, and an entry with
 * no route is a name the server would accept from anyone.
 */
test('the placeholder list is exactly the route tables\' parameters', () => {
  const routeText = ['router.js', 'routes/account.js', 'routes/commerce.js', 'routes/browse.js', 'routes/tools.js']
    .map(read)
    .join('\n');
  const paths = [...routeText.matchAll(/path:\s*'([^']*)'/g)].map((match) => match[1]);
  assert.ok(paths.length > 40, `the route tables were not read: ${paths.length} paths`);
  const table = [...new Set(paths.flatMap((path) => [...path.matchAll(/:([A-Za-z][A-Za-z0-9]*)/g)].map((m) => m[1])))].sort();

  const client = names_between(journey, 'export const ROUTE_PARAMS').sort();
  const server = names_between(handler, 'const UX_ROUTE_PARAMS').sort();
  assert.deepEqual(client, table, 'market/src/ux-journey.js::ROUTE_PARAMS');
  assert.deepEqual(server, table, 'handlers/ux_events.rs::UX_ROUTE_PARAMS');

  // A parameter that is filled with its value instead of its name has to be a
  // thing, not a person, and has to exist.
  const fillable = names_between(journey, 'const FILLABLE_PARAMS').sort();
  for (const name of fillable) {
    assert.ok(table.includes(name), `${name} is filled but no route has it`);
  }
});
