# Native Pokoin runtime

The production backend is native Rust across catalog, accounts, commerce, integrations, jobs, edge and CDN (cutover 2026-10-09). The Node API, edge, CDN, ct-deals server and Node timer jobs are stopped and their sources are no longer in this repository. Node is restricted to development, builds and isolated references (production rule in AGENTS.md). What still runs on Node, and the proposed replacement for each piece, is in [rust-migration/NODE_REMAINING.md](rust-migration/NODE_REMAINING.md).

## Topology on the Pi

One systemd unit, `pokoin-rust-api.service` ([deploy/systemd/pokoin-rust-api.service](../deploy/systemd/pokoin-rust-api.service)), runs `/srv/pokoin/rust/current` as user `nes`:

| Listener | Serves |
| --- | --- |
| `127.0.0.1:18079` edge | `api.pokoin.com` and `api2.pokoin.com` (cloudflared). Public GET micro-cache with request coalescing, sitemaps from `/srv/pokoin/seo`, `/livez` and `/readyz`. API paths go to the in-process router; `/card-images/*` goes to the in-process CDN. |
| `127.0.0.1:18082` API | The same router, for loopback health checks and smoke tests. |
| `127.0.0.1:18081` CDN | `cdn.pokoin.com`: disk objects under `/srv/pokoin/card-images/objects`, misses fall back to nezopt `:18088`. |
| `127.0.0.1:18090` ct-deals | The static ct-deals build in `/srv/pokoin/ct-deals/current/dist`. |

Native jobs run as `pokoin-rust-job@<name>.service` (`/srv/pokoin/rust/current job <name>`, one `flock` per job so runs never overlap), started by these timers:

| Timer | Job | Every |
| --- | --- | --- |
| `pokoin-rust-job-cardtrader-seller-reconcile.timer` | connected-seller CardTrader reconcile and webhook repair | 10 min after the last run ends |
| `pokoin-rust-job-eur-orders-sweep.timer` | expire stale Stripe holds, recover missed payments | 5 min |
| `pokoin-rust-job-referral-reconcile.timer` | Invite & Earn payouts | 10 min |
| `pokoin-rust-job-search-delta.timer` | Redis Search `pokoin:cards` delta | 2 min |

`MemoryMax=300M` in `pokoin-rust-job@.service` is not enforced on the Pi: its kernel command line has `cgroup_disable=memory`, so a job that grows only shows up as swap.

`job search-reindex` rebuilds the Redis Search index in full; run it by hand on the Pi, or let the nezopt `search-reindex` CronJob do it for the overflow.

Data: reads go to the Pi streaming replica `127.0.0.1:5432`, writes to the nezopt writer (`MARKETPLACE_WRITER_DATABASE_URL`, TLS `verify-full`), cache and search to Redis `127.0.0.1:6380`. Environment: `/srv/pokoin/rust/pokoin-api.env` (root:nes, 0640).

The Cloudflare Load Balancer also sends about 10% of `api.pokoin.com` to the nezopt k3s overflow, which runs the same commit built for x86_64: [NEZOPT_OVERFLOW.md](NEZOPT_OVERFLOW.md).

`scripts/pokoin-pi-watchdog.sh` (every 5 min) restarts `pokoin-rust-api` when any of the four listeners is down or `/livez` fails. A degraded `/readyz` (Postgres, Redis or CDN) never reboots the host. Install it with `scripts/deploy-pokoin-pi-watchdog.sh`.

A handler panic answers `500` and logs `handler panicked` with its method and path. On SIGTERM every listener stops accepting and gets at most 10 s to finish in-flight requests (open streams included), then the process exits; the unit's `TimeoutStopSec` is 20 s. A stop that never logs `shutdown` and ends in SIGKILL means the process was stuck before the signal arrived.

## Firestore indexes for mobile activity

Before deploying the mobile order and wallet history routes, verify that these collection-scope composite indexes are ready in the target Firebase project. Retain the existing indexes.

| Collection | Account filter | Sort |
| --- | --- | --- |
| `orders` | `buyerUid` ascending | `createdAt` descending |
| `orders` | `uid` ascending | `createdAt` descending |
| `orders` | `sellerUids` array contains | `createdAt` descending |
| `marketplace_sales` | `sellerUid` ascending | `soldAt` descending |
| `ledger_entries` | `uid` ascending | `createdAt` descending |

Use the default descending document-name tie-break for each index. The emulator tests exercise the query and cursor behavior, while staging must verify the live project has the indexes. Smoke-test the profile read, name update, bought and sold lists, an order detail, and a wallet page with test accounts.

New native orders include seller membership for the indexed query. Older seller orders can be resolved through their sales rows. A historical order with neither indexed membership nor its first eligible sales row requires a data backfill to appear in seller history. An authorized seller can still open that order by ID when present on its items or shipments.

## Postgres connection budget

The nezopt writer (`pokoin-marketplace-postgres-15t`) has `max_connections` 200 (on the container's command line since it was created on 2026-10-15; also in `postgresql.auto.conf` since 2026-12-05) and also hosts all 24 satellite game databases (`pokoin_magic`, `pokoin_one_piece`, …). Every client shares that limit: the Pi, the k3s overflow pods and CronJobs, host scripts, and `docker exec psql`. On 2026-10-14 between 21:10 and 21:18 UTC the container that ran before this one — `max_connections` 120 — refused 1193 connections ("too many clients already"). Idle per-game pools of 4 connections each had piled up: 91 from nezopt itself (192.168.178.55 is nezopt's LAN IP; the Pi is .46), held by ad hoc SSH sessions, plus 27 idle overflow connections.

How the API sizes its pools:

| Pool | Cap per process | Env |
| --- | --- | --- |
| Catalog (`state.db`, the read URL) | 16 | `POKOIN_RUST_DB_POOL_MAX` |
| Domain read + write (api-common), commerce read + write | 12 each; read and write become one pool when the URLs are equal | `POKOIN_RUST_DOMAIN_DB_POOL_MAX` |
| Accounts read model + Card Rails writer | 4 + 2 | fixed |
| **Each satellite game database** | **2**, idle-closed after **45 s**, recycled after 30 min | `POKOIN_RUST_GAME_DB_POOL_MAX` (clamped 1–4), `POKOIN_RUST_GAME_DB_IDLE_SECS` (clamped 5–300) |
| Search-page gate on the catalogue pool | `pool_max / 2 / 4` concurrent requests, at least 1: on the Pi's 16 that is 2 slots, so two searches hold 8 connections and a third waits 1.5 s for a slot; on an overflow pod with 6 it is the floor of 1, and one search-page request runs 4 statements at once, so four of its six connections — from a pool of 8 up the gate holds at most half, below it the floor is what bounds it, not the half | `POKOIN_RUST_SEARCH_PAGE_SLOTS` (0 or unset = derived. The derived number `max(1, pool_max / 2 / 4)` is also the ceiling, so a larger setting is clamped down to it with one warn line at start: the setting may only ever LOWER the gate, never raise it above the reserve), `POKOIN_RUST_SEARCH_PAGE_WAIT_MS` (clamped to 0–10000; an unparsable value is the default) |

Startup: the catalog pool (`pokoin_db::pool`) connects eagerly with a 3 s acquire timeout (it was 200 ms, too short for TLS verify-full + SCRAM; sqlx retries "too many clients" every 10–40 ms inside that window). `warm_dependencies` gives it 5 s and retries with backoff: 2 s doubling to 30 s, ±25 % jitter. On 2026-10-14 one new overflow pod logged about 95 `phase=postgres` "pool timed out" retries against the full writer; a healthy rollout opens about 16 connections per new pod. `/readyz` is unchanged.

Satellite pools come from `pokoin_db::satellite_pool(url)`, one pool per database URL for the whole process. Catalog, api-common, commerce, accounts and external all share it; before this, each of those crates kept its own pool, so one process could reach about 44 connections per game. Batch jobs close a game's pool with `pokoin_db::close_satellite` once that game is done. `GET /metrics` reports `gameDbPools`, `gameDbPoolSize`, `gameDbPoolIdle` and `gameDbPoolMax`. The admin ingest (`external/src/game_ingest.rs`) still opens its own pool per run, with 4–20 connections, and closes it afterwards.

A `Gate` (`pokoin_db::Gate`) stands in front of the catalogue pool for one route: a `marketplace-search-page` read-cache miss runs its SQL inside a door of `slots` requests — `slots` is `max(1, pool_max / 2 / 4)`, derived from the catalogue pool, and `POKOIN_RUST_SEARCH_PAGE_SLOTS` may only lower it: a larger setting is clamped to the derived number with one warn line at start, because a gate wider than the reserve would hold connections the pool does not have, a later one waits `POKOIN_RUST_SEARCH_PAGE_WAIT_MS` for a slot and is then shed with `503` and `retry-after: 2`, so a slow search page no longer makes every other route meet `pool timed out` (142 of the API's 177 errors on 2026-11-19). When the edge cache holds a copy of a URL whose stale window ended at most `STALE_IF_ERROR` (600 s) ago and the origin answers 500, 502, 503 or 504, it replays that copy as `x-pokoin-edge-cache: STALE-ERROR` instead of the error, and never stores the error itself; a 501 or a 505 is the origin saying what it does not do, and it reaches the client as it is. The replay is bounded three ways: a copy answers only the game its own request resolved to (`Host`, `x-forwarded-host`, `x-original-host`, `Origin`, `Referer` and `x-marketplace-game` all select a game, and the cache key carries only `x-pokoin-game` and `x-pokoin-host`, so a satellite's failure is never answered from the Pokémon page that shares its key); an error that hands the client a `Set-Cookie` is about this request, not about the page, and is returned with its cookie; and a replayed copy loses the `x-request-id` it was stored with, because that id belongs to the request that filled the cache and the origin's own `request_log` never ran for this one. The same key across hosts is why a copy that is still fresh, or inside its stale window, is served whatever `Host` asks for: that ordinary `HIT`/`STALE` replay is keyed by the Node edge's `cacheKey` and is not changed here. Only the catalogue read routes may be answered that way, and they are named in the edge's `STALE_ERROR_PATHS`: `marketplace-card-page`, `marketplace-card-tiles`, `marketplace-search-page`, `marketplace-list`, `marketplace-suggest`, `marketplace-version-set`, `marketplace-expansion-page`, `marketplace-card-url`, `marketplace-card-versions`, `marketplace-card-sales`, `marketplace-rails` and the `marketplace-home/` rails. Every entry but `marketplace-home/` is one exact pathname, not a prefix, so a seller's `marketplace-listings` keeps its own error; a request carrying `Authorization` or `Cookie` is never keyed by this cache at all and is never answered from a copy. `GET /metrics` reports the gate as `searchPageSlots`, `searchPageWaited` and `searchPageShed`.

Ceilings on the writer (sums of caps, not typical use):

| Client | Writer ceiling | Notes |
| --- | --- | --- |
| Pi `pokoin-rust-api` | 26 (12 + 12 + 2 writer pools) | Reads and satellite databases use the Pi standby, so 0 on the writer. Typical: 3. |
| Overflow pod | 18 + 1 per satellite game in use | Every URL is the writer. Env in `infra/k3s/pokoin-overflow.yaml`: 6 / 3 / game 1 / idle 30 s. |
| Overflow, HPA 2–4 pods | 36–72 + satellites | The overflow's share. Raising `maxReplicas` spends this budget. |
| `build-lists-*` CronJob | 13 + 1 satellite at a time | 3 / 2 / game 1. They run at different minutes. |
| `search-delta`, `search-reindex` | 2 | Fixed job pools in `jobs/mod.rs` (the writer pool reuses the read pool when the URLs are equal). Explicit caps in the manifest so they never inherit 16/12 from the secret. |
| Host scripts, `docker exec psql`, ad hoc SSH sessions | unbudgeted | On 2026-10-14, the 91 idle connections from 192.168.178.55 belonged to commands in three SSH sessions from the Mac (opened 20:54:59, 21:00:44, 21:02:27). All three ended at 21:18:39, the same second those connections reset. |

At HPA 4 with two list jobs running, the ceilings add up to about 124 of the writer's 200, so the worst case stays under the limit; it did not when the writer ran at 120, which is the container the 2026-10-14 refusal above was on. If the overflow has to grow, put PgBouncer in front of the writer (transaction pooling) or raise `max_connections`; don't raise the per-pod caps. To see who holds connections: `docker exec pokoin-marketplace-postgres-15t psql -U pokoin_marketplace -d postgres -c "select client_addr, datname, state, count(*) from pg_stat_activity where backend_type='client backend' group by 1,2,3 order by 4 desc"`. `log_connections` is on, so `docker logs` shows who opened each connection.

## Code map

- `pokoin-rust/apps/api`: the binary. HTTP server by default, `job <name>` for the timers. System routes (`/livez`, `/readyz`, `/healthz`, `/api/__contract`, `/api/__routes`) are in `src/system.rs`.
- `pokoin-rust/crates/`: route crates `edge` (edge and CDN), `catalog-api`, `search-api`, `accounts`, `commerce`, `external` (CardTrader, Cardmarket, scan gateway, Power Tools, pricing), `admin-api`, `assistant-api`; domain and shared crates `catalog`, `search`, `marketplace`, `inventory`, `listings`, `sync`, `integrations`, `api-common`, `auth`, `cache`, `config`, `db`, `observability`.
- `pokoin-rust/apps/api/fixtures` and each crate's `fixtures/` hold golden contracts captured from the Node runtime, so the parity tests need no Node sources.

## Deploy

1. Merge to `main` and push. On nezopt, run `scripts/build-pokoin-rust-release.sh` (default `origin/main`; pass a sha to pin it). It checks out that commit into the one fixed release checkout `~/pokoin-deploy/rust-release`, runs `cargo test --workspace` there, builds the aarch64 artifact (`cargo build --release --target aarch64-unknown-linux-gnu -p pokoin-api` with `POKOIN_BUILD_COMMIT=<full sha>` and `POKOIN_BUILD_DIRTY=false`; the linker is set in `pokoin-rust/.cargo/config.toml`) and copies it to `pokoin-rust/target/aarch64-unknown-linux-gnu/release/pokoin-api` in that checkout.
2. `cd ~/pokoin-deploy/rust-release && scripts/deploy-pokoin-rust.sh`. It refuses anything but the clean `origin/main` checkout, copies the binary and `deploy/systemd/pokoin-rust-api.service`, and runs `scripts/install-pokoin-rust.py` on the Pi.
3. The installer checks the binary's embedded commit and digest, keeps the existing env settings, swaps the `current` symlink, restarts the unit and waits for health. A failed readiness check restores the previous binary, env file and unit. The prior release stays at `/srv/pokoin/rust/previous`; backups go to `/srv/pokoin/rust/rollbacks/`.

### Build disk on nezopt

nezopt's `/` (1.8 TB) also holds the production Postgres writer and the k3s overflow. Below ~25 GB free, kubelet reports DiskPressure and evicts every `pokoin-overflow` pod: API, cloudflared and list builders (2026-10-14 22:32–22:45 UTC). A `pokoin-rust` workspace debug build writes up to ~26 GB, and a fresh deploy checkout per commit (`~/pokoin-deploy/rust-<sha>`) used to write that every time. Several of them plus agents' builds drained 40 GB in ten minutes (2026-10-15 06:10 UTC). Rules:

- Deploy builds share two cargo targets: `~/pokoin-deploy/target-x86` for the x86_64 test gate and `~/pokoin-deploy/target-aarch64` for the Pi release. `build-pokoin-rust-release.sh` sets `CARGO_TARGET_DIR` for both, holds `~/pokoin-deploy/.rust-release.lock` so only one release build runs at a time, and runs the gate with `CARGO_INCREMENTAL=0`. It always builds in the same checkout path: cargo keys workspace crates by their source path, so one `rust-<sha>` checkout per commit would rebuild the workspace and pile up its artifacts even in a shared target. A shared target over 40 GB (`POKOIN_DEPLOY_TARGET_MAX_GB`) is wiped before the build. Override the paths with `POKOIN_DEPLOY_DIR`, `POKOIN_DEPLOY_TARGET_X86` and `POKOIN_DEPLOY_TARGET_AARCH64`.
- Don't create `~/pokoin-deploy/rust-<sha>` checkouts with their own `target/`, and never `cp -r` a target dir to seed one. To build by hand, point `CARGO_TARGET_DIR` at one of the shared targets.
- `scripts/require-free-space.sh [GB] [path]` exits 1 when less than `GB` (default `POKOIN_MIN_FREE_GB`, else 60) is free. `build-pokoin-rust-release.sh` and `build-pokoin-rust.sh` refuse to start under 60 GB. `nezopt-k3s.sh sync` refuses its overflow release build under 30 GB (`POKOIN_K3S_MIN_FREE_GB`); the pods keep the current release. Run the guard before any `cargo test --workspace` in an agent worktree too: `bash scripts/require-free-space.sh && cargo test --workspace`.
- When an agent worktree's branch is merged, delete its `pokoin-rust/target` (8–16 GB each).

Timer or job-unit changes are installed with `scripts/cutover-pi-rust.sh` (it copies `deploy/systemd/pokoin-rust-job@.service`, the job timers and the watchdog).

## Rollback

- **Rust release:** a failed install restores itself. To go back by hand, point `/srv/pokoin/rust/current` at the `previous` target and restart `pokoin-rust-api`.
- **Back to Node (emergency only):** `scripts/cutover-pi-rust.sh --rollback` re-enables the Node edge, CDN, ct-deals and API container and the Node timers that are still installed (disabled) on the Pi. It needs no Node sources from this repository; it works as long as the Pi keeps `/srv/pokoin/api` and those units. The cutover takes `pokoin-card-images.service` out of the data-disk udev rule (`/etc/udev/rules.d/99-pokoin-data.rules`, `SYSTEMD_WANTS`), because at boot the Node CDN took `:18081` and the Rust unit crash-looped; `--rollback` puts it back.

## Prebuilt pages

The slow public desks answer from `marketplace_page_snapshots` (migration `scripts/sql/114_marketplace_page_snapshots.sql`): one primary-key read, the page window cut by Postgres (`rows[a:b]`), the body assembled from stored JSON bytes, byte-identical to the live route. A snapshot the builder has not confirmed within its kind's window falls back to the live query.

| kind | route | built by (nezopt k3s CronJob, `job build-lists`) | servable for |
| --- | --- | --- | --- |
| `set`, `set-index` | `marketplace-expansion-page` (`productType=card`, and the set index) | `build-lists-sets`, every 15 min | 2 h |
| `artist` | `marketplace-artist-cards?tiles=1` | `build-lists-artists`, daily 04:30 | 2 days |
| `version` | `marketplace-version-set` | `build-lists-versions`, hourly | 6 h |
| `related` | `marketplace-related`, `related` in `marketplace-card-page` | `build-lists-related` daily 05:10, `build-lists-related-delta` every 30 min | 3 days |

`related` is a nearest-neighbour index: for every single, the 12 best cards by the SPA's `scoreRelated` weights plus same CLIP artwork, Pokédex ±2 (evolution-line proxy), era, release proximity and print language, ties broken by listed availability and popularity. Rows are list-snapshot tile rows (`cardFromCatalogRow`). Contract: `related` is an array of at most 12 tile rows, best first; absent or empty means the client uses its own picker.

`kind=species` lives in `marketplace_list_snapshots` (migrations `112`, `121`) beside `name`: `GET /api/marketplace-list?kind=species&key=<National Dex number>&format=c1v2` holds every single of that Pokémon, chosen by the catalogue's `pokedex_num` column and never by a card-name match, so the species hub paints "Giratina VSTAR" beside "Giratina"; `build-lists-artists` runs it next to `--kind=name`, and the hub unions it with the exact-name read, so a species list that is missing, stale or partial never shows fewer cards than the old path did. A key a successful grouped read did not return is deleted (a species whose last single left the catalogue stops answering), and a failed or empty read deletes nothing.

### Seller shops

`GET /api/marketplace-list?kind=seller&key=<username>&format=c1v2` serves a stored seller book (`marketplace_seller_books`, migrations `116` and `119`, `crates/commerce/src/handlers/seller_book.rs`): the whole active singles book of one shop, no row cap, c1v2. One primary-key read by `(game, username)`; no profile lookup, no stamp query, no encoding on the request. The k3s CronJob `build-lists-sellers` (`job build-lists --kind=seller`, every 2 min, against the nezopt writer) covers every configured game (listings tagged with that game in the main database; books stored there too). It writes each book's brotli-11 copy (`br`), its `version` (the ETag) and its header (photo, ship-from country), and skips a seller whose stamp (`max(updated_at)`) and profile have not moved. Answers are `public, max-age=30, s-maxage=60, stale-while-revalidate=86400`, `br` when stored; a book older than 2 days (builder stopped) answers 404 and the page uses `marketplace-seller-shop?book=1`.

`GET /api/marketplace-seller-shop?sellerUsername=…&fresh=1[&sellerUid=…]` answers `{maxUpdatedAt, book: {stamp, version}}` (public for 10 s): the page paints from the snapshot, then refetches only when the shop moved — `…&v=<version>` when a newer book is stored, else it asks again while the book is rebuilt.

Builders: the Pi never builds seller books (`scripts/install-pokoin-rust.py` pins `POKOIN_SELLER_BOOK_WORKER=0`); the overflow pods' sweep (every 30 s) and the listing outbox rebuild changed books on nezopt within seconds, without `br`, and the CronJob adds it on its next run. Cart and checkout verify every price live; a snapshot price is display only.

### MyPokoin (the owner's own book)

`GET /api/marketplace-listings?sellerUid=<own uid>` (bearer, `private, no-store`) is the seller's whole book in 200 + 1000-row pages. The first page of the whole book also carries `stamp`: `<count>:<max(updated_at)>` over every listing of the seller, any game or status, read before the page (`owner_book_stamp`, one `marketplace_user_listings_seller_idx` read). `&stamp=1` answers `{stamp}` alone, and `&order=price-desc` serves the book dearest first (MyPokoin opens on price high → low, so a first load's first page is the top of the board).

The SPA keeps the book per uid + game in IndexedDB `pokoin-private` (`market/src/inventory-book.js`), paints it on the cached session before Firebase answers, and revalidates with `stamp=1`: nothing within 15 s of the last check; the whole book again only when the stamp moved, after a listing write, or when the stamp is 6 h old (catalogue enrichment does not move it). Unchanged rows keep their objects, so the board keeps their DOM nodes. Sign-out wipes every stored book; another account signing in keeps only its own.

`marketplace-native-sales` answers `sales: []` from an in-memory set of card ids that have any Sold-on-Pokoin row (`crates/commerce/src/sales_index.rs`, Firestore delta every 30 s, full reload every 6 h) instead of one Firestore query per desk.

Every public cacheable `GET /api/*` 200 carries a strong `ETag` and answers `304` to `If-None-Match`; every response carries `Server-Timing` (`sql`, `ser`, `build`, `src`, `total`, plus `edge` at the edge listener).

## Catalog identity and caching

Catalog responses bind the public Pokoin id, game and canonical URL to the request. Browser card pages resolve identity through the shared API; the legacy OG Worker no longer resolves or redirects browser desks from its canonical cache. Provider blueprint ids are used only for provider joins. The native read cache isolates query case, facets, optional sections, limits, language, game, catalog generation and release. A Redis generation-read failure bypasses caching. Catalog identity mismatches are rejected before persistence and logged without private request data.

The SPA retires card-page v1 and home-vector v3 cache keys and validates stored/received card identities. Authentication, carts and unrelated local data are preserved.

Card-page `canonicalPath` is game-less for every catalog (`/marketplace/en/cards/834950/…`); the desk adds the game slug with `publicGamePath`. Both identity checks (`apps/api/src/card_identity.rs` and `market/src/card-response.js`) accept a game-less path or the requested game's own prefix and reject any other game's prefix. Requiring the prefix in the SPA left every non-Pokémon desk on its URL-slug stub (no name, scan or data).

A Pokémon card-page miss probes the satellite catalogs for the id (even ids only, cached for 10 minutes, 1.5 s budget) and adds `ownerGame` to the 404 body when exactly one catalog holds it; the 200000000+ synthetic ids repeat across games and never name an owner. The desk then reloads the same URL under that game's slug, so game-less links to another TCG's card (`pokoin.com/marketplace/en/cards/834950/…`) open the Digimon desk instead of "Card market not found."

## Release safety

Deploy only the clean exact origin/main commit. Build with POKOIN_BUILD_COMMIT set to its full SHA and POKOIN_BUILD_DIRTY=false after confirming the source is clean. The Pi installer checks the binary's embedded commit and digest, preserves configured service bindings and traffic routing, and requires matching release plus Postgres/Redis readiness. A failed readiness check restores the prior binary, environment and systemd unit.

Run the relevant native and SPA tests, then the loopback Pi contract smoke. Capture the pre-release baseline, run scripts/deploy-pokoin-rust.sh, and monitor native/public health, identity, errors, latency, process restarts and memory for five minutes. Record these as operational before/after observations; do not describe cache smoke timings as a fair language benchmark.
