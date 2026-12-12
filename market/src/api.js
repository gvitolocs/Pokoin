import { inventoryBooks } from './inventory-book.js';
import { priceCheckKey } from './inventory-price.js';
import { exactNameQuery, filterExactNameRows } from './exact-name.js';
import { C1_DICTIONARY, C1Error, decodeC1, isC1 } from './compact.js';
import { createLocalReader, FRESH_MS, localStorable, MAX_STALE_MS } from './local-read.js';
import { createExpansionCardsFetcher } from './expansion-cards.js';
import { createNamePrintingsFetcher } from './name-printings.js';
import { resolveExpansionNationality } from './expansion-print.js';
import {
  attachRecentsToHome,
  fetchCardTiles,
  fetchExpansionFromLists,
  fetchHomeFromLists,
  fetchHomeRail,
  fetchSetIndexFromLists,
  isPublicRailsVector,
  mergeHomeRail,
} from './lists.js';

export { fetchHomeRail, mergeHomeRail };
import { applyLastMedianPrices, applyTilePrice, formatPkn, formatPknNumber, idsMissingTilePrice, lastMedianFromSales, tilePricePkn } from './pkn.js';
export { formatPkn, formatPknNumber };
import { readRecentCardIds, rememberCardId, peekRecentTile } from './recents.js';
import { framedByChromeExtension, publicApiUrl } from './extension-auth-bridge.js';
import { withGameQuery, withGameQueryFor, isPokemonGame, gameHeadersForUrl, gameRequestHeaders, gameRequestHeadersFor, catalogGameFromUrl, game, publicGamePath } from './game.js';
import { homePayloadMatchesGame } from './home-cache.js';
import { ebaySearchUrl, sanitizeCardName, tcgplayerSearchUrl, vintedSearchUrl } from './identity.js';
import { cardmarketChoices } from './cardmarket-matches.js';
import { publicIdFromScanHit, scanCatalogId } from './scan-id.js';
import { SCAN_API_BASE, scanIdentifyUrl } from './scan-live.js';
import { getSearchLang } from './locale.js';
import { artistSlug } from './artist-name.js';
import { expansionNationality } from './expansion-nationality.js';
import { collectPrintingThumbUrls, preloadSuggestThumbs } from './suggest-images.js';
import { realPublicCardId, rewriteCanonicalCardPath } from './card-stub.js';
export { artistNameFromSlug, artistSlug } from './artist-name.js';
import { peekStoredCardPage, rememberStoredCardPage } from './card-page-cache.js';
import { printingSlugFromCanonicalPath } from './card-path.js';
import { assertCardPageIdentity } from './card-response.js';
import {
  clearListingsInflight,
  dropListing,
  invalidateListings,
  listingsAgeMs,
  listingsFetchEpoch,
  listingsInflightFor,
  mergeCreatedListing,
  omitListings,
  peekHasListingRows,
  peekListings,
  peekSellerListings,
  rememberCreatedListing,
  rememberListings,
  rememberSellerListings,
  sellerCacheKey,
  setListingsInflight,
} from './listings-cache.js';
import { saveCardSales } from './sold-sales-cache.js';
import { saveNativeSales } from './native-sales-cache.js';
import {
  homepageDerivativeUrl,
  homepageMatchesCatalog,
  leftoverKeyMatchesCard,
  ownCatalogImage,
  withCatalogCache,
  preferFullImage,
  cdnFetchUrl,
  rasterSiblings,
  rewritePublicImage,
} from './image-urls.js';
import {
  WORKING_MESSAGE,
  isApiRequestPath,
  isNetworkError,
  isOriginDownError,
  noteOriginDown,
  isTunnelHtml,
} from './working-page.js';
import { isGatewayStatus, retriesRequest, withGatewayRetry } from './api-retry.js';
import { settlesSubmissionKey } from './listing-submission.js';

export { readRecentCardIds, rememberCardId, peekRecentTile, homepageDerivativeUrl, preferFullImage, rasterSiblings, fetchCardTiles, attachRecentsToHome, isPublicRailsVector, publicIdFromScanHit };

const WATCH_KEY = 'pokoin.watchlistIds';

export function readWatchlistIds() {
  return readIdList(WATCH_KEY);
}

export function toggleWatchlist(cardId) {
  const id = String(cardId || '');
  if (!/^\d+$/.test(id)) {
    return false;
  }
  const current = readWatchlistIds();
  const on = current.includes(id);
  const next = on ? current.filter((value) => value !== id) : [id, ...current].slice(0, 48);
  localStorage.setItem(WATCH_KEY, JSON.stringify(next));
  return !on;
}

function readIdList(key) {
  try {
    const parsed = JSON.parse(localStorage.getItem(key) || '[]');
    if (!Array.isArray(parsed)) {
      return [];
    }
    return parsed.map((id) => String(id)).filter((id) => /^\d+$/.test(id));
  } catch (_) {
    return [];
  }
}

/**
 * One API request with the SPA's headers: the body text, and its ETag when CORS
 * exposes it. A gateway failure (the load balancer picked a down origin) is
 * retried for reads and for writes that pass `retry: true`; see api-retry.js.
 */
function fetchApiText(url, options = {}, path = url) {
  return withGatewayRetry(() => fetchApiTextOnce(url, options, path), {
    retry: retriesRequest(options),
    signal: options.signal,
  });
}

async function fetchApiTextOnce(url, options = {}, path = url) {
  let response;
  try {
    const catalogGame = options.game || catalogGameFromUrl(url);
    response = await fetch(url, {
      headers: {
        Accept: 'application/json',
        ...gameHeadersForUrl(url, catalogGame ? gameRequestHeadersFor(catalogGame) : gameRequestHeaders()),
        ...(options.headers || {}),
      },
      method: options.method || 'GET',
      body: options.body,
      signal: options.signal,
      cache: options.cache,
      priority: options.priority,
    });
  } catch (err) {
    if (isApiRequestPath(path) && isNetworkError(err)) {
      const error = new Error('The network request failed.');
      error.cause = err;
      error.gatewayFailure = true;
      throw error;
    }
    throw err;
  }
  if (!response.ok) {
    const raw = await response.text();
    let body = {};
    try {
      body = JSON.parse(raw);
    } catch (_) {
      body = {};
    }
    const gatewayFailure = isApiRequestPath(path) && isGatewayStatus(response.status);
    if (isOriginDownError({ message: body.error || body.message || '' }, response.status, raw) || isTunnelHtml(raw)) {
      const error = new Error('The network request failed.');
      error.status = response.status;
      error.body = body;
      error.gatewayFailure = gatewayFailure;
      throw error;
    }
    const error = new Error(body.error || body.message || body.detail || `Request failed (${response.status})`);
    error.status = response.status;
    error.body = body;
    error.gatewayFailure = gatewayFailure;
    throw error;
  }
  return { text: await response.text(), etag: response.headers.get('etag') || '' };
}

function parseApiText(raw) {
  try {
    return JSON.parse(raw);
  } catch (err) {
    if (isTunnelHtml(raw)) {
      throw new Error('The network request failed.');
    }
    throw err;
  }
}

export async function getJson(path, options = {}) {
  const { text } = await fetchApiText(localUrl(path, options.game), options, path);
  const data = parseApiText(text);
  if (options.method && options.method !== 'GET' && /^\/api\/marketplace-listings(?:[?/-]|$)/.test(path)) {
    inventoryBooks.markStale();
  }
  return data;
}

/** The c1 dictionary decodes use: the bundled one, or a newer /api/dictionary. */
let c1Dictionary = C1_DICTIONARY;

/**
 * The IndexedDB code is its own chunk (it is not needed to paint), fetched as
 * soon as this module runs so it is there before the first catalogue read.
 */
let storeModule = null;
function localStore() {
  storeModule ||= import('./local-store.js').then((store) => {
    store.configureLocalStore({ dictionaryVersion: C1_DICTIONARY.version });
    return store;
  });
  return storeModule;
}
if (typeof window !== 'undefined') {
  localStore().catch(() => {});
}
const viaStore = (name) => (...args) => localStore().then((store) => store[name](...args));

function decodeApiText(text) {
  const payload = parseApiText(text);
  return isC1(payload) ? decodeC1(payload, c1Dictionary) : payload;
}

const localReader = createLocalReader({
  fetchText: (url, init) => fetchApiText(url, init),
  store: { get: viaStore('localGet'), put: viaStore('localPut'), confirm: viaStore('localConfirm'), remove: viaStore('localDelete') },
  decode: decodeApiText,
});

/**
 * A c1 document used a code this build does not know: adopt a newer
 * /api/dictionary (a stored copy first) and say whether one was found. A
 * network copy newer than anything stored empties the store: every row was
 * written under the old dictionary.
 */
async function refreshC1Dictionary() {
  const url = publicApiUrl('/api/dictionary');
  for (const fresh of [false, true]) {
    const doc = await localReader.read(url, { fresh, maxStaleMs: Infinity }).catch(() => null);
    if (doc?.tables && Number(doc.version) > Number(c1Dictionary.version)) {
      c1Dictionary = doc;
      if (fresh) {
        await viaStore('localWipe')();
        await viaStore('localPut')(url, JSON.stringify(doc));
      }
      return true;
    }
  }
  return false;
}

/**
 * Public catalogue GETs (local-read.js `localStorable`): memory, then the
 * IndexedDB store, then the network, stale-while-revalidate. Options as
 * local-read `read` (`fresh`, `onUpdate`, `prefetch`, `signal`, `priority`,
 * `maxStaleMs`). Anything else, or any request with its own method, body,
 * headers or cache mode, is a plain getJson.
 */
function getJsonLocal(path, options = {}) {
  const url = localUrl(path, options.game);
  if (!localStorable(url) || options.method || options.body || options.headers || options.cache) {
    // Not stored, but a `format=c1` answer still decodes to the default JSON.
    return getJson(path, options).then((payload) => (isC1(payload) ? decodeC1(payload, c1Dictionary) : payload));
  }
  return localReader.read(url, options).catch(async (err) => {
    if (!(err instanceof C1Error) || !(await refreshC1Dictionary())) throw err;
    return localReader.read(url, { ...options, fresh: true });
  });
}

/** Run `fn(value)` whenever a stored public read of `path` comes back changed. Returns unsubscribe. */
export function subscribeLocal(path, fn) {
  return localReader.subscribe(publicApiUrl(withGameQuery(path)), fn);
}

/**
 * On. The API sends c1 as `application/json`, so the edge compresses it like
 * any JSON: measured 2026-10-12 after brotli, search-page 6.2 → 3.6 KB, a set
 * desk 9.8 → 4.8 KB, the expansion index 24.3 → 18.1 KB, with the same
 * decode time as `JSON.parse` of the plain body and identical data.
 * (It was off while c1 went out as `application/vnd.pokoin.c1+json`, which
 * Cloudflare does not compress.)
 */
const C1_READS = true;

/**
 * Read a catalogue route in the compact `c1` encoding (C1_READS), decoded
 * back to exactly the default JSON, so callers do not change.
 * `?format=c1` rather than the Accept header: the URL is the cache key at the
 * edge. Safe either way: a plain JSON answer passes through, and a document
 * this build cannot decode (even after a dictionary refresh) is read again as
 * JSON. Decoded rows share interned objects: treat them as read-only.
 */
export async function getJsonC1(path, options = {}) {
  if (!C1_READS) {
    return getJsonLocal(path, options);
  }
  try {
    return await getJsonLocal(`${path}${path.includes('?') ? '&' : '?'}format=c1`, options);
  } catch (err) {
    if (!(err instanceof C1Error) && !(err instanceof TypeError)) throw err;
    return getJsonLocal(path, options);
  }
}

function isViteDev() {
  try {
    return Boolean(typeof import.meta !== 'undefined' && import.meta.env?.DEV);
  } catch (_) {
    return false;
  }
}

export async function fetchHome(recentIds = []) {
  // Pokemon SPA: three dedicated Rust rails (New / Best sellers / Spotlight)
  // load in parallel via fetchHomeFromLists. The Worker marketplace-home vector
  // remains a fallback when those rails are empty. Vite proxies /api to
  // api.pokoin.com, so skip the Worker hop in dev.
  // Recents attach synchronously. Missing tiles are Home's job after paint.
  if (isPokemonGame()) {
    try {
      const listed = await fetchHomeFromLists(recentIds);
      if (listed?.cards?.length || listed?.sections?.newArrivalIds?.length) {
        return listed;
      }
    } catch (err) {
      if (isOriginDownError(err, err?.status, err?.message)) {
        throw err;
      }
      /* Worker / oracle below */
    }
    if (!isViteDev()) {
      try {
        const payload = await getJson('/api/marketplace-home?v=rising-month', { cache: 'no-store' });
        if (isPublicRailsVector(payload)) {
          return attachRecentsToHome(payload, recentIds);
        }
      } catch (err) {
        if (isOriginDownError(err, err?.status, err?.message)) {
          throw err;
        }
        /* oracle below */
      }
    }
  }
  // Satellite catalogs use home-page + ?game= (withGameQuery inside getJson).
  // Stay same-origin on pokoin.com so Bot Fight clearance applies — a hard
  // api.pokoin.com hop fails fetch and paints the working page.
  const site = game();
  const payload = await getJson('/api/marketplace-home-page');
  if (!homePayloadMatchesGame(payload, site.id)) {
    throw new Error(`Marketplace home returned ${payload?.game || 'unknown'} for ${site.id}`);
  }
  if (payload?.cards?.length) {
    payload.cards = payload.cards.map((card) => applyTilePrice(card));
  }
  return attachRecentsToHome(payload, recentIds);
}

export function fetchSearch({
  query,
  offset = 0,
  limit = 48,
  productType = '',
  productSearchOnly = false,
  lang,
  printLang,
  signal,
  game: gameId,
} = {}) {
  const params = new URLSearchParams({
    query: query || '',
    limit: String(limit),
    offset: String(offset),
    includeFacets: '0',
    lang: lang || getSearchLang(),
    search_language: lang || getSearchLang(),
  });
  if (productType) {
    params.set('productType', productType);
  }
  if (productSearchOnly) {
    params.set('productSearchOnly', '1');
  }
  // printLang stays on the signature so prefetch and the results page share
  // one call. It is not sent: marketplace-search-page drops every row once
  // print_language is set, because hydrated cards come back with a blank
  // nationality and unknown is not western/japanese/chinese. The page filters
  // the unfiltered window with rowPrintBucket (search-print.js).
  void printLang;
  return getJsonC1(`/api/marketplace-search-page?${params}`, {
    signal,
    ...(gameId ? { game: gameId } : {}),
  });
}

/** Live graded native listings only — not a Meili text search for "graded". */
export async function fetchGradedCards({ limit = 48, signal } = {}) {
  const params = new URLSearchParams({
    productCategory: 'graded',
    limit: String(Math.min(240, Math.max(1, Number(limit) || 48))),
  });
  const rows = await getJsonC1(`/api/marketplace-card-versions?${params}`, { signal });
  const cards = (Array.isArray(rows) ? rows : [])
    .map(cardFromCatalogRow)
    .filter((card) => card.id);
  return { cards, hasMore: false, count: cards.length };
}

/** `kind=name` snapshot key: hex of the trimmed, lowercased name (lists.rs name_key). */
export function nameListKey(name) {
  const bytes = new TextEncoder().encode(String(name || '').trim().toLowerCase());
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

export async function fetchExactNameCards(name, {
  excludeId,
  signal,
  lang,
  limit = 96,
} = {}) {
  const query = exactNameQuery(name);
  if (!query) {
    return [];
  }
  // Every exact-name printing is prebuilt (English titles); one read. Name
  // lists are built for the Pokémon catalogue only (`build_names` runs for
  // `game == "pokemon"`, pokoin-rust/apps/api/src/lists.rs:441), so a satellite
  // TCG's card has no key that could ever answer: it goes to the live search,
  // which is what a miss does today.
  if ((!lang || lang === 'en') && isPokemonGame()) {
    const snapshot = await fetchListSnapshot('name', nameListKey(name));
    if (snapshot?.cards?.length) {
      return filterExactNameRows(snapshot.cards, name, { excludeId })
        .map(cardFromCatalogRow)
        .filter((card) => card.id);
    }
  }
  const pageSize = Math.min(96, Math.max(12, Number(limit) || 96));
  let offset = 0;
  const collected = [];
  const seen = new Set();
  for (let page = 0; page < 8; page += 1) {
    const data = await fetchSearch({
      query,
      offset,
      limit: pageSize,
      lang,
      signal,
    });
    const rows = filterExactNameRows(data?.cards || [], name, { excludeId })
      .map(cardFromCatalogRow)
      .filter((card) => card.id);
    for (const card of rows) {
      if (seen.has(String(card.id))) {
        continue;
      }
      seen.add(String(card.id));
      collected.push(card);
    }
    if (!data?.hasMore || !rows.length) {
      break;
    }
    offset += pageSize;
  }
  return collected;
}

/**
 * Every single of one species, chosen by National Dex number: the `kind=species`
 * snapshot (Rust `build_species`), which holds the printings an exact-name read
 * cannot — a hub titled "All Giratina" is 25 cards named "Giratina" and 86 cards
 * of dex 487 (Giratina V, VSTAR, EX, LV.X, the Lv. printings). The builder stores
 * the whole list under one key, so this one response is the complete species:
 * nothing here is cut at a page size.
 *
 * Rows are the same objects a `name` list carries, so `cardFromCatalogRow` reads
 * both. The hub answers with the UNION of the species list and the exact-name
 * result (species rows first, de-duplicated by card id), never with the species
 * list alone: a species snapshot is only as good as the last nightly build, so a
 * stale or partial one must not hide cards the old path showed, and a single
 * whose dex column is 0 or the sentinel never reaches a species list at all but
 * does reach a name one. Both reads run at once; one that fails or is missing
 * contributes nothing and the other answers alone, and both failing is exactly
 * today's failed name read.
 */
export async function fetchSpeciesCards(dex, { name = '', lang, signal } = {}) {
  const number = Number(dex);
  // Species snapshots are English titles, like the `name` lists; a page in
  // another title language keeps the localized live search.
  const speciesRead = Number.isInteger(number) && number > 0 && (!lang || lang === 'en')
    ? fetchListSnapshot('species', String(number), { signal })
    : Promise.resolve(null);
  // The name path keeps its own paging; its rejection is carried, not swallowed,
  // so it can still fail the page when the species list has nothing to give.
  const nameRead = fetchExactNameCards(name, { lang, signal })
    .then((cards) => ({ cards }), (error) => ({ error }));
  const [snapshot, named] = await Promise.all([speciesRead, nameRead]);
  const speciesCards = (Array.isArray(snapshot?.cards) ? snapshot.cards : [])
    .map(cardFromCatalogRow)
    .filter((card) => card.id);
  if (named.error) {
    if (speciesCards.length) {
      return speciesCards;
    }
    throw named.error;
  }
  const seen = new Set();
  const cards = [];
  for (const card of speciesCards.concat(named.cards)) {
    const id = String(card.id);
    if (seen.has(id)) {
      continue;
    }
    seen.add(id);
    cards.push(card);
  }
  return cards;
}

/** SQL-backed candidate pool for ambiguous early set prefixes. The endpoint's
 * 1,000-row bound keeps hydration finite; the shared scorer chooses the popup. */
export const fetchNamePrintings = createNamePrintingsFetcher({
  fetchRows: ({ name, lang, limit, signal }) => {
    const params = new URLSearchParams({ query: name, limit: String(limit),
      productType: 'card', search_language: lang });
    return getJsonC1(`/api/marketplace-card-versions?${params}`, { signal });
  },
  mapCard: cardFromCatalogRow,
});

export function fetchSuggest(query, {
  limit = 20,
  signal,
  lang,
  printLang,
  match,
  hydrate = false,
  offset = 0,
  progressive = false,
} = {}) {
  const params = new URLSearchParams({
    q: query || '',
    limit: String(limit),
    search_language: lang || getSearchLang(),
    // Candidate hydration must precede the authoritative local print filter.
    // Old Meili documents can lack the indexed bucket even when the expansion
    // nationality is known, so filtering that index silently loses printings.
    print_language: 'all',
  });
  void printLang;
  if (hydrate) params.set('hydrate', '1');
  if (progressive) params.set('progressive', '1');
  if (offset > 0) params.set('offset', String(offset));
  // Corrected semantic lookups require every token to hit server-side so a
  // resolver anchor cannot silently vanish (default Meili "last" relaxes).
  if (match === 'all') {
    params.set('match', 'all');
  }
  return getJsonC1(`/api/marketplace-suggest?${params}`, { signal });
}

const SEARCH_WARMUP_TTL_MS = 5 * 60 * 1000;
let searchWarmupAt = 0;
let searchWarmupTimer = 0;

/**
 * After marketplace home paints: wake the typeahead path so the first keystroke
 * is not a cold Meili/TLS hit. Same idea as Flutter `_ensureFirstCharWarmup`.
 * Token-predict warmup is Pokemon-only (name-token table). Best-effort; never
 * throws into UI. `engine: false` warms only the network (the Solid app loads
 * the suggest engine on search intent, not on idle after the first paint).
 */
export function warmupSearchBar({ engine = true } = {}) {
  if (typeof window === 'undefined') {
    return;
  }
  if (Date.now() - searchWarmupAt < SEARCH_WARMUP_TTL_MS) {
    return;
  }
  if (searchWarmupTimer) {
    return;
  }
  const run = () => {
    searchWarmupTimer = 0;
    searchWarmupAt = Date.now();
    const lang = getSearchLang();
    // The suggest engine (ranker + 10k-name catalog) loads here, on idle after
    // the first paint, not with api.js: pages that never type do not pay for it.
    Promise.all([fetchSuggest('m', { limit: 4, lang }), engine ? import('./suggest-live.js') : null])
      .then(([data, live]) => {
        if (!live) {
          return;
        }
        live.rememberSuggestGroups(data.groups);
        preloadSuggestThumbs(collectPrintingThumbUrls(data.groups, (printing) => (
          imageSrc(cardFromAutocomplete(printing), 'suggest')
        )));
      })
      .catch(() => {});
    if (isPokemonGame()) {
      getJson(`/api/searchbar-token-predict?warmup=1&limit=1&search_language=${encodeURIComponent(lang)}`).catch(() => {});
    }
  };
  if (typeof window.requestIdleCallback === 'function') {
    searchWarmupTimer = window.requestIdleCallback(run, { timeout: 800 });
    return;
  }
  searchWarmupTimer = window.setTimeout(run, 0);
}

const cardCache = new Map();
const cardInflight = new Map();

function cardCacheKey(cardId, lang = 'en', gameId = game().id) {
  return `${String(gameId || game().id)}:${String(lang || 'en')}:${String(cardId)}`;
}

function rememberMap(map, key, value, max) {
  map.delete(key);
  map.set(key, value);
  while (map.size > max) {
    map.delete(map.keys().next().value);
  }
}

export function peekCard(cardId, { lang = 'en' } = {}) {
  const key = cardCacheKey(cardId, lang);
  if (cardCache.has(key)) {
    return cardCache.get(key);
  }
  const stored = peekStoredCardPage(cardId, { lang });
  if (stored) {
    rememberMap(cardCache, key, stored, 24);
    return stored;
  }
  return null;
}

const canonicalPathCache = new Map();
const canonicalPathInflight = new Map();
// An alias read is kept apart from the maps above: `peekCanonicalPath(oldId)` and every
// default caller must never hand out another card's path.
const movedPathCache = new Map();
const movedPathInflight = new Map();

function canonicalPathKey(cardId, lang = 'en') {
  return cardCacheKey(cardId, lang);
}

export function peekCanonicalPath(cardId, { lang = 'en' } = {}) {
  const cached = peekCard(cardId, { lang });
  const fromCard = cached?.card?.canonicalPath || cached?.card?.canonical_path || cached?.canonicalPath;
  if (fromCard) {
    return fromCard;
  }
  return canonicalPathCache.get(canonicalPathKey(cardId, lang)) || '';
}

/**
 * The desk path of a card. The strict read (every existing caller) refuses an answer
 * that names another card than the id it was asked for: `card_identity_mismatch`, and
 * nothing cached.
 * `moved: true` is the desk's 404 read only. `marketplace-card-url` answers the id a
 * card has now, so an id the catalog moved comes back naming a newer card (card_url.rs
 * joins on ct_id and public_number too); this variant accepts that, requires the path to
 * carry the id the answer names, and caches it only in its own map.
 */
export function fetchCanonicalPath(cardId, { lang = 'en', moved = false } = {}) {
  const id = String(cardId || '');
  const key = canonicalPathKey(id, lang);
  const cache = moved ? movedPathCache : canonicalPathCache;
  const inflight = moved ? movedPathInflight : canonicalPathInflight;
  const known = moved ? (cache.get(key) || '') : peekCanonicalPath(id, { lang });
  if (known) {
    return Promise.resolve(known);
  }
  if (inflight.has(key)) {
    return inflight.get(key);
  }
  const params = new URLSearchParams({ cardId: id });
  if (lang) {
    params.set('language', lang);
  }
  const pending = getJson(`/api/marketplace-card-url?${params}`).then((data) => {
    const path = data?.canonicalPath || data?.canonical_path || '';
    const announced = String(data?.cardId || data?.card_id || id);
    if (path) assertCardPageIdentity(moved ? announced : id, { card: { id: announced }, game: data?.game, canonicalPath: path }, { gameId: game().id });
    if (path) {
      rememberMap(cache, key, path, 48);
    }
    inflight.delete(key);
    return path;
  }, (err) => {
    inflight.delete(key);
    throw err;
  });
  inflight.set(key, pending);
  return pending;
}

export function fetchCardSales(cardId, {
  condition,
  language,
  reverse,
  firstEdition,
  graded,
  slices,
  signal,
} = {}) {
  const id = String(cardId || '').trim();
  if (!/^\d+$/.test(id)) {
    return Promise.resolve({
      rows: [],
      slices: [],
      series: { days: [], change24hPct: null },
      filters: {
        conditions: [], languages: [], reverse: [], firstEdition: [], graded: [],
      },
      slice: {
        condition: null, language: null, reverse: null, firstEdition: null, graded: null,
      },
    });
  }
  const params = new URLSearchParams({ cardId: id });
  if (slices === true || slices === '1') {
    params.set('slices', '1');
    return getJson(`/api/marketplace-card-sales?${params}`, { signal });
  }
  if (condition) {
    params.set('condition', condition);
  }
  if (language) {
    params.set('language', language);
  }
  if (reverse === true || reverse === false || reverse === '0' || reverse === '1') {
    params.set('reverse', reverse === true || reverse === '1' ? '1' : '0');
  }
  if (firstEdition === true || firstEdition === '1') {
    params.set('firstEdition', '1');
  }
  if (graded === true || graded === '1') {
    params.set('graded', '1');
  }
  return getJson(`/api/marketplace-card-sales?${params}`, { signal });
}

/** Tile / versions last-median: one read of the stored daily medians
 * (marketplace_card_daily_median, the card-sales series' last day). Falls back
 * to one card-sales request per card only when that route is unavailable. */
export async function fetchLastMedianPknMap(cardIds) {
  const all = [...new Set((cardIds || []).map((id) => String(id || '').trim()).filter((id) => /^\d+$/.test(id)))].slice(0, 500);
  if (!all.length) {
    return {};
  }
  try {
    const data = await getJson(`/api/marketplace-daily-medians?ids=${all.join(',')}`);
    if (data?.medians && typeof data.medians === 'object') {
      const byId = {};
      for (const [id, value] of Object.entries(data.medians)) {
        const pkn = Number(value);
        if (Number.isFinite(pkn) && pkn > 0) {
          byId[id] = pkn;
        }
      }
      return byId;
    }
  } catch (_) {
    /* older API: per-card fallback below */
  }
  const ids = all.slice(0, 48);
  const pairs = await Promise.all(ids.map(async (id) => {
    try {
      const data = await fetchCardSales(id);
      return [id, lastMedianFromSales(data)];
    } catch (_) {
      return [id, null];
    }
  }));
  const byId = {};
  for (const [id, pkn] of pairs) {
    if (pkn > 0) {
      byId[id] = pkn;
    }
  }
  return byId;
}

/** Batch cheapest listed PKN per card id (marketplace-card-cheapest-price). */
export async function fetchCheapestPricePknMap(cardIds, { strict = false } = {}) {
  const ids = [...new Set((cardIds || []).map((id) => String(id || '').trim()).filter((id) => /^\d+$/.test(id)))].slice(0, 50);
  if (!ids.length) {
    return {};
  }
  try {
    const data = await getJson(`/api/marketplace-card-cheapest-price?cardIds=${ids.join(',')}`);
    const byId = {};
    for (const row of data?.prices || []) {
      const id = String(row?.cardId || row?.card_id || '').trim();
      const pkn = Number(row?.pricePkn ?? row?.price);
      if (/^\d+$/.test(id) && Number.isFinite(pkn) && pkn > 0) {
        byId[id] = pkn;
      }
    }
    return byId;
  } catch (err) {
    // strict: a failed read is not "no listing"; the caller retries it.
    if (strict) throw err;
    return {};
  }
}

export async function fillMissingLastMedianPrices(cards) {
  const ids = idsMissingTilePrice(cards);
  if (!ids.length) {
    return cards || [];
  }
  const medians = await fetchLastMedianPknMap(ids);
  if (!Object.keys(medians).length) {
    return cards || [];
  }
  return applyLastMedianPrices(cards, medians);
}

export async function overlayCatalogTilePrices(cards) {
  const ids = idsMissingTilePrice(cards);
  if (!ids.length) {
    return cards || [];
  }
  const wanted = ids.slice(0, 48);
  let rows = [];
  try {
    const body = await getJson(`/api/marketplace-card-tiles?ids=${wanted.join(',')}`);
    rows = Array.isArray(body?.cards) ? body.cards : [];
  } catch (_) {
    return cards || [];
  }
  const medians = {};
  for (const row of rows) {
    const priced = applyTilePrice(cardFromCatalogRow(row));
    const pkn = tilePricePkn(priced);
    if (pkn != null) {
      medians[String(priced.id)] = pkn;
    }
  }
  if (!Object.keys(medians).length) {
    return cards || [];
  }
  return applyLastMedianPrices(cards, medians);
}

export async function fillMissingTilePrices(cards) {
  const fromTiles = await overlayCatalogTilePrices(cards);
  return fillMissingLastMedianPrices(fromTiles);
}

/**
 * Page caches (cards, sets, artists) may hold a stored copy older than
 * FRESH_MS: a prefetch puts it there so the page's synchronous peek paints at
 * once. The page's own fetch then asks the network and resolves with the
 * answer, so the view updates in place without subscribing.
 */
const storedCopies = new WeakMap();

function markStored(value, url) {
  if (value && typeof value === 'object' && !localReader.fresh(url)) {
    storedCopies.set(value, url);
  }
  return value;
}

function cachedFresh(value) {
  const url = storedCopies.get(value);
  return !url || localReader.fresh(url);
}

/** How old a stored copy a read may show before the network answers. */
function staleLimit({ onUpdate, prefetch } = {}) {
  return onUpdate || prefetch ? MAX_STALE_MS : FRESH_MS;
}

function localUrl(path, gameId) {
  return publicApiUrl(gameId ? withGameQueryFor(path, gameId) : withGameQuery(path));
}

/** A card-page payload into the desk caches: arrows, memory, and (desk reads) the sync localStorage copy. */
function acceptCardPage(cardId, data, { lang, persist, gameId }) {
  const catalogGame = gameId || game().id;
  assertCardPageIdentity(cardId, data, { gameId: catalogGame });
  // Every card page (prefetches included) widens the arrow cache.
  if (hasNeighborArrows(data?.neighbors)) {
    rememberNeighbors(data.card || { id: cardId }, data.neighbors);
  }
  let next = data;
  if (!hasNeighborArrows(data?.neighbors)) {
    const peeked = peekNeighbors(cardId);
    if (hasNeighborArrows(peeked)) {
      next = { ...data, neighbors: peeked };
    }
  }
  rememberMap(cardCache, cardCacheKey(cardId, lang, catalogGame), next, 24);
  if (persist) {
    rememberStoredCardPage(cardId, next, { lang, gameId: catalogGame });
  }
  return next;
}

/**
 * `fresh` reads the network (the desk does when it painted from a peek).
 * `prefetch` warms the caches at low cost: a stored copy of any age is kept,
 * nothing goes to localStorage, and `signal` may abort it. `onUpdate` hears a
 * newer page when a stored copy shown first is revalidated. Such a read never
 * waits on a plain one in flight (the route preload, which may not show an old
 * copy): it takes the stored copy, and local-read joins that request.
 */
export function fetchCard(cardId, {
  lang = 'en',
  slug = '',
  includeOffers = false,
  fresh = false,
  prefetch = false,
  signal,
  priority,
  onUpdate,
  game: gameId,
} = {}) {
  const catalogGame = gameId || game().id;
  const key = cardCacheKey(cardId, lang, catalogGame);
  const scoped = gameId ? { game: gameId } : {};
  const params = new URLSearchParams({ cardId: String(cardId) });
  if (lang) {
    params.set('lang', lang);
  }
  if (slug) {
    params.set('slug', slug);
  }
  if (includeOffers) {
    params.set('includeOffers', '1');
    // Live offers: never cached or stored.
    return getJson(`/api/marketplace-card-page?${params}`, scoped).then((data) => {
      assertCardPageIdentity(cardId, data, { gameId: catalogGame });
      if (hasNeighborArrows(data?.neighbors)) {
        rememberNeighbors(data.card || { id: cardId }, data.neighbors);
      }
      return data;
    });
  }
  const hit = cardCache.get(key);
  if (!fresh && hit && (prefetch || cachedFresh(hit))) {
    return Promise.resolve(hit);
  }
  if (!fresh && !prefetch && !onUpdate && cardInflight.has(key)) {
    return cardInflight.get(key);
  }
  const path = `/api/marketplace-card-page?${params}`;
  const url = localUrl(path, gameId);
  const persist = !prefetch;
  const pending = getJsonLocal(path, {
    ...scoped,
    fresh,
    prefetch,
    signal,
    priority,
    maxStaleMs: staleLimit({ onUpdate, prefetch }),
    onUpdate: (data) => {
      try {
        const next = acceptCardPage(cardId, data, { lang, persist, gameId: catalogGame });
        onUpdate?.(next);
      } catch (_) {
        /* a mismatched revalidation keeps the page it has */
      }
    },
  }).then((data) => markStored(acceptCardPage(cardId, data, {
    lang,
    gameId: catalogGame,
    // localStorage keeps network copies only: an old stored one would get a new TTL.
    persist: persist && localReader.fresh(url),
  }), url));
  // A plain read never adopts an onUpdate one: it may answer with a copy older than FRESH_MS.
  if (prefetch || (onUpdate && !fresh)) {
    return pending;
  }
  const settled = pending.finally(() => { cardInflight.delete(key); });
  cardInflight.set(key, settled);
  return settled;
}

export function fetchVersionSet(cardId, { onUpdate, prefetch = false, signal, priority } = {}) {
  const id = String(cardId || '').trim();
  if (!id) {
    return Promise.reject(new Error('cardId is required.'));
  }
  return getJsonLocal(`/api/marketplace-version-set?cardId=${encodeURIComponent(id)}`, {
    onUpdate, prefetch, signal, priority,
  });
}

export {
  dropListing,
  invalidateListings,
  mergeCreatedListing,
  omitListings,
  peekHasListingRows,
  peekListings,
  rememberCreatedListing,
};

/**
 * `fresh` skips the cache. `maxAgeMs` relaxes that for a desk mount: a request
 * already in flight, or rows fetched within that window (the hover / intent
 * prefetch), are the fresh read, so the mount does not fetch them again.
 */
export function fetchListings(cardId, { limit = 40, fresh = false, maxAgeMs = 0, signal } = {}) {
  const id = String(cardId || '');
  if (fresh && maxAgeMs > 0) {
    const inflight = listingsInflightFor(id);
    if (inflight) {
      return inflight;
    }
    if (listingsAgeMs(id) <= maxAgeMs) {
      return Promise.resolve(peekListings(id));
    }
  }
  if (!fresh) {
    const cached = peekListings(id);
    if (cached) {
      return Promise.resolve(cached);
    }
    const inflight = listingsInflightFor(id);
    if (inflight) {
      return inflight;
    }
  }
  const epoch = listingsFetchEpoch(id);
  // Shop is native Pokoin listings only — never CardTrader live/pknreserve.
  const params = new URLSearchParams({
    cardId: id,
    nativeOnly: '1',
    limit: String(limit),
  });
  if (fresh) {
    params.set('_', String(Date.now()));
  }
  const pending = getJson(`/api/marketplace-listings?${params}`, {
    cache: 'no-store',
    signal,
  }).then((data) => {
    const kept = rememberListings(id, data, epoch);
    clearListingsInflight(id);
    return kept;
  }, (err) => {
    if (listingsFetchEpoch(id) === epoch) {
      clearListingsInflight(id);
    }
    throw err;
  });
  setListingsInflight(id, pending);
  return pending;
}

/**
 * One listing send. `submission` is the caller's submission-key holder
 * (`listing-submission.js`): its key goes into the body, and the holder is settled
 * only by an answer that spends it, so a send whose answer never arrived is
 * repeated under the same key and makes one listing. No key is sent without a
 * holder, nor by one that cannot make a key: an empty `submissionKey` never goes
 * out. The failure keeps `code` and `listingId` beside the `status` and
 * `body` every API error carries, so a caller reads them without reaching into
 * the body.
 */
export function createListing(body, token, submission) {
  const submissionKey = submission?.key() || '';
  const payload = submissionKey ? { ...body, submissionKey } : body;
  return getJson('/api/marketplace-listings', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(payload),
  }).then((data) => {
    submission?.settle();
    return data;
  }, (err) => {
    err.code = err?.body?.code || '';
    err.listingId = err?.body?.listingId ?? '';
    // Only the two 409s that name the listing this key made settle it; a lost
    // answer, a 5xx and every other 4xx leave the key on the next send.
    if (submission && settlesSubmissionKey(err)) submission.settle();
    throw err;
  });
}

/** CardTrader 1-Day Ready inventory for the dashboard (assets, never listings). */
export function fetchCardTraderAssets(token) {
  return getJson('/api/cardtrader-assets', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** Stored collection-value days. The server prices the pile once per UTC day. */
export function fetchPortfolioHistory(token) {
  return getJson('/api/marketplace-portfolio-history', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/**
 * The seller's custom collections: saved lists, their segment defs and their
 * per-day values. Same answer from all three calls, so a save or a delete
 * replaces the state instead of asking for it again.
 */
export function fetchPortfolioCollections(token) {
  return getJson('/api/marketplace-portfolio-collections', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** `{ id?, name, items }` from `saveBody`; the id comes back in `saved`. */
export function savePortfolioCollection(token, body) {
  return getJson('/api/marketplace-portfolio-collections?action=save', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
    cache: 'no-store',
  });
}

export function deletePortfolioCollection(token, id) {
  return getJson('/api/marketplace-portfolio-collections?action=delete', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ id }),
    cache: 'no-store',
  });
}

/**
 * Dashboard top movers: the seller's own printings that moved most inside the
 * chart's window. `days` is that window in days, or "max".
 */
export function fetchPortfolioMovers(token, days) {
  const query = days === undefined || days === null || days === '' ? '' : `?days=${days}`;
  return getJson(`/api/marketplace-portfolio-movers${query}`, {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** Associate desk: role, campaign window, and live royalty earnings. */
export function fetchAssociateSummary(token) {
  return getJson('/api/marketplace-associate', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** Invite & Earn + Ambassador progress for the signed-in user (settles owed rewards). */
export function fetchReferral(token) {
  return getJson('/api/marketplace-referral', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** Attach this new account to the collector who invited it. */
export function claimReferral(token, code) {
  return getJson('/api/marketplace-referral', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ action: 'claim', code }),
  });
}

/** `{ status, running, phase, sync }`. An API without `status` on the sync read gets it from cardtrader-status. */
export async function fetchCardTraderStatus(token) {
  const readStatus = () => getJson('/api/cardtrader-status', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
  let data;
  try {
    data = await getJson('/api/cardtrader-sync', {
      headers: {
        Authorization: `Bearer ${token}`,
      },
      cache: 'no-store',
    });
  } catch (_) {
    return { status: await readStatus() };
  }
  if (data && typeof data === 'object' && !data.status) {
    return { ...data, status: await readStatus() };
  }
  return data;
}

export function connectCardTrader(token, cardTraderToken) {
  return getJson('/api/cardtrader-connect', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ token: String(cardTraderToken || '').trim() }),
  });
}

/** The seller's live API tokens (Card Rails and other inventory apps). */
export function fetchSellerApiGrants(token) {
  return getJson('/api/seller-api-grants', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** `{ action: 'create' | 'revoke' | 'webhook' | 'test', … }` on the seller's API tokens. */
export function sellerApiGrantAction(token, body) {
  return getJson('/api/seller-api-grants', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body || {}),
  });
}

/**
 * CardTrader Zero picking list (weekly merged shipment + Zero sales waiting
 * for the next merge). `powerTools: false` answers without the Power Tools
 * overlay (fast first paint); `refresh: true` skips the server's 60 s cache.
 */
export function fetchCardTraderZero(token, { powerTools = true, refresh = false } = {}) {
  const params = new URLSearchParams();
  if (!powerTools) params.set('powertools', '0');
  if (refresh) params.set('refresh', '1');
  const query = params.toString();
  return getJson(`/api/cardtrader-zero${query ? `?${query}` : ''}`, {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/**
 * Zero picking state, server side. A pick moves inventory:
 * `{ orderId, itemId, lineKey, listingId, allocatedListingId, quantity, action: 'pick' | 'undo' }`
 * → `{ ok, pick, listings, inventory }`. Issues: `{ orderId, lineKey, issue }`.
 */
export function saveCardTraderZeroPick(token, body) {
  return getJson('/api/cardtrader-zero-pick', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/** `{ fields, smartLocations }` or `{ reset: true }`: the seller's Zero picking sort, saved on Pokoin only. */
export function saveCardTraderZeroSort(token, body) {
  return getJson('/api/cardtrader-zero-sort', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/**
 * Power Tools write (user-triggered only): `{ orderId, listId, sequence, dryRun?, expectCount }`.
 * Dry run → `{ dryRun, before, items }`; real → `{ before, after, applied }`.
 */
export function pushCardTraderZeroPtSort(token, body) {
  return getJson('/api/cardtrader-zero-pt-sort', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/** The seller's picked Zero copies (newest first): `{ rows }`. */
export function fetchCardTraderZeroPicked(token) {
  return getJson('/api/cardtrader-zero-picked', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

export function fetchPowerToolsStatus(token) {
  return getJson('/api/powertools-connect', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

/** `{ email, password }` or `{ session }` (the Power Tools jwt cookie). Only the session is kept. */
export function connectPowerTools(token, body) {
  return getJson('/api/powertools-connect', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body || {}),
  });
}

export function disconnectPowerTools(token) {
  return getJson('/api/powertools-connect', {
    method: 'DELETE',
    headers: {
      Authorization: `Bearer ${token}`,
    },
  });
}

export function askPoko(bearer, message, sessionId) {
  return getJson('/api/pokoin-assistant', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${bearer}`,
    },
    body: JSON.stringify({ message: String(message || '').slice(0, 2000), sessionId: String(sessionId || '') }),
  });
}

export function pokoConnectAction(bearer, body) {
  // Status, a fresh link code and unlink are all safe to send twice.
  return getJson('/api/poko-connect', {
    method: 'POST',
    retry: true,
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${bearer}`,
    },
    body: JSON.stringify(body),
  });
}

/** Sign in with Pokoin for Card Rails: mint the one-time code (/connect/cardrails consent tap). */
export function cardRailsAuthorize(bearer, body) {
  return getJson('/api/cardrails-authorize', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${bearer}`,
    },
    body: JSON.stringify(body),
  });
}

export function disconnectCardTrader(token) {
  return getJson('/api/cardtrader-disconnect', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: '{}',
  });
}

export function syncCardTraderInventory(token, options = {}) {
  const body = {};
  if (options.previewGames) body.previewGames = true;
  if (options.powerToolsCsv && typeof options.powerToolsCsv === 'object') {
    body.powerToolsCsv = options.powerToolsCsv;
  }
  if (options.stackSize != null) body.stackSize = options.stackSize;
  if (options.numberedInStack === true) body.numberedInStack = true;
  if (options.locationParse) body.locationParse = options.locationParse;
  if (options.previewPowerTools) body.previewPowerTools = true;
  if (options.powerToolsRecognizedOnly === true) body.powerToolsRecognizedOnly = true;
  if (options.priceMode) body.priceMode = options.priceMode;
  // Inventory link: ct_to_pokoin | pokoin_to_ct | both (stored, then synced).
  if (options.direction) body.direction = options.direction;
  return getJson('/api/cardtrader-sync', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/** Wipe every Pokoin listing for the signed-in seller (all TCGs). Requires confirm phrase. */
export function wipeSellerInventory(token, { confirm } = {}) {
  return getJson('/api/cardtrader-clean-listings', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({
      scope: 'all',
      confirm: String(confirm || ''),
    }),
  });
}

export function fetchCardTraderSyncStatus(token) {
  return getJson('/api/cardtrader-sync', {
    headers: {
      Authorization: `Bearer ${token}`,
    },
    cache: 'no-store',
  });
}

export function cancelListing(listingId, token, sellerUid) {
  const id = String(listingId || '');
  const params = new URLSearchParams({ id });
  return getJson(`/api/marketplace-listings?${params}`, {
    method: 'PATCH',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({
      sellerUid,
      status: 'inactive',
    }),
  });
}

export function updateListing(listingId, body, token) {
  const id = String(listingId || '');
  const params = new URLSearchParams({ id });
  return getJson(`/api/marketplace-listings?${params}`, {
    method: 'PATCH',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body || {}),
  });
}

export function postWatchlist(cardId, action) {
  const id = Number(cardId);
  if (!Number.isSafeInteger(id) || id <= 0) {
    return;
  }
  fetch(publicApiUrl('/api/marketplace-watchlist'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      cardId: id,
      action: action === 'add' ? 'add' : 'remove',
    }),
    keepalive: true,
  }).catch(() => {});
}

export function artistHref(name, lang = 'en', filter = '') {
  const slug = artistSlug(name);
  const language = String(lang || 'en').toLowerCase() || 'en';
  const extra = String(filter || '').replace(/^\/+|\/+$/g, '');
  if (!slug) {
    return '';
  }
  return extra
    ? `/marketplace/${language}/artists/${slug}/${extra}`
    : `/marketplace/${language}/artists/${slug}`;
}

export function versionsHref(card, lang = 'en', hash = '') {
  const canonical = String(card?.canonicalPath || card?.canonical_path || '').replace(/\/$/, '');
  const id = publicCardId(card);
  const language = String(lang || card?.lang || 'en').toLowerCase() || 'en';
  const path = canonical
    ? `${canonical}/versions`
    : (id ? `/marketplace/${language}/cards/${id}/versions` : '');
  if (!path) {
    return '/marketplace';
  }
  const frag = String(hash || '').replace(/^#/, '');
  return frag ? `${path}#${frag}` : path;
}

export function cardFromCatalogRow(row = {}) {
  const id = String(row.id || row.card_id || '');
  const setName = row.set || row.set_name || row.expansion_name || '';
  const number = row.number || row.card_number || row.expansion_number || row.product_variant || '';
  const image = ownCatalogImage({
    ...row,
    id,
    name: row.name || '',
    canonicalPath: row.canonicalPath || row.canonical_path || '',
  }, preferFullImage(
    row.gridImageUrl
    || row.heroImageUrl
    || row.cdn_image_url
    || row.image_url
    || row.imageUrl
    || row.cdnImageUrl
    || '',
  ));
  const path = row.canonicalPath || row.canonical_path || '';
  return applyTilePrice({
    ...row,
    id,
    card_id: id,
    name: sanitizeCardName(row.name || ''),
    set: setName,
    set_name: setName,
    number,
    rarity: row.rarity || '',
    rarityKind: ['rainbow', 'gold', 'ghost'].includes(String(row.rarityKind || row.rarity_kind || '').toLowerCase())
      ? String(row.rarityKind || row.rarity_kind || '').toLowerCase()
      : '',
    productType: row.product_type || row.productType || 'card',
    itemKind: row.item_kind || row.itemKind || 'single',
    canonicalPath: path,
    canonical_path: path,
    artist: row.artist || row.illustrator || '',
    illustrator: row.illustrator || row.artist || '',
    nationality: row.nationality || expansionNationality(setName) || '',
    trainerName: row.trainer_name || row.trainerName || '',
    gridImageUrl: image,
    heroImageUrl: preferFullImage(row.heroImageUrl || image),
    imageUrl: image,
    emoji: row.emoji || row.cardIdentityEmoji || '',
    artShade: row.artShade || row.art_shade || '',
    artLayout: row.artLayout || row.art_layout || '',
    version: row.version || row.version_set || '',
    pokedexNum: Number(row.pokedex_num || row.pokedexNum) || 0,
    expansionSort: Number(row.expansion_sort || row.expansionSort) || 0,
    collectorSort: Number(row.collector_sort || row.collectorSort) || 0,
    setOrder: Number(row.set_order || row.setOrder) || 0,
    artworkClusterSort: Number(row.artwork_cluster_sort || row.artworkClusterSort) || 0,
    pokedexSort: Number(row.pokedex_sort || row.pokedexSort) || 0,
    price: row.price || row.lowest_price_pkn || null,
    isMarketAvailable: row.isMarketAvailable === true || row.inStock === true,
    inStock: row.isMarketAvailable === true || row.inStock === true,
  });
}

const artistPageCache = new Map();
const artistPageInflight = new Map();
let artistSummariesCache = null;

function artistPageKey(slug, limit, gameId = '') {
  const base = `${String(slug || '').trim().toLowerCase()}:${Number(limit) || 0}`;
  const id = String(gameId || '').trim();
  return id ? `${id}:${base}` : base;
}

export function peekArtist(slug, limit = 5000) {
  return artistPageCache.get(artistPageKey(slug, limit)) || null;
}

/**
 * An artist's cards; `limit >= 1000` reads its list snapshot local-first.
 * With `onUpdate` a stored snapshot of any age answers at once and the
 * revalidated one arrives through it; like fetchCard, such a read neither
 * adopts nor is adopted by a plain read in flight.
 */
export function fetchArtist(slug, { limit = 240, onUpdate, prefetch = false, signal, game: gameId } = {}) {
  const key = artistPageKey(slug, limit, gameId);
  const scoped = gameId ? { game: gameId } : {};
  const hit = artistPageCache.get(key);
  if (hit && (prefetch || cachedFresh(hit))) {
    return Promise.resolve(hit);
  }
  if (!prefetch && !onUpdate && artistPageInflight.has(key)) {
    return artistPageInflight.get(key);
  }
  const params = new URLSearchParams({
    artistSlug: String(slug || ''),
    limit: String(limit),
    // Slim tiles payload (artist/profile served once). Legacy handlers
    // ignore the param and answer with the full shape, so this is safe
    // to send before the API ships.
    tiles: '1',
  });
  const remember = (data) => {
    const mapped = {
      ...data,
      cards: (data.cards || []).map(cardFromCatalogRow).filter((card) => card.id),
    };
    artistPageCache.delete(key);
    artistPageCache.set(key, mapped);
    while (artistPageCache.size > 8) {
      artistPageCache.delete(artistPageCache.keys().next().value);
    }
    return mapped;
  };
  // The whole artist (no cap) comes from its snapshot; the live route is the fallback.
  const fromSnapshot = limit >= 1000
    ? fetchListSnapshot('artist', slug, {
      ...scoped,
      prefetch,
      signal,
      maxStaleMs: staleLimit({ onUpdate, prefetch }),
      onUpdate: (snapshot) => {
        if (snapshot?.cards?.length) onUpdate?.(remember(snapshot));
      },
    }).then((snapshot) => (snapshot?.cards?.length
      ? markStored(remember(snapshot), localUrl(listSnapshotPath('artist', slug), gameId))
      : null))
    : Promise.resolve(null);
  if (limit >= 5000) {
    params.set('limit', '20000');
  }
  const pending = fromSnapshot.then((mapped) => mapped
    || (prefetch ? null : getJsonC1(`/api/marketplace-artist-cards?${params}`, { signal, ...scoped }).then(remember)));
  if (prefetch || onUpdate) {
    return pending;
  }
  const tracked = pending.finally(() => {
    artistPageInflight.delete(key);
  });
  artistPageInflight.set(key, tracked);
  return tracked;
}

/** Artist index (names, counts, covers; no prices): a stored copy answers at once. */
export function fetchArtistSummaries({ limit = 1000, onUpdate } = {}) {
  if (artistSummariesCache) {
    return Promise.resolve(artistSummariesCache);
  }
  const params = new URLSearchParams({
    summaries: '1',
    limit: String(limit),
  });
  return getJsonC1(`/api/marketplace-artist-cards?${params}`, {
    maxStaleMs: MAX_STALE_MS,
    onUpdate: (data) => {
      artistSummariesCache = data;
      onUpdate?.(data);
    },
  }).then((data) => {
    artistSummariesCache = data;
    return data;
  });
}

export function resetArtistCacheForTests() {
  artistPageCache.clear();
  artistPageInflight.clear();
  artistSummariesCache = null;
}

/**
 * Set index: names and counts, no prices, so a stored copy of any age answers
 * at once and is revalidated behind it (`onUpdate`). The set_index rail held
 * 80 sets on 2026-10-11, fewer than any caller asks for (500 / 2000), so it is
 * only the fallback now instead of a round trip before every index read.
 */
export async function fetchExpansions({ limit = 500, onUpdate } = {}) {
  const cap = Number(limit) || 500;
  try {
    return await getJsonC1(`/api/marketplace-expansion-page?limit=${encodeURIComponent(String(cap))}`, {
      maxStaleMs: MAX_STALE_MS,
      onUpdate,
    });
  } catch (err) {
    const cached = await fetchSetIndexFromLists().catch(() => null);
    if (cached?.expansions?.length) {
      return { ...cached, expansions: cached.expansions.slice(0, cap) };
    }
    throw err;
  }
}

export function clearWatchlist() {
  localStorage.setItem(WATCH_KEY, '[]');
}

export async function hydrateWatchlist() {
  const ids = readWatchlistIds();
  const tiles = await fetchCardTiles(ids).catch(() => []);
  const have = new Set(tiles.map((card) => String(card.id || card.card_id || '')));
  const missing = ids.filter((id) => !have.has(String(id)));
  const extras = await Promise.all(missing.map((id) => (
    fetchCard(id).then((data) => data?.card || null).catch(() => null)
  )));
  const cards = [...tiles, ...extras.filter(Boolean)].map(cardFromCatalogRow);
  const byId = new Map(cards.map((card) => [String(card.id), card]));
  return ids.map((id) => byId.get(String(id))).filter(Boolean);
}

const expansionCache = new Map();
const expansionInflight = new Map();
/**
 * API max is 400. A normal set fits in that one page (Surging Sparks is 252),
 * so the desk can paint after a single round trip. A short page ends the walk.
 * A full page still asks for the next: an old server reported hasMore=false at 64.
 */
export const EXPANSION_PAGE = 400;

function expansionCacheKey({ slug = '', expansionName = '', limit = 48, offset = 0, game: gameId = '' } = {}) {
  const identity = { slug, expansionName, limit: Number(limit), offset: Number(offset) };
  if (gameId) identity.game = gameId;
  return JSON.stringify(identity);
}

export function peekExpansion(opts = {}) {
  return expansionCache.get(expansionCacheKey(opts)) || null;
}

const printNationalityCache = new Map();
const printNationalityInflight = new Map();
// A set's print nationality never changes: kept in localStorage so a desk
// reload paints the right language and flag in its first frame.
const PRINT_NATIONALITY_KEY = 'pokoin.printNationality.v1';
let storedNationalities = null;
function nationalityStore() {
  if (storedNationalities) return storedNationalities;
  try {
    const saved = JSON.parse(globalThis.localStorage?.getItem(PRINT_NATIONALITY_KEY) || '{}');
    storedNationalities = saved && typeof saved === 'object' && !Array.isArray(saved) ? saved : {};
  } catch {
    storedNationalities = {};
  }
  return storedNationalities;
}
function storeNationality(slug, value) {
  if (!value) return;
  const all = nationalityStore();
  if (all[slug] === value) return;
  all[slug] = value;
  const keys = Object.keys(all);
  if (keys.length > 2000) delete all[keys[0]];
  try {
    globalThis.localStorage?.setItem(PRINT_NATIONALITY_KEY, JSON.stringify(all));
  } catch {
    /* quota / private mode */
  }
}

/** The print nationality already known on this browser, synchronously ('' when not). */
export function peekPrintNationality(slug) {
  const key = String(slug || '').trim();
  if (!key) return '';
  if (printNationalityCache.has(key)) return printNationalityCache.get(key);
  return String(nationalityStore()[key] || '');
}

/** Expansion nationality for the card desk. Cards themselves often omit the field. */
export function fetchPrintNationality(slug) {
  const key = String(slug || '').trim();
  if (!key) {
    return Promise.resolve('');
  }
  if (printNationalityCache.has(key)) {
    return Promise.resolve(printNationalityCache.get(key));
  }
  const known = String(nationalityStore()[key] || '');
  if (known) {
    printNationalityCache.set(key, known);
    return Promise.resolve(known);
  }
  const peeked = peekExpansion({ slug: key, limit: EXPANSION_PAGE, offset: 0 });
  const fromPeek = String(peeked?.expansion?.nationality || '').trim();
  if (fromPeek) {
    printNationalityCache.set(key, fromPeek);
    return Promise.resolve(fromPeek);
  }
  if (printNationalityInflight.has(key)) {
    return printNationalityInflight.get(key);
  }
  const params = new URLSearchParams({ slug: key, limit: '1' });
  // A set's print nationality never changes: any stored copy will do.
  const pending = getJsonC1(`/api/marketplace-expansion-page?${params}`, { maxStaleMs: MAX_STALE_MS })
    .then((data) => {
      const value = String(data?.expansion?.nationality || '').trim();
      printNationalityCache.set(key, value);
      storeNationality(key, value);
      return value;
    })
    .catch(() => '')
    .finally(() => {
      printNationalityInflight.delete(key);
    });
  printNationalityInflight.set(key, pending);
  return pending;
}

function rememberCompleteExpansion({ slug = '', expansionName = '' } = {}, data) {
  if (!data) {
    return data;
  }
  const complete = { ...data, hasMore: false };
  expansionCache.set(expansionCacheKey({ slug, expansionName, limit: EXPANSION_PAGE, offset: 0 }), complete);
  if (expansionName) {
    expansionCache.set(expansionCacheKey({ slug, expansionName: '', limit: EXPANSION_PAGE, offset: 0 }), complete);
  }
  return complete;
}

const promoFanCache = new Map();
const promoFanInflight = new Map();

export function peekPromoFanPool(slug) {
  return promoFanCache.get(String(slug || '').trim()) || null;
}

/** Set-rail chase pool for the home fan. No PKN overlay — the fan does not show price. */
export function fetchPromoFanPool(slug) {
  const key = String(slug || '').trim();
  if (!key) {
    return Promise.resolve([]);
  }
  if (promoFanCache.has(key)) {
    return Promise.resolve(promoFanCache.get(key));
  }
  if (promoFanInflight.has(key)) {
    return promoFanInflight.get(key);
  }
  const pending = fetchExpansionFromLists({ slug: key, limit: 200, offset: 0 })
    .catch(() => null)
    .then(async (rail) => {
      const fromRail = (rail?.cards || []).filter((card) => card?.id);
      if (fromRail.length) {
        promoFanCache.set(key, fromRail);
        return fromRail;
      }
      const params = new URLSearchParams({
        slug: key,
        limit: '120',
        offset: '0',
        productType: 'card',
      });
      const page = mapExpansionCards(await getJsonC1(`/api/marketplace-expansion-page?${params}`).catch(() => null));
      const cards = (page?.cards || []).filter((card) => card?.id);
      promoFanCache.set(key, cards);
      return cards;
    })
    .finally(() => {
      promoFanInflight.delete(key);
    });
  promoFanInflight.set(key, pending);
  return pending;
}

function mapExpansionCards(data) {
  if (!data) {
    return data;
  }
  const expansion = data.expansion
    ? {
      ...data.expansion,
      nationality: resolveExpansionNationality(data.expansion) || String(data.expansion.nationality || '').trim(),
    }
    : data.expansion;
  const nationality = String(expansion?.nationality || '').trim();
  return {
    ...data,
    expansion,
    cards: (data.cards || []).map((row) => {
      const card = cardFromCatalogRow(row);
      if (!card.id) {
        return null;
      }
      if (card.nationality || !nationality) {
        return card;
      }
      return { ...card, nationality };
    }).filter(Boolean),
  };
}

function mergeExpansionPayload(base, page) {
  if (!page) {
    return base;
  }
  if (!base?.cards?.length) {
    return page;
  }
  const total = Number(page?.expansion?.cardCount || page?.total || base.total || 0);
  const incoming = new Map((page.cards || []).map((card) => [String(card.id), card]));
  const cards = (base.cards || []).map((card) => {
    const next = incoming.get(String(card.id));
    if (!next) {
      return card;
    }
    const merged = { ...card, ...next };
    if (tilePricePkn(card) != null && tilePricePkn(next) == null) {
      merged.price = card.price;
      merged.lowest_price_pkn = card.lowest_price_pkn ?? card.price;
    }
    return applyTilePrice(merged);
  });
  return {
    ...base,
    total: total || base.total,
    cards,
    expansion: {
      ...(base.expansion || {}),
      ...(page.expansion || {}),
      ...(total > 0 ? { cardCount: total } : {}),
    },
    hasMore: page.hasMore ?? base.hasMore,
  };
}

/** The URL of a prebuilt list snapshot, or '' without a key.
 * `dictId` appends `&dict=` for set, artist, name and species. Seller books
 * have no dcb copy, so a dict id on `kind=seller` is ignored. */
export function listSnapshotPath(kind, key, dictId = '') {
  const k = String(key || '').trim().toLowerCase();
  if (!k) return '';
  const path = `/api/marketplace-list?kind=${encodeURIComponent(kind)}&key=${encodeURIComponent(k)}&format=c1v2`;
  if (!dictId || kind === 'seller') return path;
  return `${path}&dict=${encodeURIComponent(dictId)}`;
}

function compressionDictionarySupported(doc) {
  try {
    return Boolean(doc?.createElement?.('link')?.relList?.supports?.('compression-dictionary'));
  } catch (_) {
    return false;
  }
}

/** The list URLs to try, dictionary URL first. Flag off, or a browser without
 * compression-dictionary, is exactly today's plain c1v2 URL. */
export function listSnapshotUrls(kind, key, options = {}) {
  const plain = listSnapshotPath(kind, key);
  if (!plain) return [];
  const enabled = options.enabled ?? LIST_DICTIONARY_ENABLED;
  const dictId = options.dictId ?? LIST_DICTIONARY_ID;
  if (!enabled || kind === 'seller' || !dictId) return [plain];
  const supported = options.supported ?? compressionDictionarySupported(typeof document === 'undefined' ? null : document);
  if (!supported) return [plain];
  return [listSnapshotPath(kind, key, dictId), plain];
}

/** First URL that resolves. An abort does not fall through, and neither does a
 * `{"missing":true}` answer: the plain URL is the same key, so it is not there
 * either. A dictionary failure is a different answer and does retry. */
export async function readSnapshotUrls(urls, read) {
  for (let i = 0; i < urls.length; i += 1) {
    try {
      return await read(urls[i]);
    } catch (err) {
      if (err?.name === 'AbortError' || i + 1 >= urls.length) throw err;
      if (err?.body?.missing === true) throw err;
    }
  }
  return null;
}

/** How long a `missing` answer is kept: the window the API itself gives it
 * (`public, max-age=60`, lists.rs:319), and at most one builder pass. */
const LIST_MISS_MS = 60_000;
/** Remembered misses, oldest dropped past this many. */
const LIST_MISS_ROWS = 500;
/** `kind`+`key` the API answered `{"missing":true}` for, mapped to when.
 * In memory only, like the snapshot memory beside it, and never in IndexedDB. */
const listSnapshotMisses = new Map();

/**
 * Prebuilt list snapshot (`kind` set, artist, name or species): the whole desk
 * with prices, built on nezopt every 15 min / daily and served from one key read
 * as c1 format 2 (template columns; a snapshot built before format 2 answers c1),
 * pre-compressed with brotli 11. Read local-first (getJsonLocal options).
 * Null when that list is not built yet; callers then use the live routes.
 * With the dictionary flag on, Chromium tries `&dict=<id>` first and, if that
 * fetch fails for a dictionary reason, once more without it. An answer of
 * `{"missing":true}` is the list itself being absent, so it is not asked twice:
 * the key is remembered for `LIST_MISS_MS` and a read inside that window
 * answers null here, without a request. Two reads of one key in flight at the
 * same time share the one request `local-read.js` already keys by URL.
 */
export function fetchListSnapshot(kind, key, options = {}) {
  const urls = listSnapshotUrls(kind, key);
  if (!urls.length) {
    return Promise.resolve(null);
  }
  const missKey = `${kind}\n${key}`;
  const missedAt = listSnapshotMisses.get(missKey);
  if (missedAt !== undefined && Date.now() - missedAt <= LIST_MISS_MS) {
    return Promise.resolve(null);
  }
  return readSnapshotUrls(urls, (url) => getJsonLocal(url, options))
    .then((payload) => {
      primeListDictionary();
      return payload;
    }, (err) => {
      // Only the answer that says the list does not exist is remembered; a
      // network failure says nothing about it.
      if (err?.body?.missing === true) {
        rememberMap(listSnapshotMisses, missKey, Date.now(), LIST_MISS_ROWS);
      }
      return null;
    });
}

/** The list keys the API stores (`[a-z0-9._-]`): any other handle has no snapshot. */
export function sellerSnapshotKey(handle) {
  const key = String(handle || '').trim().replace(/^@/, '').toLowerCase();
  return /^[a-z0-9._-]{1,64}$/.test(key) ? key : '';
}

const isSellerBook = (data) => Boolean(data?.book && Array.isArray(data.listings));

/**
 * Seller shop snapshot (`kind=seller`): the whole book as the API stores it,
 * built on nezopt (k3s `build-lists-sellers`), c1v2 + brotli 11, kept a minute
 * at the edge. Read local-first like every list snapshot: a stored copy paints
 * at once and `onUpdate` gets the network copy when it differs.
 * `version` (a `fresh=1` answer's `book.version`) names a newer stored book:
 * a URL the edge has not cached, read past the store. Null when the shop has
 * no snapshot; the page then asks `marketplace-seller-shop?book=1`.
 * Prices are display only: cart and checkout verify them live.
 */
export function fetchSellerSnapshot(handle, { version = '', ...options } = {}) {
  const key = sellerSnapshotKey(handle);
  if (!key) {
    return Promise.resolve(null);
  }
  const read = version
    ? getJson(`${listSnapshotPath('seller', key)}&v=${encodeURIComponent(version)}`, { signal: options.signal })
      .then((payload) => (isC1(payload) ? decodeC1(payload, c1Dictionary) : payload))
      .catch(() => null)
    : fetchListSnapshot('seller', key, options);
  return read.then((data) => (isSellerBook(data) ? data : null));
}

let listDictionaryPrimed = false;

/** On since 2026-10-18: the zone Bypass rule is in place and
 * `shared_dictionary_mode` is `passthrough` (docs/rust-migration/COMPACT_ENCODING.md).
 * Kill switch: set false and deploy the web app; pages go back to the plain
 * `format=c1v2` URL. Browsers without compression-dictionary never send `dict=`. */
export const LIST_DICTIONARY_ENABLED = true;

/** First 8 bytes of the SHA-256 of `pokoin-rust/apps/api/assets/c1-shared-<id>.dict`, hex.
 * The Rust test `the_bypass_rule_and_spa_id_match_the_shipped_dictionary` asserts this literal. */
export const LIST_DICTIONARY_ID = 'd30efab9dda40a4b';

/** Once per page: let browsers with RFC 9842 shared dictionaries (Chromium
 * 130+) fetch the c1v2 list dictionary at idle. Later `&dict=` list snapshots
 * can come back as `Content-Encoding: dcb`, decoded natively. Others skip it. */
export function primeListDictionary(doc = typeof document === 'undefined' ? null : document, enabled = LIST_DICTIONARY_ENABLED) {
  if (!enabled || listDictionaryPrimed || !doc?.head) {
    return false;
  }
  listDictionaryPrimed = true;
  const link = doc.createElement('link');
  if (!link.relList?.supports?.('compression-dictionary')) {
    return false;
  }
  link.rel = 'compression-dictionary';
  link.href = publicApiUrl('/api/c1-dictionary');
  doc.head.appendChild(link);
  return true;
}

/**
 * Set desk page: the whole set from its snapshot, else the live routes. A
 * revalidated snapshot reaches `onUpdate`; `prefetch` only warms the cache.
 */
export function fetchExpansion(opts = {}) {
  const { slug = '', expansionName = '', limit = 48, offset = 0, onUpdate, prefetch = false, signal, game: gameId } = opts;
  if (offset !== 0 || !slug) {
    return fetchExpansionLive(opts);
  }
  const key = expansionCacheKey({ slug, expansionName, limit, offset, ...(gameId ? { game: gameId } : {}) });
  const hit = expansionCache.get(key);
  if (hit && (prefetch || cachedFresh(hit))) {
    return Promise.resolve(hit);
  }
  if (!prefetch && expansionInflight.has(key)) {
    return expansionInflight.get(key);
  }
  const scoped = gameId ? { game: gameId } : {};
  const toPage = (snapshot) => {
    const page = snapshot?.cards?.length ? mapExpansionCards(snapshot) : null;
    if (!page?.cards?.length) {
      return null;
    }
    const data = { ...page, hasMore: false, fromSnapshot: true };
    expansionCache.set(key, data);
    return data;
  };
  const pending = fetchListSnapshot('set', slug, {
    ...scoped,
    prefetch,
    signal,
    maxStaleMs: staleLimit(opts),
    onUpdate: (snapshot) => {
      const data = toPage(snapshot);
      if (data) onUpdate?.(data);
    },
  }).then((snapshot) => {
    if (!prefetch) {
      expansionInflight.delete(key);
    }
    const data = toPage(snapshot);
    if (data) {
      return markStored(data, localUrl(listSnapshotPath('set', slug)));
    }
    return prefetch ? null : fetchExpansionLive(opts);
  });
  if (!prefetch) {
    expansionInflight.set(key, pending);
  }
  return pending;
}

function fetchExpansionLive({ slug = '', expansionName = '', limit = 48, offset = 0, onUpdate, game: gameId } = {}) {
  const params = new URLSearchParams({
    limit: String(limit),
    offset: String(offset),
    productType: 'card',
  });
  if (slug) {
    params.set('slug', slug);
  }
  if (expansionName) {
    params.set('expansionName', expansionName);
  }
  const key = expansionCacheKey({ slug, expansionName, limit, offset, ...(gameId ? { game: gameId } : {}) });
  if (offset === 0 && expansionCache.has(key)) {
    return Promise.resolve(expansionCache.get(key));
  }
  // The set desk fetches page 0 nameless first, then fetchExpansionCards
  // repeats the same page under the expansion's own name. Same set, same
  // rows — seed the named key from the nameless payload instead of paying
  // a second cold origin round trip.
  if (offset === 0 && expansionName) {
    const siblingKey = expansionCacheKey({ slug, expansionName: '', limit, offset });
    const sibling = expansionCache.get(siblingKey);
    if (sibling?.expansion?.name === expansionName) {
      expansionCache.set(key, sibling);
      return Promise.resolve(sibling);
    }
  }
  if (offset === 0 && expansionInflight.has(key)) {
    return expansionInflight.get(key);
  }
  const fromLists = slug
    ? fetchExpansionFromLists({ slug, limit, offset, ...(gameId ? { game: gameId } : {}) }).catch(() => null)
    : Promise.resolve(null);
  const pageSignal = typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function'
    ? AbortSignal.timeout(6000)
    : undefined;
  const fromPage = getJsonC1(`/api/marketplace-expansion-page?${params}`, {
    signal: pageSignal,
    ...(gameId ? { game: gameId } : {}),
  }).catch(() => null);
  const pending = fromLists.then(async (cached) => {
    // Rail / first SQL page is metadata only. The set desk waits for
    // fetchExpansionCards (hasMore false) before painting tiles.
    // Batch tile PKN only — do not last-median-fill via N sales calls.
    // Secret Lair (~2500) was firing hundreds of marketplace-card-sales
    // while the walk ran; homepage rails still use fillMissingLastMedianPrices.
    const fromRail = mapExpansionCards(cached);
    if (fromRail?.cards?.length) {
      const pricedRail = {
        ...fromRail,
        cards: await overlayCatalogTilePrices(fromRail.cards),
      };
      expansionCache.set(key, pricedRail);
      void fromPage.then(async (page) => {
        if (!page) {
          return;
        }
        const merged = mergeExpansionPayload(pricedRail, mapExpansionCards(page));
        merged.cards = await overlayCatalogTilePrices(merged.cards || []);
        expansionCache.set(key, merged);
        onUpdate?.(merged);
      });
      return pricedRail;
    }
    const payload = await fromPage;
    const page = mapExpansionCards(payload);
    // A set with exactly a full page ends with a successful empty next page.
    // Require the SQL payload's array so missing/failed responses still reject.
    if (page?.cards?.length || (offset > 0 && Array.isArray(payload?.cards))) {
      return {
        ...page,
        cards: await overlayCatalogTilePrices(page.cards),
      };
    }
    throw new Error('Expansion failed.');
  }).then((data) => {
    if (offset === 0) {
      if (!expansionCache.has(key) && data) {
        expansionCache.set(key, data);
      }
      expansionInflight.delete(key);
    }
    return data;
  }, (err) => {
    expansionInflight.delete(key);
    throw err;
  });
  if (offset === 0) {
    expansionInflight.set(key, pending);
  }
  return pending;
}

export const fetchExpansionCards = createExpansionCardsFetcher({
  fetchPage: fetchExpansion,
  rememberComplete: rememberCompleteExpansion,
  pageSize: EXPANSION_PAGE,
});

const neighborCache = new Map();

function neighborCardId(card) {
  return String(card?.id || card?.card_id || '');
}

export function peekNeighbors(cardId) {
  return neighborCache.get(String(cardId || '')) || null;
}

export function hasNeighborArrows(neighbors) {
  return Boolean(neighbors?.prev?.[0] || neighbors?.next?.[0]);
}

export function neighborsOrPeek(cardId, neighbors) {
  if (hasNeighborArrows(neighbors)) {
    return { prev: neighbors.prev || [], next: neighbors.next || [] };
  }
  return peekNeighbors(cardId) || { prev: [], next: [] };
}

const NEIGHBOR_WINDOW = 6;

function neighborWindowSize(entry) {
  return (entry?.prev?.length || 0) + (entry?.next?.length || 0);
}

/** Seed `id` only when it adds arrows: a desk's own response (6 + 6) is never
 * replaced by a shorter window derived from a neighbour. */
function seedNeighbors(id, prev, next) {
  const window = {
    prev: prev.filter((row) => neighborCardId(row) && neighborCardId(row) !== id).slice(0, NEIGHBOR_WINDOW),
    next: next.filter((row) => neighborCardId(row) && neighborCardId(row) !== id).slice(0, NEIGHBOR_WINDOW),
  };
  if (!window.prev.length && !window.next.length) {
    return;
  }
  if (neighborWindowSize(neighborCache.get(id)) > neighborWindowSize(window)) {
    return;
  }
  neighborCache.set(id, window);
}

/**
 * Cache the arrows for `center` and for every card in its window, so clicking
 * through a set faster than each card page loads never lands on a desk with
 * no arrows (it used to seed only the two direct neighbours).
 */
export function rememberNeighbors(center, neighbors) {
  const id = neighborCardId(center);
  if (!id) {
    return;
  }
  const prev = [...(neighbors?.prev || [])];
  const next = [...(neighbors?.next || [])];
  if (!prev.length && !next.length) {
    return;
  }
  neighborCache.delete(id);
  neighborCache.set(id, { prev, next });
  next.forEach((row, i) => {
    const before = [...next.slice(0, i).reverse(), center, ...prev];
    seedNeighbors(neighborCardId(row), before, next.slice(i + 1));
  });
  prev.forEach((row, i) => {
    const after = [...prev.slice(0, i).reverse(), center, ...next];
    seedNeighbors(neighborCardId(row), prev.slice(i + 1), after);
  });
  while (neighborCache.size > 160) {
    const oldest = neighborCache.keys().next().value;
    neighborCache.delete(oldest);
  }
}

function slugFromCard(card) {
  return printingSlugFromCanonicalPath(card?.canonicalPath || card?.canonical_path || '');
}

const preloadedArt = new Set();

/** The URL the desk scan requests first (CardArt `full`): preloading any other
 * spelling of it, or its fallback siblings, is a second download. The card
 * page sends it as `card.deskArtUrl` (pokoin-rust desk_art.rs, the same rules
 * and tables), so the boot script can start it before this chunk runs. */
export function deskArtUrl(card) {
  const served = card?.deskArtUrl;
  if (typeof served === 'string' && served) {
    // An older API release may not yet know an immutable image replacement.
    return withCatalogCache(served);
  }
  return clientDeskArtUrl(card);
}

/** `deskArtUrl` from the card's image fields alone (the Rust parity golden). */
export function clientDeskArtUrl(card) {
  const src = imageSrc(card, 'hero') || imageSrc(card, 'grid');
  return cdnFetchUrl(rasterSiblings(src, { full: true })[0] || '');
}

function preloadCardArt(card, priority = 'low') {
  const url = deskArtUrl(card);
  if (!url || preloadedArt.has(url)) {
    return;
  }
  preloadedArt.add(url);
  if (preloadedArt.size > 256) {
    preloadedArt.delete(preloadedArt.values().next().value);
  }
  if (typeof Image !== 'function') {
    return;
  }
  const img = new Image();
  img.decoding = 'async';
  img.fetchPriority = priority;
  img.src = url;
}

/** The opening desk's hero scan, at high priority, as soon as its card page is in
 * (before the desk chunk renders); the desk's <img> reuses this download. */
export function preloadDeskArt(card) {
  preloadCardArt(card, 'high');
}

/**
 * Warm one card desk before it opens: its page (local store, low priority,
 * abortable by `signal`), with `art` its hero scan, then the panels behind that
 * page in the order the desk shows them — live `listings`, sold `sales`, the
 * `versions` set, the buy-order `book`, the `names` snapshot of the card's name,
 * Pokoin's own `native` sold rows. Each is its own flag: a hover wants the page
 * and the art, the arrow warmer wants all of them.
 *
 * A warm is worth only what the desk can read back from it, so the rows the desk
 * keeps in this device's own copy (book, sales, native) are stored, not merely
 * fetched, and every local-storable read carries `prefetch: true` — low priority,
 * and an answer of any age is kept for the desk to adopt.
 */
export function prefetchCardDesk(card, {
  lang = 'en',
  slug = '',
  art = true,
  listings = false,
  sales = false,
  versions = false,
  book = false,
  names = false,
  native = false,
  signal,
} = {}) {
  const id = neighborCardId(card);
  if (!id) {
    return Promise.resolve(null);
  }
  if (art) {
    preloadCardArt(card);
  }
  // The page goes out first: every read below is a panel of this page, and the
  // name snapshot is keyed by the name this page answers with.
  const page = fetchCard(id, { lang, slug: slug || slugFromCard(card), prefetch: true, signal });
  if (listings) {
    // Not `fresh`: this is the read the desk adopts instead of asking again.
    fetchListings(id, { signal }).catch(() => {});
  }
  if (sales) {
    fetchCardSales(id, { slices: true, signal }).then((data) => {
      if (Array.isArray(data?.slices)) saveCardSales(id, data.slices);
    }).catch(() => {});
  }
  if (versions) {
    fetchVersionSet(id, { prefetch: true, signal }).catch(() => {});
  }
  if (book) {
    // `buy-orders.js` imports this module, so the book warm cannot be a static
    // import here: it would run while `card-desk.js` is mid-evaluation and read
    // `LIST_LANGS` before it exists. The warm is off the critical path anyway.
    import('./buy-orders.js').then(({ fetchBuyBook, writeBookCache }) =>
      fetchBuyBook(id, { signal }).then((data) => {
        // Stored, not just fetched: the desk paints from this device's own copy,
        // so a warm that is not written to it is a warm the next desk cannot see.
        writeBookCache(id, Array.isArray(data?.book) ? data.book : []);
      }),
    ).catch(() => {});
  }
  return page.then(async (data) => {
    if (art) {
      preloadCardArt(data.card);
    }
    const name = String(data?.card?.name || card?.name || '').trim();
    const rest = [];
    if (names && name) {
      // A satellite TCG's card has no name list to warm (lists.rs:441 builds
      // Pokémon only), so this read is not asked; its desk searches live, as
      // it does when a list is missing.
      if (isPokemonGame()) {
        rest.push(fetchListSnapshot('name', nameListKey(name), { prefetch: true, signal }).catch(() => {}));
      }
    }
    if (native) {
      // Stored like the sales beside it: the panel paints from this device's copy,
      // so a warm the next desk cannot read back warmed nothing.
      rest.push(fetchNativeSales(id, { signal }).then((data) => {
        if (Array.isArray(data?.sales)) saveNativeSales(id, data.sales);
      }).catch(() => {}));
    }
    // Awaited, not fired: the caller owns the abort of this warm, and a promise
    // that resolved before the last two reads landed would leave them running
    // past the navigation that stopped caring.
    await Promise.all(rest);
    return data;
  });
}

export function warmupCard(card, {
  lang = 'en',
  listings = false,
  sales = false,
  versions = false,
  book = false,
  names = false,
  native = false,
} = {}) {
  prefetchCardDesk(card, { lang, listings, sales, versions, book, names, native }).catch(() => {});
}

export function fetchAutocomplete(query, { limit = 8, signal } = {}) {
  return getJson('/api/marketplace-autocomplete', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      search_term: query,
      result_limit: limit,
      search_language: getSearchLang(),
    }),
    signal,
  });
}

export function postEvent({ cardId, eventType, metadata = {} }) {
  const id = Number(cardId);
  if (!Number.isSafeInteger(id) || id <= 0) {
    return;
  }
  const body = JSON.stringify({
    cardId: id,
    eventType,
    source: 'react-market',
    metadata,
  });
  if (navigator.sendBeacon) {
    const blob = new Blob([body], { type: 'application/json' });
    navigator.sendBeacon(publicApiUrl('/api/marketplace-event'), blob);
    return;
  }
  fetch(publicApiUrl('/api/marketplace-event'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body,
    keepalive: true,
  }).catch(() => {});
}

export function cardHref(card) {
  const id = realPublicCardId(card?.id || card?.card_id || '');
  const path = rewriteCanonicalCardPath(card?.canonicalPath || card?.canonical_path, id, getSearchLang());
  const gameId = game().id;
  if (path) {
    return publicGamePath(path, gameId) || path;
  }
  return publicGamePath('/marketplace', gameId) || '/marketplace';
}

export function publicCardId(card) {
  return realPublicCardId(String(card?.id || card?.card_id || ''));
}

export function imageSrc(card, kind = 'grid', gameId) {
  if (kind === 'hero') {
    return ownCatalogImage(card, preferFullImage(
      card?.heroImageUrl
      || card?.imageUrl
      || card?.cdn_image_url
      || card?.image_url
      || card?.gridImageUrl
      || card?.tileImageUrl
      || card?.homepageImageUrl
      || card?.homepage_image_url,
    ), gameId);
  }
  if (kind === 'suggest') {
    const full = ownCatalogImage(card, preferFullImage(
      card?.gridImageUrl || card?.cdn_image_url || card?.image_url || card?.imageUrl || card?.image,
    ), gameId);
    const advertised = card?.tileImageUrl || card?.homepageImageUrl || card?.homepage_image_url || '';
    if (advertised && leftoverKeyMatchesCard(advertised, publicCardId(card)) && homepageMatchesCatalog(advertised, full || advertised)) {
      return homepageDerivativeUrl(advertised);
    }
    if (full) {
      return homepageDerivativeUrl(full);
    }
    return rewritePublicImage(
      card?.gridImageUrl || card?.cdn_image_url || card?.image_url || card?.imageUrl || card?.image,
      { allowPreview: true },
    );
  }
  const full = ownCatalogImage(card, preferFullImage(
    card?.gridImageUrl
    || card?.imageUrl
    || card?.cdn_image_url
    || card?.image_url,
  ), gameId);
  const advertised = card?.tileImageUrl || card?.homepageImageUrl || card?.homepage_image_url || '';
  if (advertised && leftoverKeyMatchesCard(advertised, publicCardId(card)) && homepageMatchesCatalog(advertised, full || advertised)) {
    return homepageDerivativeUrl(advertised);
  }
  return homepageDerivativeUrl(full || advertised);
}

export function cardFromAutocomplete(row = {}) {
  if (!row || typeof row !== 'object') {
    return { id: '', name: '', set: '', number: '', rarity: '' };
  }
  const id = String(row.card_id || row.id || '');
  const live = row.live === true || id.startsWith('live:');
  // Multigame API emits camelCase imageUrl / gridImageUrl (prefixed CDN paths).
  // Ignoring those rebuilds unprefixed Pokémon leftovers and paints missing-card
  // or the wrong TCG's scan in the search bar.
  const image = ownCatalogImage({
    id,
    name: row.name,
    canonicalPath: row.canonicalPath || row.canonical_path || row.href,
  }, preferFullImage(
    row.gridImageUrl
    || row.heroImageUrl
    || row.imageUrl
    || row.cdn_image_url
    || row.cdnImageUrl
    || row.image_url
    || row.image
    || '',
  ));
  return {
    id,
    card_id: id,
    ct_id: row.ct_id,
    name: sanitizeCardName(row.name),
    localized_name: sanitizeCardName(row.localized_name || row.localizedName || ''),
    set: row.set_name || row.set,
    localized_set: row.localized_set || row.localizedSet || '',
    number: row.card_number || row.number,
    rarity: row.rarity,
    cardType: row.card_type || row.cardType || '',
    localized_rarity: row.localized_rarity || row.localizedRarity || '',
    artist: row.artist || row.illustrator || '',
    illustrator: row.illustrator || row.artist || '',
    emoji: row.emoji || row.cardIdentityEmoji || row.card_identity_emoji || '',
    cardIdentityEmoji: row.cardIdentityEmoji || row.card_identity_emoji || row.emoji || '',
    artShade: row.artShade || row.art_shade || '',
    art_shade: row.artShade || row.art_shade || '',
    itemKind: row.item_kind,
    productType: row.product_type,
    canonicalPath: row.canonicalPath || row.canonical_path || row.href,
    image,
    image_url: image,
    imageUrl: image,
    gridImageUrl: image,
    heroImageUrl: image,
    isMarketAvailable: row.isMarketAvailable === true,
    nationality: row.nationality || expansionNationality(row.set_name || row.set) || '',
    expansionSymbolUrl: row.expansionSymbolUrl || row.expansion_symbol_url || row.defaultSymbolUrl || row.symbolImageUrl || '',
    // TCGdex scans of this printing per card language (lang-scans.js): the
    // popup shows the French scan under French, as the desk does.
    langScans: row.langScans || row.lang_scans || '',
    live,
  };
}

export function prettySlug(slug) {
  return String(slug || '')
    .split('-')
    .filter(Boolean)
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(' ');
}

export function setSlug(name) {
  return String(name || '')
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase()
    .replace(/&/g, ' and ')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 140);
}

export { authFrom } from './punchouts.js';

export async function fetchForum({ categoryId = '', topicId = '', timeoutMs = 8000 } = {}) {
  const params = new URLSearchParams();
  if (categoryId) params.set('categoryId', categoryId);
  if (topicId) params.set('topicId', topicId);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const query = params.toString();
    return await getJson(`/api/forum${query ? `?${query}` : ''}`, { signal: controller.signal });
  } catch (err) {
    if (err.name === 'AbortError') {
      throw new Error('Forum timed out. Try again.');
    }
    throw err;
  } finally {
    clearTimeout(timer);
  }
}

export function createForumTopic({ categoryId, title, body }, token) {
  return getJson('/api/forum-create-topic', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ categoryId, title, body }),
  });
}

export function createForumPost({ topicId, body }, token) {
  return getJson('/api/forum-create-post', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ topicId, body }),
  });
}

export function uploadForumMedia({ topicId, postId, imageBase64 }, token) {
  return getJson('/api/forum-upload-media', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ topicId, postId, imageBase64 }),
  });
}

export function createPknCheckout(body, token) {
  return getJson('/api/create-pkn-checkout-session', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

export function fetchSellerSettings(token) {
  return getJson('/api/marketplace-seller-settings', {
    headers: { Authorization: `Bearer ${token}` },
  });
}

/** Checkout: which cart sellers opted out of PKN payments (card only). */
export function fetchPknRefusingSellers(sellerUids, token) {
  const sellers = [...new Set((sellerUids || []).filter(Boolean))].join(',');
  return getJson(`/api/marketplace-seller-settings?sellers=${encodeURIComponent(sellers)}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
}

export function saveSellerSettings(body, token) {
  // Sets fields to the given values, so a repeat is harmless.
  return getJson('/api/marketplace-seller-settings', {
    method: 'POST',
    retry: true,
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/** Website Poko assistant — Firebase-authed BFF; never calls poko-market from the browser. */
export function sendPokoChat({
  message = '',
  cards = [],
  images = [],
  sessionId = '',
  pageContext = null,
  clientTurnId = '',
} = {}, token) {
  const signal = typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function'
    ? AbortSignal.timeout(95_000)
    : undefined;
  return getJson('/api/poko-chat', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ message, cards, images, sessionId, pageContext, clientTurnId }),
    signal,
  });
}

/** Server-backed Poko transcript (Firestore via BFF). */
export function fetchPokoChatHistory(token, { before = '' } = {}) {
  const params = new URLSearchParams({ action: 'history' });
  if (before) params.set('before', before);
  return getJson(`/api/poko-chat?${params}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
}

export function fetchAccountAddresses(token, { reveal = true } = {}) {
  const q = reveal ? '?reveal=1' : '';
  return getJson(`/api/account-addresses${q}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
}

export function saveAccountAddress(body, token) {
  return getJson('/api/account-addresses', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

export function quoteMarketplaceCheckout(body, token) {
  return getJson('/api/marketplace-checkout-quote', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/** Live Packlink + letter rates for one seller parcel (cart /shipping preview). */
export function fetchShippingOptions({
  fromCountry,
  toCountry,
  cards,
  fromZip = '',
  toZip = '',
  signal,
} = {}) {
  const params = new URLSearchParams();
  if (fromCountry) params.set('fromCountry', String(fromCountry).toUpperCase());
  if (toCountry) params.set('toCountry', String(toCountry).toUpperCase());
  if (cards) params.set('cards', String(Math.max(1, Math.trunc(Number(cards) || 1))));
  if (fromZip) params.set('fromZip', String(fromZip));
  if (toZip) params.set('toZip', String(toZip));
  return getJson(`/api/marketplace-shipping-options?${params}`, { signal });
}

export function createOrderCheckoutSession(body, token) {
  return getJson('/api/create-order-checkout-session', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

export function startStripeConnectOnboard(body, token) {
  return getJson('/api/stripe-connect-onboard', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body || {}),
  });
}

export function fetchStripeConnectStatus(token) {
  return getJson('/api/stripe-connect-onboard', {
    headers: { Authorization: `Bearer ${token}` },
  });
}

export function createMarketplaceOrder(body, token) {
  return getJson('/api/marketplace-orders', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

export function confirmMarketplaceDelivery(orderId, token) {
  return getJson('/api/marketplace-orders?action=confirm-delivery', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId }),
  });
}

/** Buyer rates a seller 1–5 stars after confirming delivery. */
export function rateMarketplaceSeller(orderId, token, { sellerUid, stars, comment = '' } = {}) {
  return getJson('/api/marketplace-orders?action=rate-seller', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId, sellerUid, stars, comment }),
  });
}

export function markMarketplaceShipped(orderId, token, { trackingCode } = {}) {
  return getJson('/api/marketplace-orders?action=mark-shipped', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId, trackingCode }),
  });
}

export function revealMarketplaceShipping(orderId, token) {
  return getJson('/api/marketplace-orders?action=reveal-shipping', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId }),
  });
}

/** Buyer backs out of an unpaid EUR checkout: Stripe session expires, cards go back on Shop. */
export function cancelEurOrder(orderId, token) {
  return getJson('/api/marketplace-orders?action=cancel-eur', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId }),
  });
}

/** Seller partial refund: amount is EUR cents on EUR orders, whole PKN on PKN orders. */
export function refundMarketplaceOrder({ orderId, amount, reason, clientToken }, token) {
  return getJson('/api/marketplace-orders?action=refund', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId, amount, reason, clientToken }),
  });
}

/** Seller sold history: native Pokoin orders plus linked CardTrader sales. */
export function fetchSoldHistory(token) {
  return getJson('/api/marketplace-orders?action=sold-history', {
    headers: { Authorization: `Bearer ${token}` },
    cache: 'no-store',
  });
}

/** Public "Sold on Pokoin" rows for one card desk (no buyer identity). */
export function fetchNativeSales(cardId, { signal } = {}) {
  const params = new URLSearchParams({ cardId: String(cardId || '') });
  return getJson(`/api/marketplace-native-sales?${params}`, { signal });
}

export function reportMarketplaceProblem({ orderId, reason, notes }, token) {
  return getJson('/api/marketplace-orders?action=report-problem', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ orderId, reason, notes }),
  });
}

export function requestNftShipping(body, token) {
  return getJson('/api/marketplace-orders?action=nft-shipping-request', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

export function unlockSilver(token) {
  return getJson('/api/unlock-silver', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: '{}',
  });
}

/** Registered Pokoin username for the signed-in user. The server repairs a
 * profile name missing from the `usernames` registry (or assigns one), so
 * this is the name transfers and receive codes can actually resolve. */
export function ensureUsername(token) {
  return getJson('/api/search-recipient-emails', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: '{}',
  });
}

/** Visible profile name (not the @handle). */
export function changeDisplayName(displayName, token) {
  return getJson('/api/search-recipient-emails', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ displayName }),
  });
}

/** Claim a new username (3–32 lowercase letters/digits). 409 when taken. */
export function changeUsername(username, token) {
  return getJson('/api/search-recipient-emails', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ username }),
  });
}

/** `imageBase64` is the cropped square data URL from avatar.js. */
export function uploadProfilePicture(imageBase64, token) {
  return getJson('/api/upload-profile-picture', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ imageBase64 }),
  });
}

export function removeProfilePicture(token) {
  return getJson('/api/remove-profile-picture', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: '{}',
  });
}

export function fetchSwapPools() {
  return getJson('/chain/swap/pools');
}

export function fetchSwapQuote({ pool, assetIn, amountIn }) {
  const params = new URLSearchParams({
    pool: String(pool || ''),
    assetIn: String(assetIn || 'PKN'),
    amountIn: String(Math.round(Number(amountIn) || 0)),
  });
  return getJson(`/chain/swap/quote?${params}`);
}

export function fetchWpknQuote({ direction, amountIn }) {
  const params = new URLSearchParams({
    direction: String(direction || 'pkn_to_wpkn'),
    amountIn: String(Math.round(Number(amountIn) || 0)),
  });
  return getJson(`/api/wpkn-pkn-quote?${params}`);
}

export function requestWpknQuote({ direction, amountIn }, token) {
  return getJson('/api/wpkn-exchange/quote', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ direction, amountIn: Number(amountIn) }),
  });
}

export function requestWpknExchange({ quoteId, direction, toAddress }, token) {
  return getJson('/api/wpkn-exchange/request', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ quoteId, direction, toAddress }),
  });
}

/**
 * Whole-PKN site balance transfer to another Pokoin username.
 * `requestId` names this intent: sending the same id again answers with the
 * first request instead of moving the PKN once more, so pass the id of the
 * intent the user is confirming, not one made per attempt.
 */
export function transferAccountBalance({ recipientUsername, amountPkn, requestId }, token) {
  return getJson('/api/transfer-account-balance', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({
      recipientUsername: String(recipientUsername || '').trim().toLowerCase(),
      amountPkn: Math.round(Number(amountPkn) || 0),
      requestId,
    }),
  });
}

/**
 * Site PKN payout to a 0x address from the bank wallet.
 * `requestId` names this intent, exactly as in `transferAccountBalance`.
 */
export function requestPknWithdraw({ toAddress, amountPkn, requestId }, token) {
  return getJson('/api/request-pkn-withdraw', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({
      toAddress: String(toAddress || '').trim(),
      amountPkn: Math.round(Number(amountPkn) || 0),
      requestId,
    }),
  });
}

/** Credit site PKN after the caller funded the treasury on-chain. */
export function topUpAccountBalance({ amountPkn, fundingTxHash = '' }, token) {
  return getJson('/api/top-up-account-balance', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({
      amountPkn: Math.round(Number(amountPkn) || 0),
      fundingTxHash: String(fundingTxHash || '').trim(),
    }),
  });
}

export function searchRecipientUsernames(query, token) {
  const params = new URLSearchParams({ q: String(query || '').trim().toLowerCase() });
  return getJson(`/api/search-recipient-emails?${params}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
}

/** PokoinPoS explorer feed for a 0x address. Explorer failures are tolerated
 * by the caller — the ledger feeds still render without it. */
export async function fetchChainAddressActivity(address, { limit = 12 } = {}) {
  const normalized = String(address || '').trim().toLowerCase();
  if (!/^0x[0-9a-f]{40}$/.test(normalized)) {
    return [];
  }
  const response = await fetch(`https://rpc.pokoin.com/explorer/address/${normalized}`);
  if (!response.ok) {
    throw new Error(`explorer ${response.status}`);
  }
  const payload = await response.json();
  return (Array.isArray(payload?.transactions) ? payload.transactions : [])
    .slice(0, limit);
}

export function fetchExpansionSymbols(token, { query = '', missingOnly = false } = {}) {
  const params = new URLSearchParams({ limit: '200' });
  if (query) params.set('query', query);
  if (missingOnly) params.set('missingLogoOnly', '1');
  return getJson(`/api/marketplace-expansion-symbols?${params}`, {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

export function saveExpansionSymbol(body, token) {
  return getJson('/api/marketplace-expansion-symbols', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body),
  });
}

/**
 * Card recognition API on the Pi (docs/SCAN_API.md): nezopt GPU with a Pi
 * CPU fallback. Called directly so the per-IP limit sees the visitor.
 */
export { SCAN_API_BASE };

export async function identifyScan(file) {
  const body = new FormData();
  body.append('file', file, file.name || 'card.jpg');
  const response = await fetch(scanIdentifyUrl({ catalog: scanCatalogId() }), { method: 'POST', body });
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    throw new Error(data.detail || data.error || `Scan failed (${response.status})`);
  }
  return data;
}

export function mediaUrl(row) {
  return row?.public_url || row?.publicUrl || row?.url || '';
}

export async function fetchCardmarketRedirect(card) {
  const id = typeof card === 'object' ? publicCardId(card) : String(card || '');
  const leftover = leftoverBlueprintId(card);
  const params = new URLSearchParams({
    id,
    format: 'json',
  });
  if (leftover && leftover !== id) {
    params.set('blueprintId', leftover);
  }
  const data = await getJson(`/api/cardmarket-redirect?${params}`);
  return data.url || data.redirect || data.href || '';
}

/** Every stored verified Cardmarket product for the card, and what the redirect opens (cardmarket-matches.js). */
export async function fetchCardmarketMatches(card) {
  const id = typeof card === 'object' ? publicCardId(card) : String(card || '');
  const leftover = leftoverBlueprintId(card);
  const params = new URLSearchParams({ id });
  if (leftover && leftover !== id) {
    params.set('blueprintId', leftover);
  }
  return cardmarketChoices(await getJson(`/api/cardmarket-matches?${params}`));
}

/** CardTrader leftover blueprint. Never a public card_id (those 404 on cardtrader.com). */
export function leftoverBlueprintId(card) {
  if (card && typeof card === 'object') {
    const ct = Number(card.ct_id ?? card.ctId);
    if (Number.isSafeInteger(ct) && ct > 0) {
      return String(ct);
    }
  }
  return '';
}

/** Leftover CardTrader page. Empty when the SPA still needs /api/cardtrader-redirect. */
export function cardtraderPublicUrl(card) {
  const leftover = leftoverBlueprintId(card);
  return leftover ? `https://www.cardtrader.com/en/cards/${leftover}` : '';
}

export async function fetchCardtraderRedirect(card) {
  const direct = cardtraderPublicUrl(card);
  if (direct) {
    return direct;
  }
  const id = typeof card === 'object' ? publicCardId(card) : String(card || '');
  const params = new URLSearchParams({
    id,
    format: 'json',
  });
  const data = await getJson(`/api/cardtrader-redirect?${params}`);
  return data.url || data.redirect || data.href || '';
}

/** Direct leftover URL when known so the browser never 302s through pokoin.com. */
export function cardtraderHref(card) {
  const direct = cardtraderPublicUrl(card);
  if (direct) {
    return direct;
  }
  const id = typeof card === 'object' ? publicCardId(card) : String(card || '');
  const leftover = leftoverBlueprintId(card);
  const params = new URLSearchParams({ id });
  if (leftover && leftover !== id) {
    params.set('blueprintId', leftover);
  }
  return withGameQuery(`/api/cardtrader-redirect?${params}`);
}

export function vintedHref(card, hostname, country = '') {
  return vintedSearchUrl(card, game(hostname).id, country);
}

export function ebayHref(card, hostname, country = '') {
  return ebaySearchUrl(card, game(hostname).id, country);
}

let clientCountryPromise = null;

/** Edge IP country. Empty when Cloudflare does not know. Not the ship-to address. */
export function fetchClientCountry() {
  if (!clientCountryPromise) {
    clientCountryPromise = getJson('/api/client-country')
      .then((data) => String(data?.country || '').trim().toUpperCase())
      .catch(() => '');
  }
  return clientCountryPromise;
}

export function tcgplayerSearchHref(card, hostname) {
  return tcgplayerSearchUrl(card, game(hostname).id);
}

export async function fetchTcgplayerRedirect(card) {
  const id = typeof card === 'object' ? publicCardId(card) : String(card || '');
  const params = new URLSearchParams({ id, format: 'json' });
  const data = await getJson(`/api/tcgplayer-redirect?${params}`);
  return data.url || '';
}

export function fileToDataUrl(file) {
  if (!file) {
    return Promise.resolve('');
  }
  if (file.size > 8 * 1024 * 1024) {
    return Promise.reject(new Error('Image must be under 8 MB.'));
  }
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('Could not read image.'));
    reader.readAsDataURL(file);
  });
}

export function scanHitsOf(data) {
  const identity = String(data?.identity || '');
  const catalog = String(data?.catalog || '');
  const rows = data?.hits || data?.results || data?.predictions || data?.data?.hits || [];
  const stamp = (hit) => (
    hit && typeof hit === 'object'
      ? { ...hit, identity: hit.identity || identity, catalog: hit.catalog || catalog }
      : hit
  );
  if (Array.isArray(rows) && rows.length) {
    return rows.map(stamp);
  }
  if (data?.name || data?.blueprint_id || data?.blueprintId) {
    return [stamp(data)];
  }
  return [];
}

function flattenSuggest(data) {
  return (data?.groups || []).flatMap((group) => (
    (group.printings || []).map((row) => cardFromAutocomplete(row))
  ));
}

function namesMatch(left, right) {
  return String(left || '').trim().toLowerCase() === String(right || '').trim().toLowerCase();
}

function numbersMatch(cardNumber, hitNumber) {
  if (!hitNumber) {
    return true;
  }
  const left = String(cardNumber || '').replace(/\s+/g, '');
  const right = String(hitNumber).replace(/\s+/g, '');
  return left === right || left.includes(right) || right.includes(left);
}

export async function catalogFromScanHit(hit) {
  const publicId = publicIdFromScanHit(hit);
  const name = String(hit?.name || hit?.card_name || hit?.productName || '').trim();
  const number = String(
    hit?.collector_number || hit?.collectorNumber || hit?.number || hit?.card_number || '',
  ).trim();
  const set = String(hit?.set || hit?.set_name || hit?.setName || '').trim();
  if (publicId) {
    try {
      const page = await fetchCard(publicId);
      if (page?.card) {
        return page.card;
      }
    } catch (_) {
      /* suggest / search next */
    }
  }
  const query = [name, number].filter(Boolean).join(' ');
  if (query) {
    try {
      const rows = flattenSuggest(await fetchSuggest(query, { limit: 16 }));
      const match = rows.find((card) => publicId && String(card.id) === publicId)
        || rows.find((card) => namesMatch(card.name, name) && numbersMatch(card.number, number) && (
          !set
          || String(card.set || '').toLowerCase().includes(set.toLowerCase())
          || set.toLowerCase().includes(String(card.set || '').toLowerCase())
        ))
        || rows.find((card) => namesMatch(card.name, name) && numbersMatch(card.number, number))
        || rows.find((card) => namesMatch(card.name, name));
      if (match) {
        return match;
      }
    } catch (_) {
      /* search next */
    }
    try {
      const rows = (await fetchSearch({ query, limit: 12 })).cards || [];
      const match = rows.find((card) => publicId && String(card.id || card.card_id) === publicId)
        || rows.find((card) => namesMatch(card.name, name) && numbersMatch(card.number || card.card_number, number));
      if (match) {
        return match;
      }
    } catch (_) {
      /* fall through */
    }
  }
  if (publicId) {
    return { id: publicId, card_id: publicId, name, set, number };
  }
  return null;
}

const sellerInflight = new Map();

export function fetchSellerByUsername(username, { limit = 20, signal } = {}) {
  const handle = String(username || '').trim();
  if (!handle) {
    return Promise.resolve({ listings: [] });
  }
  const cached = peekSellerListings(handle);
  if (cached) {
    return Promise.resolve(cached);
  }
  const key = handle.toLowerCase();
  const pending = sellerInflight.get(key);
  if (pending) {
    return pending;
  }
  const params = new URLSearchParams({
    sellerUsername: handle,
    nativeOnly: '1',
    limit: String(limit),
  });
  const request = getJson(`/api/marketplace-listings?${params}`, { signal }).then((data) => {
    sellerInflight.delete(key);
    return rememberSellerListings(handle, data);
  }, (err) => {
    sellerInflight.delete(key);
    throw err;
  });
  sellerInflight.set(key, request);
  return request;
}


/** Associates roster matches for the Users search (public facts only). */
export function fetchAssociateSuggestions(username, { signal } = {}) {
  const handle = String(username || '').trim();
  if (handle.length < 2) {
    return Promise.resolve({ associates: [] });
  }
  return getJson(`/api/marketplace-associate-suggest?q=${encodeURIComponent(handle)}`, {
    signal,
    cache: 'no-store',
  });
}

/** Users search = listing sellers + associates roster hits (roster rows first). */
export async function fetchSellerSearchWithAssociates(username, { limit = 20, signal } = {}) {
  const [data, associates] = await Promise.all([
    fetchSellerByUsername(username, { limit, signal }).catch(() => ({ listings: [] })),
    fetchAssociateSuggestions(username, { signal }).catch(() => ({ associates: [] })),
  ]);
  const rows = Array.isArray(data?.listings) ? data.listings : [];
  const roster = Array.isArray(associates?.associates) ? associates.associates : [];
  const associateRows = roster.map((row) => ({
    sellerUid: `associate:${row.username}`,
    sellerUsername: row.username,
    sellerName: row.username,
    sellerDisplayName: row.name,
    associateRole: row.role,
  }));
  return { listings: [...associateRows, ...rows] };
}

const sellerShopInflight = new Map();

/** Public seller shop with server total + offset pagination (100/page UI). */
export function fetchSellerShop(username, {
  limit = 100,
  offset = 0,
  q = '',
  condition = '',
  language = '',
  rarity = '',
  reverse = false,
  firstEdition = false,
  sort = 'price-desc',
  game: marketplaceGame = game().apiGame,
  book = false,
  fresh = false,
  sellerUid = '',
  signal,
} = {}) {
  const handle = String(username || '').trim();
  if (!handle && !fresh) {
    return Promise.resolve({ listings: [], total: 0, unique: 0, limit, offset: 0 });
  }
  const opts = {
    limit,
    offset,
    q,
    condition,
    language,
    rarity,
    reverse: Boolean(reverse),
    firstEdition: Boolean(firstEdition),
    sort,
    game: marketplaceGame,
  };
  // Seller.jsx paints seedSellerListings (memory + sessionStorage) first.
  // Revalidate in the background so inventory changes still land; book/fresh
  // stay out of the page cache. API Cache-Control is no-store — Redis only
  // has seller profile fields, not the listings book.
  const params = new URLSearchParams();
  if (handle) params.set('sellerUsername', handle);
  if (fresh) {
    params.set('fresh', '1');
    if (sellerUid) params.set('sellerUid', String(sellerUid));
  } else if (book) {
    params.set('book', '1');
    // A whole shop as columns against the bundled dictionary: about a tenth
    // of the JSON. An answer this build cannot decode counts as no book.
    params.set('format', 'c1v2');
    if (sellerUid) params.set('sellerUid', String(sellerUid));
  } else {
    params.set('limit', String(limit));
    params.set('offset', String(offset || 0));
    if (q) params.set('q', String(q));
    if (condition) params.set('condition', String(condition));
    if (language) params.set('language', String(language));
    if (rarity) params.set('rarity', String(rarity));
    if (reverse) params.set('reverse', '1');
    if (firstEdition) params.set('firstEdition', '1');
    if (sort) params.set('sort', String(sort));
    if (sellerUid) params.set('sellerUid', String(sellerUid));
  }
  if (marketplaceGame) params.set('game', String(marketplaceGame));
  const run = () => getJson(`/api/marketplace-seller-shop?${params}`, { signal }).then((data) => {
    if (book) return isC1(data) ? decodeC1(data) : data;
    return fresh ? data : rememberSellerListings(handle, data, opts);
  });
  if (book || fresh) return run();
  const key = sellerCacheKey(handle, opts);
  const pending = sellerShopInflight.get(key);
  if (pending) return pending;
  const request = run().finally(() => {
    if (sellerShopInflight.get(key) === request) sellerShopInflight.delete(key);
  });
  sellerShopInflight.set(key, request);
  return request;
}

/**
 * Pricing groups: `{ groups, memberships: [[listingId, groupId]] }`
 * (market/src/pricer.js, docs/PRICING.md "Pricer").
 */
export function fetchPricingGroups(token) {
  return getJson('/api/marketplace-pricing-groups', {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/**
 * Create or edit a group (`{ group: { id?, name, strategyId, autoDaily } }`,
 * optionally `add` to start it with listings), or move listings
 * (`{ groupId, add: [listingId], remove: [listingId] }`).
 */
export function savePricingGroup(body, token) {
  return getJson('/api/marketplace-pricing-groups', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
    body: JSON.stringify(body || {}),
  });
}

export function deletePricingGroup(id, token) {
  const params = new URLSearchParams({ id });
  return getJson(`/api/marketplace-pricing-groups?${params}`, {
    method: 'DELETE',
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/**
 * Plan or apply prices: `{ groupId }` (the group's strategy over its
 * listings) or `{ strategyId, listingIds }`, with `dryRun: true` for the plan
 * only. Answers `{ plan, scoped, noComp, unchanged, activated, applied, failed }`.
 */
export function applyPricing(body, token) {
  return getJson('/api/marketplace-pricing-groups/apply', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` },
    body: JSON.stringify(body || {}),
  });
}

/** Named pricing strategies, the groups, and the pricer defaults (users/{uid}). */
export function fetchPricingStrategies(token) {
  return getJson('/api/marketplace-pricing-strategies', {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

export function savePricingStrategies(body, token) {
  return getJson('/api/marketplace-pricing-strategies', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify(body || {}),
  });
}

export function deletePricingStrategy(id, token) {
  const params = new URLSearchParams({ id });
  return getJson(`/api/marketplace-pricing-strategies?${params}`, {
    method: 'DELETE',
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/** PowerTools-style pricer: batch market comps for the MyPokoin listings board. */
/** Market comps of up to 100 items of one game (`game`: card ids are per game). */
export async function fetchPriceCheck(items, token, { game: gameId } = {}) {
  const params = new URLSearchParams({
    items: (items || []).slice(0, 100).map((item) => (
      item.condition || item.language || item.reverse || item.firstEdition
        || item.foil || item.graded || item.signed || item.altered
        ? priceCheckKey(item)
        : String(item.cardId || item)
    )).join(','),
  });
  return getJson(`/api/marketplace-price-check?${params}`, {
    ...(gameId ? { game: gameId } : {}),
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/**
 * One price check per `priceCheckGroups` group, in parallel:
 * `{ [game]: prices }`, a failed game `null` so only its rows lack a comp.
 */
export async function fetchPriceChecksByGame(groups, token) {
  const answers = await Promise.all((groups || []).map((group) => fetchPriceCheck(group.items, token, { game: group.game })
    .then((data) => [group.game, data?.prices || {}], () => [group.game, null])));
  return Object.fromEntries(answers);
}

export function fetchSellerListings(sellerUid, token, { limit = 40, offset = 0, game: gameId, order = '' } = {}) {
  const params = new URLSearchParams({
    sellerUid: String(sellerUid || ''),
    nativeOnly: '1',
    limit: String(limit),
  });
  if (Number(offset) > 0) {
    params.set('offset', String(Math.trunc(Number(offset))));
  }
  if (order === 'price-desc') params.set('order', order);
  return getJson(`/api/marketplace-listings?${params}`, {
    ...(gameId ? { game: gameId } : {}),
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/**
 * The owner's book stamp (listing count + last change) for MyPokoin
 * revalidation: one index read, `private, no-store`. '' from an API that
 * predates it, so the caller reads the whole book as before.
 */
export async function fetchSellerListingsStamp(sellerUid, token, { game: gameId } = {}) {
  // limit=1: an API without stamp=1 answers one row, not a page.
  const params = new URLSearchParams({ sellerUid: String(sellerUid || ''), stamp: '1', limit: '1' });
  const data = await getJson(`/api/marketplace-listings?${params}`, {
    ...(gameId ? { game: gameId } : {}),
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
  return typeof data?.stamp === 'string' ? data.stamp : '';
}

/**
 * The seller's storage boxes, newest first, each with its next free slot
 * (`next.slot` is the `·stack·position` suffix). The server counts every
 * card that still sits in the box: all games, active, paused and inactive
 * rows. With `box`, also that box's rows and its `next` slot.
 */
export function fetchSellerBoxSlots(sellerUid, token, { box = '', stackSize = 1, id = '' } = {}) {
  const params = new URLSearchParams({
    action: 'box-slots',
    sellerUid: String(sellerUid || ''),
    stackSize: String(Math.max(1, Math.trunc(Number(stackSize)) || 1)),
  });
  const name = String(box || '').trim();
  if (name) params.set('box', name);
  // An own listing id also returns where it is stored (`listing.location`).
  if (id) params.set('id', String(id));
  return getJson(`/api/marketplace-listings?${params}`, {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/**
 * Every live listing of a seller, paging past the API's 1,000-row cap
 * (a seller with 1,463 listings saw only the first 1,000). Rows are deduped by id.
 */
export async function fetchAllSellerListings(sellerUid, token, { pageSize = 1000, maxPages = 20 } = {}) {
  const seen = new Set();
  const all = [];
  for (let page = 0; page < maxPages; page += 1) {
    const data = await fetchSellerListings(sellerUid, token, { limit: pageSize, offset: page * pageSize });
    const rows = data?.listings || data?.items || [];
    for (const row of rows) {
      const id = String(row?.id || row?.listingId || '');
      if (id && seen.has(id)) continue;
      if (id) seen.add(id);
      all.push(row);
    }
    if (rows.length < pageSize) break;
  }
  return { listings: all };
}

/** Owned-card totals for the signed-in user. Uid comes from the bearer only. */
/** Download seller stock as CSV (PowerTools / Cardmarket / CardTrader). */
export async function exportStockCsv(format, token) {
  const res = await fetch(`/api/marketplace-listings-csv?format=${encodeURIComponent(format || 'powertools')}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || `Export failed (${res.status})`);
  }
  return res.blob();
}

/** Import stock CSV. dryRun defaults true on the server. */
export async function importStockCsv({
  csv,
  format,
  stackSize = 1,
  priceMode = 'eur_to_pkn',
  dryRun = true,
  preserveLocation = false,
  cardtraderIntent = '',
  token,
}) {
  return getJson('/api/marketplace-listings-csv', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ csv, format, stackSize, priceMode, dryRun, preserveLocation, cardtraderIntent }),
  });
}


export function fetchCollectionSummary(token) {
  return getJson('/api/marketplace-collection-summary', {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/** Full owned holdings for the MyPokoin Collection tab. Uid comes from the bearer only. */
export function fetchOwnedCollection(token) {
  return getJson('/api/marketplace-collection', {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
  });
}

/** Red-cross remove: drops one copy of a physical holding; doc deleted at zero. */
export function removeCollectionItem({ itemId, quantity = 1 } = {}, token) {
  return getJson('/api/marketplace-collection?action=remove', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${token}`,
    },
    body: JSON.stringify({ itemId, quantity }),
  });
}

export function fetchPortfolio({ id = '', limit } = {}) {
  const cap = Number.isFinite(Number(limit))
    ? Number(limit)
    : (isPokemonGame() ? 400 : 2000);
  const params = new URLSearchParams({ limit: String(cap) });
  if (id) {
    params.set('id', String(id));
  }
  return getJson(`/api/marketplace-portfolio?${params}`);
}
