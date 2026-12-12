# Pokoin API map

Public marketplace API runtime is one **native Rust** binary on the **Pi**
(`pokoin-rust-api.service`, `/srv/pokoin/rust/current`): the edge on
`127.0.0.1:18079` (api.pokoin.com), the API on `127.0.0.1:18082`, the CDN on
`:18081` and ct-deals on `:18090`. Source: `pokoin-rust/`. Runtime, release
and rollback: [RUST_RUNTIME.md](RUST_RUNTIME.md). `pokoin.com/api/*` goes to
`https://api.pokoin.com/api/*` — **not** serverless functions. The Node API
(`pokoin-oracle-api`) is retired; do not add Node handlers.

## PKN pause switches

Four independent switches read once when the API starts and logged as one
line (`pkn_purchases=… pkn_payouts=… pkn_top_ups=… pkn_card_sales=…`); a
change needs a restart, not a new build. Values are trimmed and
case-insensitive: `open` or missing/empty runs as now, `paused` refuses, and
any other value counts as `paused` and logs an error with the setting name. A
refusal happens before any write, lock, send, mark-used or chain call, and a
repeat of a known `clientOrderId` / `requestId` still gets its first answer.
`GET /api/marketplace-seller-settings` answers `pknPaused: { purchases,
payouts, topUps, cardSales }` on every form (a missing field means false,
older API). The field is display-only: `POST
/api/marketplace-seller-settings` ignores it and never stores it, and each
refused route reads the switch itself.

| Setting | While `paused` |
| --- | --- |
| `PKN_PURCHASES` | PKN orders (`POST /api/marketplace-orders`) and card checkouts that ask the PKN balance as a discount are refused **409** `pkn_paused`; `POST /api/marketplace-checkout-quote` answers with no voucher and no discount. Card payment without the discount works. |
| `PKN_PAYOUTS` | `POST /api/request-pkn-withdraw` and the `quote` and `request` of `/api/wpkn-exchange/{action}` and `/api/crypto-pkn-sale/{action}`, both directions, are refused **409** `pkn_payouts_paused` before the balance lock, the marker, the record or the chain call; the balance is unchanged. The `status` action of each, the balance and activity reads and `GET /api/wpkn-pkn-quote` still work. While `CRYPTO_PKN_SELL_ENABLED` is off, the sale route answers 403 first. |
| `PKN_TOP_UPS` | `POST /api/top-up-account-balance` is refused **409** `pkn_top_ups_paused` in both forms (with a transaction id, and `reconcileRecent`), before the wallet read, any chain call or the deposit claim. Buying PKN with crypto is a top-up from a wallet, so the `quote` and `request` of `/api/crypto-pkn-purchase/{action}` are refused by the same switch and code, with a text of their own; its `status` action still works. A refused transaction id works normally once the switch is open again. |
| `PKN_CARD_SALES` | A new card purchase of PKN (`POST /api/create-pkn-checkout-session` without `checkoutSessionId`) is refused **409** `pkn_card_sales_paused` before the package check and before any call to Stripe, so no new checkout starts. The return from Stripe — the same route with `checkoutSessionId` — and Stripe's own report of a paid session still credit the PKN; nothing about a payment already made changes. |

## Clients vs shared backend

```text
Pokoin Web (this repo, market/) ──┐
                                  ├──> Shared Pokoin API on Raspberry Pi
CardVault app (Flutter) ──────────┘     api.pokoin.com
```

| Client | Repo | Role |
| --- | --- | --- |
| **Pokoin Web** | `gvitolocs/pokoin` (this repo) | Website / Solid SPA |
| **CardVault** | `gvitolocs/cardvault` | Android/iOS app client |
| **Pokoin API** | **Shared backend** on Pi | Auth, marketplace BFFs, listings, recents, … |

The backend is **not** “the CardVault backend” and **not** website-only.
Both clients use the same Firebase-bearer contracts on `api.pokoin.com`.
Deploying the shared API is **not** deploying the CardVault app (and not
`scripts/deploy-web.sh`).

Pi hosts the API **runtime**. Writers, dump ingest, and leftover pipelines
follow [GAMES.md](GAMES.md) (nezopt writer, Oracle GET hop, etc.) — the Pi
runtime does not imply every database lives on the Pi.

## Who owns what (strangler / overlay)

| Layer | Location | Notes |
| --- | --- | --- |
| Runtime host | Pi `pokoin-rust-api.service` | Releases under `/srv/pokoin/rust/releases/`, `current` symlink; installer `scripts/install-pokoin-rust.py` |
| Overflow | nezopt k3s `pokoin-overflow` | Same Rust commit built for x86_64; Cloudflare LB origin (Pi 0.9 / NEZ 0.1). [NEZOPT_OVERFLOW.md](NEZOPT_OVERFLOW.md) |
| **Shared Pokoin domain APIs** | **this repo** `pokoin-rust/` (route crates under `crates/`, app and jobs in `apps/api`) | Deployed with `scripts/deploy-pokoin-rust.sh` from the exact `origin/main` commit |
| Retired | Node `pokoin-oracle-api` (CardVault `pokemon_card_vault/api` base + this repo's former `server/` overlays) | Stopped and disabled on 2026-10-09; sources removed from this repo |
| CardTrader market dump | Oracle `cardtrader-oracle-api` | Global marketplace snapshots — not seller inventory. Still Node: [rust-migration/NODE_REMAINING.md](rust-migration/NODE_REMAINING.md) |

**New shared API functionality belongs in `pokoin-rust/`**, deployed with
`scripts/deploy-pokoin-rust.sh`. Do not implement or deploy shared backend
features from the CardVault app project, and do not add Node handlers.

Oracle `pokoin-marketplace` is the CardTrader dump / Postgres **writer**, not the
public first hop. Topology: [GAMES.md](GAMES.md). Non-Pokemon **ingest** APIs
are Oracle `127.0.0.1:18082` `/api/ingest/{game}` writing isolated 15T
databases. Pokemon stays on this Pi map. Plan: [MULTIGAME_REIMPORT.md](MULTIGAME_REIMPORT.md).

### CardTrader seller inventory (Pokoin-owned)

| Route | Role |
| --- | --- |
| `POST /api/cardtrader-connect` | Validate token, encrypt, register order webhook, run initial inventory reconcile |
| `GET /api/cardtrader-status` / `GET /api/cardtrader-sync` | Connection + last sync summary |
| `POST /api/cardtrader-sync` | Full inventory reconcile (`GET /products/export`) |
| `POST /api/cardtrader-webhook/:uid` | Order sale stock gate → linked Pokoin qty (idempotent) |
| `GET\|POST /api/seller-api-grants` | Signed-in seller creates and revokes API tokens for inventory apps ([SELLER_API.md](SELLER_API.md)) |
| `POST /api/cardrails/connector` / `POST /api/seller-api/v1` | An app with a seller's `pkn_` grant: connect, locations, listings, stock, list, sales, webhook URL. Pokoin posts signed stock and order webhooks back |
| `GET /api/cardtrader-assets` | Signed-in seller's CardTrader 1-Day Ready inventory as dashboard assets |
| `GET /api/cardtrader-zero` | CardTrader Zero picking list: weekly merged `paid` Zero order + `hub_pending` Zero sales, with MyPokoin locations ([CARDTRADER_ZERO.md](CARDTRADER_ZERO.md)) |
| `POST /api/cardtrader-zero-pick` | `action: pick\|undo` of one copy: Postgres `cardtrader_zero_picks`, finalize (empty copy leaves its box) or swap (picked identical copy −n, sold copy +n, both outbox events in one transaction); issues / `reset` / unlinked lines stay on Firestore ([CARDTRADER_ZERO.md](CARDTRADER_ZERO.md)) |
| `GET /api/cardtrader-zero-picked` | Seller's picked Zero copies, newest first, 100 a page (`offset`); not listings, never stock |
| `POST /api/cardtrader-zero-sort` | Save the Zero picking sort (Power Tools sort model, ≤ 4 levels) and `smartLocations`; no CardTrader / Power Tools call |
| `POST /api/cardtrader-zero-pt-sort` | User-triggered Apply sort: Power Tools `updateSorting` of the picking list (confirmed count, throttled, never retried; `dryRun` reads only) |
| `GET/POST/DELETE /api/powertools-connect` | Optional Power Tools session (encrypted jwt only) for the Zero list's Power Tools overlay |

Invariant: **CardTrader inventory ⊆ Pokoin inventory**. Pokoin-only listings are
never modified by reconcile. Incomplete/failed CT exports never trigger
destructive “missing product” removal (CT has no product-delete webhook).
Order webhook is the immediate path; the Pi
`pokoin-rust-job-cardtrader-seller-reconcile.timer` repairs webhook registration and
runs a complete-export safety reconcile every five minutes. Full incident,
idempotency, formal model, and operations:
[CARDTRADER_SELLER_SYNC.md](CARDTRADER_SELLER_SYNC.md).
Linked `ct:` quantity changes emit `cardtrader_synced`, not native sold events;
the CardTrader sold-comps pipeline is the sole sale-price evidence.

Tokens: CardTrader app tokens are RS256 JWTs. `clean_token`
(`pokoin-rust/crates/external/src/cardtrader/client.rs`) and
`market/src/cardtrader-token.js` (Profile panel) drop whitespace, a `Bearer `
prefix, quotes, and text a password manager filled in before the paste; the
panel is a masked `type="text"` field (not `type="password"`) and names the
pasted token's app + issue time before Connect. CardTrader answers 401
`error_code: unauthorized` for any bad token → **400**
`code: cardtrader_token_rejected`; a 403 without that JSON body is an edge
block → **502** `code: cardtrader_blocked`. Each rejection logs
`cardtrader token rejected` with CT `requestId` and a non-secret fingerprint
(length, sha256 prefix, `sub`, app `name`, `iat`, signature bytes,
`complete`) — never the token. `complete: false` means a cut-off or extended
paste; `complete: true` means a revoked or regenerated token.

1-Day Ready accounts: CardTrader names their app `<user> 1-Day Ready App
<stamp>` (`GET /info` `name`). That stock sits in CardTrader's warehouse and
CardTrader lists and ships it, so it is **never** a Pokoin listing. Connect and
every sync detect the account type (`metadata.oneDayReady`; an unknown type
publishes nothing) and mirror the export into
`marketplace_cardtrader_1dr_assets` (scripts/sql/091) instead of
`marketplace_user_listings`; earlier imported copies are set `inactive`, their
`import` product links dropped, and card price summaries refreshed. The
dashboard shows them as **CardTrader 1-DR** (Portfolio line + panel via
`GET /api/cardtrader-assets`), and Pokoin never pushes a listing into such an
account (`409 cardtrader_one_day_ready`; the desk disables the CardTrader
target). Switching back to a normal token re-activates hidden imports.

Deploy note: the seller sync ships in the Rust release
(`scripts/deploy-pokoin-rust.sh`); the periodic reconcile is the native job
`pokoin-rust-job@cardtrader-seller-reconcile` (`deploy/systemd/`).


**Navigate live**

| URL | What |
| --- | --- |
| `GET /api/__contract` | Web/Flutter identity, images, page BFFs, route families |
| `GET /healthz` | Pipeline: Postgres and Redis are required; Pi CDN is degraded. **503** if Postgres or Redis is down. Not a liveness ping (that is `/livez`). Page BFFs never return `ECONNREFUSED` / `127.0.0.1:5432`; they return **503** `{error:"We are working on a solution."}`. SPA swaps to `WorkingOnIt`. Uptime mail from **nezopt** (`scripts/pokoin-uptime-mail.sh`) goes to `vitologiuseppe17@gmail.com` on down / recovery after **two consecutive** 2-minute samples (so a single CDN `/health` timeout does not spam Gmail). |
| `GET /api/__routes` | Every hosted handler + `family` |
| `GET /api/__routes?group=1` | Same list grouped |
| `GET /api/__routes?family=page-bff` | One family |

Routes are registered in `pokoin-rust/apps/api/src/main.rs` and the route
crates; the opt-in manifest served by `/api/__routes` is
`pokoin-rust/apps/api/fixtures/route-manifest.json`. `/api/__routes` answers
only with `POKOIN_EXPOSE_ROUTE_MANIFEST=1`.

**Human docs (contracts; some still live under the legacy CardVault tree)**

- CardVault `pokemon_card_vault/docs/react-api-architecture.md` — contract (legacy location)
- CardVault `pokemon_card_vault/docs/react-page-apis.md` — home / search / card / set BFFs
- CardVault `pokemon_card_vault/docs/pokoin-api.md` — auth examples
- This repo [rust-migration/api-route-inventory.json](rust-migration/api-route-inventory.json) — every route the Node runtime served, with params and dependencies
- This repo [GAMES.md](GAMES.md) / [DEPLOY.md](DEPLOY.md) — topology and how to deploy
- pokoin-web `docs/ARTISTS.md` — leftover artists PK vs public `card_id` display cache

**Recently Seen (shared)**

| | |
| --- | --- |
| Contract | `GET/PUT/POST /api/marketplace-recents` with **explicit** `game` (`pokemon` \| `one_piece` \| `riftbound`) |
| Source | `pokoin-rust/crates/commerce` (`/api/marketplace-recents`) |
| Deploy | `scripts/deploy-pokoin-rust.sh` |
| Schema | `scripts/sql/090_marketplace_user_recents_game.sql` on **nezopt writer** only |
| Auth | Firebase bearer → server uid; never client uid |
| Isolation | SQL `WHERE user_uid AND game`; cards validated in that game’s catalog |

Bare calls without `game` / satellite Host / `x-pokoin-game` return **400** (no
silent Pokemon default). Older app builds that only used Firestore
`user_card_recent_views` are unaffected until they adopt this API.

**Web page BFFs (pokoin-web)**

| Page | API |
| --- | --- |
| Home | Rails vector: Worker `GET /api/marketplace-home` on pokoin.com (origin `api.pokoin.com`), else Pi `GET /api/marketplace-rails`, else Pi `GET /api/marketplace-home-page`. Recents: 24 ids per game locally (`pokoin.recentCardIds.{game}`), signed-in `GET/PUT/POST /api/marketplace-recents?game=` (`marketplace_user_recents` PK `(user_uid, game)`). Do not use Flutter `api.pokoin.com/api/marketplace-home` (~170 KB). **No Supabase.** First paint: [HOME_FIRST_PAINT.md](HOME_FIRST_PAINT.md). |
| Search | `GET /api/marketplace-search-page` + `GET /api/marketplace-suggest` (print_language; western tie-break on equal Meili score; suggest ids can stay hot for search-page). Satellite games have no Meili: SQL requires every typed word inside the row's own name/expansion/text, hyphen aside, so `luffy op01` and `luffy op-01` are one search. |
| Scan | `POST /cardscan/identify?catalog=pokemon_generic` — leftover-JPEG singles like old Milo; live default is TCGPlayer. Desk uses `public_id`. Leftover `ct_id` × 2 if `public_id` is missing. [SCAN.md](SCAN.md), [MARKET.md](MARKET.md) |
| Extension auth | `/extension/auth-bridge` — Firebase ID token `postMessage` (`pokoin-auth-token` / `accessToken`) for the Chrome extension. Not an API. Skip marketplace chrome. |
| Card | Desk first paint from the URL slug (no BFF). `GET /api/marketplace-card-page` hydrates in the background (`version` / `card.version` is the CLIP `pokoin_version_sets` key; `versionCount` is `member_count`, the **same-artwork** count; `rarities` is same English name + expansion for the desk `<select>`; `card.artist` is denormalized on candidates by public `card_id`). Set-symbol circles under the scan are `GET /api/marketplace-version-set?cardId=` (this illustration’s expansions), refetched when the select changes. Listings are a parallel `GET /api/marketplace-listings` (`listings-cache.js`; empty `[]` is a hit — invalidate after POST). Seller username on a Shop row opens `/marketplace/{lang}/users/{username}` (`GET /api/marketplace-listings?sellerUsername=&nativeOnly=1`; resolve `seller_uid` from `marketplace_user_listings.seller_name` first, Firebase `usernames` / `usernameLower` only when that misses). Related cards on the desk cap at **12** tiles. Sold-price graph loads `GET /api/marketplace-card-sales?cardId=&slices=1` (every stored daily combination). Price-source graph loads `GET /api/marketplace-card-price-history?cardId=&from=&to&fields=graph` (`cmCondition`/`cmLanguage` facet its `cardmarketOffers` line). Its `tcgplayerConditions` line is TCGplayer's own market price of one grade of one printing, in PKN, read from `tcg_condition_daily` in tcgprices on a pool of its own; it is drawn only while the visitor picked a grade (`pkCondition`), because the web always sends `cmCondition` — it defaults to NM — and that chip cannot tell a pick from "Any condition", so a request without `pkCondition` answers `not_asked` and reads nothing. Its statuses are `ok`, `empty`, `no_condition_data`, `not_asked`, `unsupported_game`, `unsupported_language`, `unsupported_condition`, `unavailable`, `unconfigured`; only the last two are an outage, and only an outage answers `cache-control: no-store`. Its `pokoin` line is the cheapest live Pokoin listing per day, and `pkCondition` (`NM`\|`SP`\|`MP`\|`PL`\|`Poor`) plus `pkLanguage` (a `LIST_LANGS` code) narrow it to the desk's own chips; `reverse=1` rides with them and alone it does not. A stored row is folded through `moodCondition`/`offerLanguage` and matched **exactly** — `market/src/card-desk.js:99`, the same rule `matchDeal` uses for the headline — so a faceted line is that grade and that language, not that grade or better. An unsaid or empty part filters nothing, and the block answers `condition`/`language`/`reverse` (`null` for a part that did not filter) so the page knows what it drew. Limit: the events table stores no facet, so the read joins `marketplace_user_listings` for `condition`/`language`/`reverse`; a listing whose row no longer exists has an unknown facet — still counted unfaceted, left out of a faceted line. Filter toggles stay local (`sold-sales.js`). `localStorage` `pokoin.cardSales.v11.` paints first (TTL 15 days) then the desk refetches so a new persist day is not frozen. Header last-day PKN is the current local series (`lastMedianPkn`). Japanese/Korean printings keep Asian langs only in the SPA. Graph geometry: `market/src/sold-graph.js`. |
| Protection | `/protection`. Physical checkout escrows site PKN. Confirm delivery on `/orders` releases the seller. No-ship after 7 days refunds the buyer. Disputes: first reply 48 hours, decision 5 business days. |
| Versions | `{canonicalPath}/versions` — title is `{name} - {set}` with the rarity count once beside it. **Rarity Lineup** (rarities in this set), then CLIP printings grouped by TCG era (Mega Evolution through Original; see [TCG_ERAS.md](TCG_ERAS.md)). Tile price is listed cheapest from `cheapest_homepage_cache_blueprint`, then last-day sold median for leftovers. Map: [VERSIONS.md](VERSIONS.md). |
| Set desk | Skeletons until `fetchExpansionCards` finishes (`hasMore === false`). Walk is `GET /api/marketplace-expansion-page?slug=&limit=48` pages. SQL leftover `card_id` desc is not shown. Default sort Number, Official when a checklist exists (Celebrations, Lost Origin). Homepage webps then load 12 at a time from that order. The next 12 wait for a scroll. [MARKET.md](MARKET.md#set-desk-first-paint). |
| Sets index | `GET /api/marketplace-expansion-page?limit=2000` (era catalog in `Sets.jsx` / `set-logos.js`). Watchtower slugs → `/card-images/expansions/wordmarks/{slug}.png`; leftover slugs → `/card-images/expansions/logos/{slug}.png`. Reverse-holo variants stay hidden unless the filter query matches. |
| Portfolio / Explore | `GET /api/marketplace-portfolio` (Pokoin catalog + native PKN overlay; `?id=` public id or leftover `ct_id`; `?game=` OP/RB). Never CardTrader leftover images. Never USD. |

Set lede uses `expansion.cardCount` / `total`. That is stored
`catalog_card_count` (grid singles with art), not TCGDex printedTotal.
The desk does **not** flash 48 leftover-id tiles; skeletons stay up until
the walk completes. [MARKET.md](MARKET.md#set-desk-first-paint). Schema:
`oracle-postgres/schema/029_marketplace_set_catalog_counts.sql`. Refresh:
`SELECT public.refresh_marketplace_set_catalog_counts();`.
`expansion.nationality` is `pokoin_pokemon_expansions.nationality`
(japanese / chinese / western / …). JP/CN circle flags go **left of**
`h1.page-title` only; [PRINT_FLAGS.md](PRINT_FLAGS.md).

**Silver CT / CM / VT** (Best Deal pills; Firestore Silver **or** `pokoin.auth.session`)

Silver is an unexpired `silverUntil` (365 days from purchase) or an admin; admins are permanent.

| Pill | Behavior |
| --- | --- |
| CT | SPA opens leftover `https://www.cardtrader.com/en/cards/{ct_id}` in a new tab with `noopener,noreferrer` (no Pokoin referrer). Lookup fallback `GET /api/cardtrader-redirect?format=json` then the same open — the browser never 302s through pokoin.com. Sanji `818358` → `409179`. Do not spoof Google as the referrer. |
| CM | `GET /api/cardmarket-redirect?id={publicId}&format=json` then `window.open`. Pokemon: stored/product URL, else Singles search **name + collector** (`dawn 129`, same fields as VT). OP/RB: Cardmarket `Products/Search` `{name} {number}`. Probing cardmarket.com from this datacenter is Cloudflare **403**; the buyer's browser is not. |
| VT | Vinted Italy catalog. SPA `search_text` is **name + collector hash** (`Gumshoos 184`, not `Gumshoos` and not English set name) plus `catalog[]=4824` (Hobby e collezionismo). Vinted ANDs tokens; `Pokemon Gumshoos 184 Destined Rivals` is 0 hits. OP: `One Piece Card Game {name} {number}`. RB: `Riftbound TCG {name} {number}`. |

**Workers in this repo** (`workers/`)

| Worker | Job |
| --- | --- |
| `pokoin-origin` | OG HTML for card paths, plus homepage rails Cache API (`marketplace-home.js`). Origin 530 / Cloudflare 1033 becomes the working page, not tunnel copy. |
| `pokoin-working` | **No routes since 2026-10-01** (it ran on every `api.pokoin.com` request, ~68% of the free 100k Worker requests/day, in front of the edge cache). During a Pi outage API clients get Cloudflare 530/1033; the SPA shows its own working page (`market/src/working-page.js`). API reads are edge-cached by zone Cache Rules (public `Cache-Control`, no `Authorization`). |
| `pokoin-shortlink` | `/{digits}` → canonical card path |
| `marketplace-home` | Edge rails vector + `marketplace-card-tiles`. Origin is `https://api.pokoin.com`. `marketplace-card-tiles?ids=` answers every requested card with its live quote, not only the cards the rails read model happens to hold. |
| `marketplace-card-og` | OG **HTML** for link-preview bots (not an image file). Leftover image rewrite; `?og=1` / `?bot=1`; satellite hosts. |

**This repo also**

- `market/src/api.js` — SPA client
- `vercel.json` — SPA routes + `/api/*` rewrite
- `pokoin-rust/` — the shared Pokoin API (native Rust: routes, edge, CDN, jobs)
- `scripts/sql/` — marketplace SQL applied on the **nezopt writer** primary (`pokoin-marketplace-postgres-15t`). The Pi API reads a streaming replica (`127.0.0.1:5432`). Never migrate or dump-write on the replica.
