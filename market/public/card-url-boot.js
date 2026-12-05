if ("serviceWorker" in navigator) {
  navigator.serviceWorker.getRegistrations().then(function (regs) {
    regs.forEach(function (r) { r.unregister(); });
  });
}

// Path slugs from market/src/game.js. Pokemon stays unprefixed.
// Subdomains match gameIdFromHost (onepiece.* / riftbound.*).
var GAME_API = {
  "one-piece": "one_piece",
  "riftbound": "riftbound",
  "magic": "magic",
  "yugioh": "yugioh",
  "lorcana": "lorcana",
  "flesh-and-blood": "flesh_and_blood",
  "digimon": "digimon",
  "dragon-ball-super": "dragon_ball_super",
  "vanguard": "vanguard",
  "star-wars": "star_wars",
  "union-arena": "union_arena",
  "gundam": "gundam",
  "sorcery": "sorcery",
  "palworld": "palworld",
  "cyberpunk": "cyberpunk",
  "weiss-schwarz": "weiss_schwarz",
  "force-of-will": "force_of_will",
  "world-of-warcraft": "world_of_warcraft",
  "battle-spirits-saga": "battle_spirits_saga",
  "final-fantasy": "final_fantasy",
  "star-wars-destiny": "star_wars_destiny",
  "the-spoils": "the_spoils",
  "my-little-pony": "my_little_pony",
  "dragon-born": "dragon_born"
};

// Optional game prefix, then /marketplace/{lang}/cards/{id}/{slug}.
// Lang keeps the old 2-letter (and en-us) shape and adds zht.
var CARD_BOOT_RE = /^\/(?:([a-z0-9-]+)\/)?marketplace\/(zht|[a-z]{2}(?:-[a-z]{2})?)\/cards\/(\d+)(?:\/([^/?#]+))?$/i;

// The desk's own id rule (market/src/card-id.js), written in the plain style this
// classic script needs. A route number that cannot be a card is a typed-in digit
// string: prefetching it and then replacing the address bar turns the desk's
// "not found" answer into a silent redirect.
var PROVISIONAL_CARD_OFFSET = 999000000;
var LARGEST_SAFE_ID = 9007199254740991;

function isPublicCardId(value) {
  var id = String(value === undefined || value === null ? "" : value);
  if (!/^\d+$/.test(id)) return false;
  var digits = Number(id);
  if (digits <= 0 || digits > LARGEST_SAFE_ID) return false;
  if (digits < PROVISIONAL_CARD_OFFSET) return true;
  // The stamp form is the offset plus a doubled leftover id, so the excess is a
  // positive even number below the offset. Other values in that range are invented.
  var stamped = digits - PROVISIONAL_CARD_OFFSET;
  return stamped > 0 && stamped % 2 === 0 && stamped < PROVISIONAL_CARD_OFFSET;
}

function hostApiGame(hostname) {
  var host = String(hostname || "").toLowerCase().split(":")[0];
  if (host === "onepiece.pokoin.com" || host.indexOf("onepiece.") === 0) return "one_piece";
  if (host === "riftbound.pokoin.com" || host.indexOf("riftbound.") === 0) return "riftbound";
  return "";
}

/**
 * The desk's first fetchCard / fetchCanonicalPath, as a same-origin URL.
 * Query order matches URLSearchParams then withGameQuery's &game=.
 * Headers match gameRequestHeaders so the edge cache key
 * (path + search + x-pokoin-game + x-pokoin-host) is the same request.
 */
function cardBootPlan(pathname, hostname) {
  var path = String(pathname || "").replace(/\/$/, "");
  var match = path.match(CARD_BOOT_RE);
  if (!match) return null;
  var gameSlug = (match[1] || "").toLowerCase();
  if (gameSlug && !GAME_API[gameSlug]) return null;
  var lang = match[2].toLowerCase();
  var id = match[3];
  if (!isPublicCardId(id)) return null;
  var slug = match[4] || "";
  // /cards/{id}/versions is the versions page, not a card with the slug "versions":
  // canonicalising it replaced the URL with the card desk.
  if (slug.toLowerCase() === "versions") return null;
  var apiGame = gameSlug ? GAME_API[gameSlug] : hostApiGame(hostname);
  var host = String(hostname || "").toLowerCase().split(":")[0];
  var pageParams = new URLSearchParams();
  pageParams.set("cardId", id);
  pageParams.set("lang", lang);
  if (slug) pageParams.set("slug", slug);
  var pageUrl = "/api/marketplace-card-page?" + pageParams.toString();
  var urlParams = new URLSearchParams();
  urlParams.set("cardId", id);
  urlParams.set("language", lang);
  var urlUrl = "/api/marketplace-card-url?" + urlParams.toString();
  if (apiGame) {
    var gameQuery = "&game=" + encodeURIComponent(apiGame);
    pageUrl += gameQuery;
    urlUrl += gameQuery;
  }
  var headers = { Accept: "application/json" };
  if (apiGame) {
    headers["x-pokoin-game"] = apiGame;
    headers["x-pokoin-host"] = host;
  }
  return {
    pageUrl: pageUrl,
    urlUrl: urlUrl,
    headers: headers,
    lang: lang,
    id: id,
    slug: slug,
    apiGame: apiGame
  };
}

// The SPA calls api.pokoin.com (extension-auth-bridge.js PUBLIC_API_ORIGIN), not
// same-origin /api: prefetch that exact URL so the desk read is a browser-cache
// hit (card-page max-age=10) instead of a second request through the Worker.
var API_ORIGIN = "https://api.pokoin.com";

// The canonical path replaces the address bar, but the visitor's own query and hash
// (?mypokoinPreview, ?utm_source=…) belong to the page and ride along.
function canonicalUrlKeepingQuery(next, search, hash) {
  var target = String(next);
  if (/[?#]/.test(target)) return target;
  return target + (search || "") + (hash || "");
}

function startCardUrlBoot() {
  if (typeof location === "undefined" || typeof fetch !== "function") return;
  var plan = cardBootPlan(location.pathname, location.hostname);
  if (!plan) return;
  fetch(API_ORIGIN + plan.urlUrl, {
    headers: plan.headers
  }).then(function (res) {
    return res.ok ? res.json() : null;
  }).then(function (data) {
    var next = data && (data.canonicalPath || data.canonical_path);
    if (!next) return;
    var clean = String(next).split(/[?#]/)[0].replace(/\/$/, "");
    if (clean && clean !== location.pathname.replace(/\/$/, "")) {
      history.replaceState(history.state, "", canonicalUrlKeepingQuery(next, location.search, location.hash));
    }
  }).catch(function () {});
  // One card-page prefetch. The desk's fetchCard uses this same URL and
  // the same game headers, so the edge serves that response instead of
  // building the page again.
  fetch(API_ORIGIN + plan.pageUrl, {
    headers: plan.headers
  }).then(function (res) {
    return res.ok ? res.json() : null;
  }).then(function (data) {
    preloadDeskHero(data && data.card && data.card.deskArtUrl);
  }).catch(function () {});
}

// The desk hero scan, ~2 s before the entry chunk could name it. The card
// page computes the exact URL the desk <img> requests (api.js deskArtUrl),
// so the <img> reuses this download.
function preloadDeskHero(url) {
  if (typeof url !== "string" || !/^https:\/\/cdn\.pokoin\.com\//.test(url) || typeof Image !== "function") return;
  var img = new Image();
  img.fetchPriority = "high";
  img.decoding = "async";
  img.src = url;
  window.__pokoinDeskHero = img;
}

if (typeof location !== "undefined" && typeof fetch === "function") {
  startCardUrlBoot();
}
