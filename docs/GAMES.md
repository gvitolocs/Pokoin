# Multi-game paths + Pi CDN

## Marketplaces (live)

One shared Solid SPA (`solid/`, shared modules in `market/`). The first path segment
picks the game via [`market/src/game.js`](../market/src/game.js). Pokemon stays
on `pokoin.com` with no prefix. Every other TCG is `pokoin.com/{slug}`.
API calls append `?game=` and send `x-pokoin-game`.

| Path | `game` | DB | Public card id |
| --- | --- | --- | --- |
| `pokoin.com` | `pokemon` (default) | `pokoin_marketplace` | `ct_id * 2` |
| `pokoin.com/one-piece` | `one_piece` | `pokoin_one_piece` | `ct_id * 2` |
| `pokoin.com/riftbound` | `riftbound` | `pokoin_riftbound` | `ct_id * 2` |
| `pokoin.com/magic` | `magic` | `pokoin_magic` | `ct_id * 2` |
| `pokoin.com/yugioh` | `yugioh` | `pokoin_yugioh` | `ct_id * 2` |
| `pokoin.com/lorcana` | `lorcana` | `pokoin_lorcana` | `ct_id * 2` |
| `pokoin.com/flesh-and-blood` | `flesh_and_blood` | `pokoin_flesh_and_blood` | `ct_id * 2` |
| `pokoin.com/digimon` | `digimon` | `pokoin_digimon` | `ct_id * 2` |
| `pokoin.com/dragon-ball-super` | `dragon_ball_super` | `pokoin_dragon_ball_super` | `ct_id * 2` |
| `pokoin.com/vanguard` | `vanguard` | `pokoin_vanguard` | `ct_id * 2` |
| `pokoin.com/star-wars` | `star_wars` | `pokoin_star_wars` | `ct_id * 2` |
| `pokoin.com/union-arena` | `union_arena` | `pokoin_union_arena` | `ct_id * 2` |
| `pokoin.com/gundam` | `gundam` | `pokoin_gundam` | `ct_id * 2` |
| `pokoin.com/sorcery` | `sorcery` | `pokoin_sorcery` | `ct_id * 2` |
| `pokoin.com/palworld` | `palworld` | `pokoin_palworld` | `ct_id * 2` |
| `pokoin.com/cyberpunk` | `cyberpunk` | `pokoin_cyberpunk` | `ct_id * 2` |
| `pokoin.com/final-fantasy` | `final_fantasy` | `pokoin_final_fantasy` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/star-wars-destiny` | `star_wars_destiny` | `pokoin_star_wars_destiny` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/weiss-schwarz` | `weiss_schwarz` | `pokoin_weiss_schwarz` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/force-of-will` | `force_of_will` | `pokoin_force_of_will` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/world-of-warcraft` | `world_of_warcraft` | `pokoin_world_of_warcraft` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/battle-spirits-saga` | `battle_spirits_saga` | `pokoin_battle_spirits_saga` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/dragon-born` | `dragon_born` | `pokoin_dragon_born` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/my-little-pony` | `my_little_pony` | `pokoin_my_little_pony` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |
| `pokoin.com/the-spoils` | `the_spoils` | `pokoin_the_spoils` | `id * 2` ([Cardmarket-only](CARDMARKET_GAMES.md)) |

`onepiece.pokoin.com` and `riftbound.pokoin.com` redirect to
`pokoin.com/one-piece` and `pokoin.com/riftbound`. Do not add new game subdomains.
`vercel.json` rewrites `/{slug}` and `/{slug}/*` to `/market/index.html`. Without
that rewrite Vercel returns `NOT_FOUND` before the SPA loads.

Pokemon Milo gallery `id` is that same leftover `ct_id` (manifest
`"identity": "ct_id"`). Public desk = Milo `id` × 2. Not a TCGplayer product
id. Live `/scan` uses leftover-JPEG catalogs (`pokemon_generic` /
`one_piece_singles`) with `"identity": "public_id"`. [SCAN.md](SCAN.md),
[MARKET.md](MARKET.md) identity, [APP.md](APP.md).

### Satellite vs Pokemon APIs

| Endpoint | Pokemon | One Piece / Riftbound |
| --- | --- | --- |
| `GET /api/marketplace-home` | **pokoin.com Worker:** SPA rails vector. **api.pokoin.com:** Flutter hydrate (~170 KB) — SPA must reject it. | **Delegates** to home-page for satellite `game` / Host |
| `GET /api/marketplace-home-page` | Oracle newest fallback; Worker alias of the rails vector on pokoin.com | Same handler, isolated DB via `_marketplace_game` |
| `GET /api/marketplace-search-page` | Meili + Postgres | Postgres-only multigame SQL |
| `GET /api/marketplace-suggest` | Meili/Postgres | Multigame suggest |
| `GET /api/marketplace-portfolio` | Catalog + native PKN overlay | Same handler, isolated DB |

Game resolution order (`pokoin-rust/crates/api-common/src/game.rs`, ported from CardVault `api/_marketplace_game.js`):

1. `?game=` / `marketplaceGame`
2. `x-pokoin-game` / `x-marketplace-game`
3. Host / `x-forwarded-host` / `x-pokoin-host` / Origin is only a leftover fallback. The live storefronts are path prefixes on `pokoin.com`.

SPA on satellite hosts **skips** `/api/marketplace-home` and calls `/api/marketplace-home-page` only (the Pokemon Flutter home always returned Pokemon cards and short-circuited the UI). Isolated OP/RB catalogs have no `candidates.version` / `pokoin_version_sets`; home and set lists use newest/hot SQL and `marketplace_set_card_counts`. Pokemon SPA first paint: [HOME_FIRST_PAINT.md](HOME_FIRST_PAINT.md).

- A game path (`/one-piece`, `/magic`, …) is that game's whole SPA. `/` inside it goes to `/marketplace`.
- CDN keys stay raw `ct_id` under each game prefix (`one-piece/`, `magic/`,
  `yugioh/`, …). Never rewrite those keys to public `card_id`. Pokemon
  leftovers still rewrite leftover → public.
- Projections: `public.marketplace_search_candidates` + `marketplace_card_urls` in each isolated DB (`cardvault/pokemon_card_vault/oracle-postgres/schema/026_multigame_marketplace_projections.sql`).
- Refresh: `select public.refresh_multigame_marketplace_projections(...)`.
- Competitive / Pi rails / Meili: Pokemon-only for now.
- Search-suggest **illustration rectangle** (`CardArt cut`) is Pokemon-only.
  LEGEND/BREAK rows show the leftover rotated landscape instead of that crop.
  One Piece / Riftbound suggest rows keep the mini full-card thumb and skip
  `.suggest-art`. `CardTile` is a full 63:88 scan on every host.
  Map: [CARD_ART.md](CARD_ART.md).

**Silver off-site links:** CardTrader URLs are leftover `ct_id` (`409179`), never
public `card_id` (`818358`). `GET /api/cardtrader-redirect?id=` maps either.
The Silver CT pill opens leftover `cardtrader.com` with `noopener,noreferrer`
so CardTrader does not see pokoin.com. Do not spoof a Google referrer.
Cardmarket search for OP/RB uses `/en/OnePiece` and `/en/Riftbound` (not
Pokemon Singles). Fallback `searchString` is `{name} {collector}` like Vinted. Vinted is Pokemon `{name} {collector}` (`Gumshoos 184`);
OP `One Piece Card Game {name} {number}`; RB `Riftbound TCG {name} {number}`.
Do not add English set names — Vinted ANDs tokens and IT listings omit them.
Name-only Gumshoos is 500+. See [API.md](API.md) and [MARKET.md](MARKET.md).

DNS: CNAME → same Vercel target as apex (`00dae56389d2f4d1.vercel-dns-017.com`). Prefer **DNS-only** (grey cloud) for the new hosts until CF WAF skip capacity allows orange-cloud like apex.

## Image URLs (do not change assignment)

Catalog / API / SPA keep storing and returning:

`https://cdn.pokoin.com/{leftover_or_prefix_key}.jpg`

Set at import time by `POKOIN_CARD_CDN_BASE_URL` (default `https://cdn.pokoin.com`) in CardVault importers (`cardtrader-multigame-import.js`, pokemontcg hires, etc.). Rows land in `cdn_image_url` / `image_url`.

SPA [`market/src/api.js`](../market/src/api.js) `preferFullImage` rewrites that host to same-origin `/card-images/…`. Rails JSON from `pokoin_public_card.py` may still store a **public-id** prefix; the SPA rewrites `<img>` to leftover `ct_id` before paint. Vercel [`vercel.json`](../vercel.json) proxies every `/card-images/*` path to `https://cdn.pokoin.com/:path*` (Raspberry Pi). The `pokoin-cdn-card-images` worker on pokoin.com does the same: Pi first, R2 backup, **never Oracle**. Keep `competitive/` PNG/SVG raw. The SPA must not rewrite those prefixes to `.jpg`. See [COMPETITIVE.md](COMPETITIVE.md).

**Do not** rewrite the Pi API’s `MARKETPLACE_DATABASE_URL` off `127.0.0.1:5432`.
That local URL is the **replica**. Live image and API **hosts** stay the Pi
tunnel. Dump persist and schema SQL go to the nezopt NVMe writer Postgres
(the container keeps the historical `15t` name), not the Pi
and not Oracle’s 1 GB Docker Postgres.

Pokemon `item_kind` follows CardTrader `category_id` on ingest
(`060_cardtrader_category_kind.sql`). Empty `category_name` is not a card.
Qwen-VL leftover classification (`scripts/qwen-leftover-kind.py` via llama.cpp `:11436`) fills
null/unknown categories; it does not replace CT memorabilia/box/storage ids.

## Live topology (2026-09-12)

Giuseppe: **APIs are from the Pi. Oracle is the CardTrader GET hop; it
sends JSON (and scan bytes) to nezopt. Postgres persist is nezopt NVMe.** Do not
treat Oracle Docker API as the SPA first hop.
Do not dump-write on the Pi replica. Historicization (snapshots, sold_daily,
observations) lives on **nezopt NVMe Postgres**. Raw dump JSON belongs on nezopt
**NVMe** (`/`, not mybook). GET can stay on Oracle; persist SQL still hits
`:25433` through `:15543`.

Satellite games (One Piece, Riftbound, Magic, Yu-Gi-Oh, …) use the **same
ingest hop**: Oracle GET → nezopt NVMe Postgres. Isolated DBs stream to the Pi replica.
Leftover JPEGs for those games stay on nezopt **NVMe**
(`/home/nez/data/pokoin-leftovers`), not Pi
`/srv/pokoin/card-images`. Plan: [MULTIGAME_REIMPORT.md](MULTIGAME_REIMPORT.md).
Per-game ingest APIs live on Oracle `:18082`; Pokemon public API stays the
Pi.

| Piece | Where | Role |
| --- | --- | --- |
| `api.pokoin.com` | **pi-home** CF tunnel (Rust edge `:18079` → in-process API; Cloudflare LB also sends ~10% to the nezopt k3s overflow) | Public marketplace API. Reads local Postgres replica `127.0.0.1:5432`. Listing/order writes use `MARKETPLACE_WRITER_DATABASE_URL` → nezopt LAN `192.168.178.55:25433`. Card desk sold graph: `GET /api/marketplace-card-sales` → replica `cardtrader_sold_daily` of the card's game database (Pokémon: Oracle job; other CardTrader games: `pokoin-cardtrader-sold`, [CARDTRADER_DAILY_DUMP.md](CARDTRADER_DAILY_DUMP.md#sold-graph)). |
| `cdn.pokoin.com` | **pi-home** `:18081` | Leftover JPEG origin (`/srv/pokoin/card-images/objects`). |
| Meili + Redis | **pi-home** | English suggest + cache next to the API. Docker `pokoin-meili` is `getmeili/meilisearch:v1.53.1`, data `/srv/pokoin/meili`. Cache is `pokoin-redis` on `:6380`. |

### API handler ownership (2026-10-09): native Rust only

Every shared marketplace handler is native Rust in this repository
(`pokoin-rust/`), served on the Pi by `pokoin-rust-api.service` and deployed
with `scripts/deploy-pokoin-rust.sh` ([RUST_RUNTIME.md](RUST_RUNTIME.md)).
The Node runtime it replaced — the CardVault `pokemon_card_vault/api/` base
release plus this repo's former `server/` overlays — is stopped, and its
sources are no longer in this repository. Never edit CardVault's `api/` copies
for API behavior. The CardVault **app (Flutter) is a separate product and not
covered by this.** `marketplace-artist-cards?tiles=1` still serves the
artist/profile identity once instead of on every card row
([ARTISTS.md](ARTISTS.md)).
| CardTrader **GET** + API | Oracle `pokoin-marketplace` `130.61.251.250` | Docker **`cardtrader-oracle-api`** (`:18080`, `/home/ubuntu/cardtrader-oracle-api/current`). Full `oracle-api-server` plus the daily GET dump. Not `api.pokoin.com`. [CARDTRADER_ORACLE_API.md](CARDTRADER_ORACLE_API.md). |
| Dump **JSON** | nezopt **NVMe** (`/`, ~1.2T free) | Raw CardTrader expansion GET bodies / crawl artifacts. Not the 15T. Not the Pi. |
| Leftover **JPEGs** (edge) | nezopt **NVMe** `/home/nez/data/pokoin-leftovers` | Classify, OCR, CLIP artcut, ingest write. One-time `scripts/sync-nvme-leftovers-from-15t.sh`. |
| Postgres **writer** / historicization | **nezopt NVMe** `pokoin-marketplace-postgres-15t` (`127.0.0.1:25433`, LAN `192.168.178.55:25433`) | Snapshot book, `archiveMissing`, `sold_daily`, observations. Data dir `/home/nez/data/pokoin-marketplace-postgres/`. Always on (no 22:00 HDD night-off). HDD copy kept for rollback. |
| Dump persist tunnel | nezopt user unit `pokoin-oracle-dump-pg-tunnel` | Oracle `127.0.0.1:15543` → nezopt `127.0.0.1:25433`. `MARKETPLACE_DATABASE_SSL=0`. |
| Postgres on Pi | Docker `pokoin-marketplace-postgres-replica` | Streaming **replica of nezopt writer** (`primary_conninfo` `192.168.178.55:25433`, slot `pokoin_pi_replica`, `sslmode=disable`). `max_connections` must be ≥ primary (120). Never dump-write or migrate here. Oracle SSH tunnel `:15432` is disabled. |
| SPA | Vercel project `web` → `pokoin.com` | `/api/*` rewrites to `api.pokoin.com`. Route-level lazy chunks (`solid/src/router.js` — every page except `Home` is its own chunk), and `/market/s/*` hashed files are `immutable` 1y. |

Install the persist tunnel on nezopt:
`scripts/install-oracle-dump-nezopt-tunnel.sh`. Recreate the Oracle CardTrader
API: `scripts/install-cardtrader-oracle-api.sh`. Dump drop-in:
`scripts/pokoin-cardtrader-daily-nezopt.conf`. Map:
[CARDTRADER_ORACLE_API.md](CARDTRADER_ORACLE_API.md).

If the replica container is missing, `GET /healthz` is **503** and the SPA
shows WorkingOnIt. Do not promote a second primary from
`/srv/pokoin/postgres.promoted-primary-backup`. Pause the Pi watchdog
**timer** (not only reboot) while `pg_basebackup` runs, or it will
`docker start` the old datadir. Replica `max_connections` must be ≥ the
nezopt primary (default 100). Cutover 2026-09-12: old Oracle pgdata kept as
`/srv/pokoin/postgres/pgdata.oracle-20260912T135334Z`. Writer PGDATA moved
onto NVMe 2026-09-14; the run that created the container is now the
record `deploy/ops/nezopt-user/writer-postgres.expected.json`, and it
publishes `:25433`
([POSTGRES_VERSION.md](POSTGRES_VERSION.md)).

## Raspberry Pi origin

| Host | Role |
| --- | --- |
| `api.pokoin.com` | Marketplace API + leftover image keys on **pi-home** (native Rust: edge `:18079` → in-process API / CDN `:18081`). No Worker in front (2026-10-01): public GET reads are edge-cached by zone Cache Rules; tunnel 1033 reaches clients as Cloudflare's page and the SPA shows “We are working on a solution.” itself. |
| `api2.pokoin.com` | Same origin as `api.pokoin.com`. Oracle api2 CDN is removed. |
| `cdn.pokoin.com` | Card-image origin on **pi-home** (`:18081`, same tunnel, disk `/srv/pokoin/card-images/objects`) |

Server: the Rust CDN (`pokoin-rust/crates/edge/src/cdn.rs`) inside `pokoin-rust-api.service` on the Pi, root `/srv/pokoin/card-images/objects`, port `18081`. SPA image URLs are leftover `ct_id` (`public / 2`). CDN remaps a **public-id** key to leftover only when dumps at that id belong to another card (Lost Thunder Net Ball `245292` vs Cyndaquil leftover `245292`). It must not half an even leftover key again (Meloetta `122490` is leftover; `61245` is stale leftover/4). Desk paths stay public id. `pokoin-id-check` rejects a public-id prefix on an image URL — the old checker treated `{publicId}_*` as success and `--audit-urls` ok when leftover prefixes were 0.

## nezopt NVMe leftovers — edge image jobs

Classify, OCR, CLIP artcut, and leftover ingest write on **NVMe**
(`/home/nez/data/pokoin-leftovers`). Writer Postgres is also NVMe
(`/home/nez/data/pokoin-marketplace-postgres`). Do not scandir
`mybook/.../objects` on every pass.

One-time catch-up (hardlink existing NVMe trees, then copy files only the
HDD still has):

```bash
scripts/sync-nvme-leftovers-from-15t.sh
```

The Pi is the live `cdn.pokoin.com` origin. It has **no Pillow**. Do not
SSH a crop/encode loop onto the Pi, and do not copy the image tree over
`sshd` (200k files reset the daemon).

| | |
| --- | --- |
| Edge leftovers | `/home/nez/data/pokoin-leftovers/objects/` |
| Edge artcut | `/home/nez/data/pokoin-leftovers/artcut/` (nezopt-only) |
| Historicization | NVMe `/home/nez/data/pokoin-marketplace-postgres/` (`:25433`) |
| Cold HDD copy | `/home/nez/mnt/mybook/` leftover objects + old PGDATA rollback |
| Pi delta | **rsync daemon** `rsync://192.168.178.46/card-images/` |
| Crop | `scripts/export-leftover-artcut.py` (all CPUs, NVMe) |
| Versions | ROCm venv + 7900 XTX: `scripts/version-sets-pipeline.sh` (illustration **box** CLIP, then equalized pixels at cluster floor **0.55**). Era headings: [TCG_ERAS.md](TCG_ERAS.md). [VERSIONS.md](VERSIONS.md). |

```bash
# leftover JPEG → CLIP illustration rectangle (NVMe, all cores)
/home/nez/Projects/BattleScan/.venv/bin/python scripts/export-leftover-artcut.py

# CLIP + version groups on the RX 7900 XTX (HIP 0, not the Raphael iGPU)
# New leftovers (one expansion / one desk):
scripts/match-imported-version-sets.sh --expansion "30th Celebration JP"
/home/nez/Projects/pokemon-card-extension/scripts/version-sets-pipeline.sh --dry-run
/home/nez/Projects/pokemon-card-extension/scripts/version-sets-pipeline.sh
# CLIP rebuild only when scripts/out/artbox-clip.npz is stale:
HIP_VISIBLE_DEVICES=0 /home/nez/Projects/ai-toolkit/venv/bin/python \
  /home/nez/Projects/pokemon-card-extension/scripts/cluster-name-version-sets.py \
  --all --reencode --dry-run
```

`artcut/` uses the same filename as the leftover JPEG. It is pipeline data.
Never `_art.webp` in `objects/`. Never `CardTile` / `.tile`. SPA still
CSS-crops on search suggest only — [CARD_ART.md](CARD_ART.md).

Probe:

```bash
curl -sS https://api.pokoin.com/healthz
# 200 when postgres and redis answer. CDN is degraded.
curl -sSI "https://cdn.pokoin.com/one-piece/301338_burn-bazooka.jpg"
curl -sS "https://api.pokoin.com/api/marketplace-suggest?game=one_piece&q=luffy&limit=2"
curl -sS "https://pokoin.com/one-piece/marketplace" | head -c 80
curl -sS "https://api.pokoin.com/api/marketplace-home-page?game=magic" | head -c 200
curl -sS "https://api.pokoin.com/api/marketplace-suggest?game=yugioh&q=dark&limit=1" | head -c 200
```

## Pi watchdog

`scripts/pokoin-pi-watchdog.sh` runs **on pi-home** every 5 minutes
(`pokoin-pi-watchdog.timer`). It starts Docker + API/CDN/edge/cloudflared/ssh
if a port is down, then curls local `/healthz`. Fail counts live on **tmpfs**
(`/run/pokoin-watchdog`) so a read-only root can still increment them.
Three consecutive failed checks (~15 min) reboot, at most once per hour.
`pokoin-pi-ro-watch.service` is a RAM-resident loop: if `/proc/mounts`
contains `emergency_ro`, it writes `b` to sysrq (20s). Hardware
`RuntimeWatchdogSec=180s` only helps when systemd **stops petting**; a USB
stall that leaves the CPU idle does not trip it. Hung USB tasks panic after
120s (`kernel.hung_task_panic=1`) when there is a D-state hang — I/O
`emergency_ro` is not that. Edge, API and CDN are one Rust unit,
`pokoin-rust-api` (`:18079` edge, `:18082` API, `:18081` CDN). Install:
`scripts/install-pokoin-pi-watchdog.sh`. USB-NVMe root quirks:
`scripts/install-pi-usb-root.sh`. Deploy helper:
`scripts/deploy-pokoin-pi-watchdog.sh`.

**Uptime mail (nezopt, not the Pi):** `scripts/pokoin-uptime-mail.sh` curls
`https://api.pokoin.com/healthz` every 2 minutes and emails
the owner's alert address (`POKOIN_UPTIME_MAIL_TO`) on the down edge after two consecutive failed
samples, every 30 minutes while still down, and once when it returns. Install: `scripts/install-pokoin-uptime-mail.sh`.
The Pi watchdog cannot send this if the box itself is unreachable.

OS stays on the external Samsung 990 PRO (`/dev/sda2`) behind Realtek
RTL9210 (`0bda:9210`, `bcdDevice=22.27`, MaxPower **896 mA**) on the Pi 4
VL805. Boot firmware stays on the SD card. UAS is already ignored
(`usb-storage.quirks=0bda:9210:u`). USB3 LPM/autosuspend off.

**Why a manual reboot was needed (2026-09-09):** the bridge stalled, ext4 set
`emergency_ro`, `hostname`/`dockerd` returned `Input/output error`, Postgres
and Meili died, ping and systemd stayed up. The 5-minute watchdog could not
write `/var/lib/pokoin-watchdog` on a dead USB root, so it never counted to
three. Same class of failure as Umbrel-on-Pi + RTL9210
([victorhonos/umbrel-os-rtl9210-fix](https://github.com/victorhonos/umbrel-os-rtl9210-fix)):
enclosure idle-sleep (`DISK_IPS_THRES` / `PCIE_PWRCUT_THRES`) looks like a
disk disconnect; Docker then cannot exec. Pi 4 USB budget is 1.2 A shared;
this enclosure advertises 896 mA ([rpi linux#4130](https://github.com/raspberrypi/linux/issues/4130)).

**Fixes that actually stop the stall (hardware, not another reboot loop):**

1. **Powered USB 3 hub** between Pi and the enclosure (confirmed on that
   GitHub thread: “root cause is a lack of Pi power”).
2. **Windows flash** of RTL9210 firmware ≥ 1.33.44
   ([bensuperpc/rtl9210](https://github.com/bensuperpc/rtl9210)), SSD
   **removed** while flashing, and comment out `DISK_IPS_THRES` plus
   `PCIE_PWRCUT_THRES=0` so the bridge does not sleep after minutes idle.
   `bcdDevice=f0.01` would mean ROM fallback — not this box (22.27).
3. Keep the RO→sysrq watcher so a stall becomes a reboot in 20s instead of
   hours of `healthz` 500s.

Replica + crop (nezopt, not the Pi): `scripts/install-pi-card-images-replica.sh`.

## R2 free tier

R2 `cardvault-images` free cap is **10 GB**. The bucket is a backup, not the
catalog origin. `pokoin-cdn-card-images` reads the Raspberry Pi first
(`pi-home` `:18081`, `/srv/pokoin/card-images/objects`) and R2 only if the Pi
misses. Public URLs stay `https://cdn.pokoin.com/…`. The write tree is nezopt
NVMe `/home/nez/data/pokoin-leftovers`. `api2.pokoin.com` is the same Pi origin
as `api.pokoin.com`. Nezopt NVMe `/home/nez/data/pokoin-leftovers/objects`
is the card backup. `cardvault-images` was emptied on 2026-09-26 after that
copy (`remaining 0`). `pokoin-profile-pictures` stays; avatars still upload there.

The 2026-09-26 listing before the move was **281,478** objects, **10.9 GB**.
**85,913** keys were already on the leftover tree. The other **198,262** were
copied there with no failures, including Magic, Yu-Gi-Oh, Vanguard, and Dragon
Ball Super keys the Pi does not serve. The CDN still reads the Pi first and
has no R2 fallback for a miss.

Seller listing photos are at most **2** JPEGs per listing (`photo_urls`).
Chat messages take at most **4**. Both are stored in Cloudflare R2 bucket
`pokoin-user-photos` with **public r2.dev disabled**. Objects are served through
`GET /api/user-photos/:kind/:uid/:file` — chat requires a Firebase bearer
(unauthenticated browser GETs **302 → `/auth`**); listing stays public for the
marketplace. Profile photos stay in `pokoin-profile-pictures`. Forum photos stay
in `pokoin-forum-media`. The Pi `user-photos/` tree is not the store.

## New CardTrader printing

Dump **GET** stays on Oracle `pokoin-marketplace`. Persist writes go to nezopt
NVMe Postgres (`:25433`, tunnel `:15543`). Public API/CDN stay on the Pi
replica. Do not `--refresh` the full projection on live (it `ALTER TABLE`s and
exclusive-locks `marketplace_cards`). Procedure:
`cardvault/pokemon_card_vault/workflows/oracle-marketplace-postgres-workflow.md`
(CardTrader Delta Catalog Import).

1. Dry-run `cardtrader-delta-import.js --expansion-names="…" --limit=all` against
   nezopt writer (`127.0.0.1:25433`). The old Oracle tunnel `:15432` is the 1 GB
   box, not the ingest writer.
2. `--apply` raw blueprints only (no `--images` / `--refresh` / `--sync-supabase`).
3. Targeted `INSERT … ON CONFLICT DO NOTHING` into cards / candidates / versions /
   URLs for those `ct_id`s, then `refresh_marketplace_set_catalog_counts()`.
4. Leftover JPEG + homepage webp:
   `POKOIN_INGEST_EXPANSION='…'` or `POKOIN_INGEST_PLACEHOLDERS=1`
   `/home/nez/Projects/ai-toolkit/venv/bin/python scripts/ingest-missing-product-images.py`
   (Pillow is in that venv). Placeholder mode replaces leftover JPEGs that are
   still the 186×260 CardTrader logo **when the blueprint has a real scan**
   (`image.url` / `show`, PNG/JPEG/WebP — including Chaos Rising holos whose
   leftover slug omits `holo-rare`). Grey `card_uploader` leftovers with no
   CT scan stay the Pokoin missing-card JPEG (63:88), not the chevron back.
   **GET the scan on Oracle** `pokoin-marketplace` (home IP is
   rate-limited); encode JPEG/webp on nezopt onto the NVMe leftover tree.
   Rsync to the Pi objects replica. Do not HUP `pokoin-card-images`.
5. Set `cdn_image_url` to `https://cdn.pokoin.com/{ct_id}_{name-slug}.jpg`.
6. CLIP same-art groups on the 7900 XTX; apply `pokoin_version_sets` on the
   **nezopt NVMe writer**, not the
   Pi replica. Leftover ingest runs this for the expansion it just pushed.
   Manual / already-on-disk leftovers:
   `scripts/match-imported-version-sets.sh --expansion "30th Celebration JP"`
   or `--ids 790994`. Re-clusters those **name buckets** (Base Set Charizard
   joins 30th JP Charizard). Do not wait for a later `--all` pass.
   [VERSIONS.md](VERSIONS.md). `CardTile` stays the full leftover
   63:88 JPEG.
7. Empty leftover illustrators: OCR jsonl (leftover `ct_id`) plus
   `scripts/fill-missing-artists-from-ocr-io.js --apply`, then English
   pkmncards.com artist pages
   (`scripts/fill-missing-artists-from-pkmncards.js --artist=… --apply`),
   then CLIP `marketplace_copy_same_art_artists()` (skip energy names). All write
   `marketplace_blueprint_artists` (leftover PK). Trigger 073 copies onto
   `candidates.artist` by public `card_id`. Desk/search/home read that column
   — do not leftover-join the hot path. [ARTISTS.md](ARTISTS.md).

Public id = leftover `ct_id × 2`. Set desk path is `/marketplace/sets/{slug}`
(no `/en/`). `ct_id` stays on candidates for CDN filenames and CardTrader.

### New-set public readiness check

The full per-game procedure (Pokémon, the 15 CardTrader satellites and the 9
Cardmarket-only games, with hosts, dry-run vs production writes and what only
Pokémon has) is [NEW_SET_IMPORT.md](NEW_SET_IMPORT.md). After the new-printing
procedure above, run the read-only check:

```bash
TMPDIR="$HOME/scratch/tmp" scripts/check-new-set.sh "Delta Reign"                       # Pokémon
TMPDIR="$HOME/scratch/tmp" scripts/check-new-set.sh --game one_piece "EB-05: Heroines Edition Vol.2"
```

Each line is `OK`, `MISSING` or `SKIPPED: <reason>`; any `MISSING` (including a
failed public request) exits 1, an unknown `--game` exits 2. It samples the
public set page (real singles only), one card image and its key, the thumbnail,
the version group, card-name and set-name suggest and the symbol URL. Pokémon
also checks the bundled set vocabulary, the featured-set override
(`market/src/data/featured-set.json`) and the New cards rail; other games skip
those with the reason printed. A successful sample does not prove all cards have
images or correct artwork matches; inspect those separately. A symbol URL
returning an image can still be a generated text plate, so visually inspect it.
The check does not write to the database.

New-set release checklist:

1. Import raw blueprints and project cards, candidates, versions and URLs as
   described above; refresh the expansion counts.
2. Ingest the leftover scans and homepage images, replicate them, and inspect
   coverage. Run the targeted artwork matcher after scans are available, and
   review singleton groups; see [VERSIONS.md](VERSIONS.md).
3. Verify the Redis search delta has indexed the cards (the `search-delta` job
   runs every two minutes); run `python3 scripts/export-suggest-names.py` and
   `python3 scripts/export-suggest-catalog.py` against the catalog when the
   bundled vocabulary needs refreshing. The latter also regenerates the
   nationality table. These change repository files and need a web build and
   deployment to reach users.
4. Verify the expansion symbol visually. The CDN may serve a generated code
   plate rather than the official mark; obtain and publish the correct symbol
   through the existing expansion-symbol workflow.
5. Verify set-name suggestions and the New cards homepage rail against the
   public API. The rail is persisted by `scripts/sync-marketplace-rails.py`;
   changing source code alone does not update its stored contents.
