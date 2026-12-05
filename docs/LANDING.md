# Pokoin.com root landing — pipeline and files

Static get.rarecandy-style page. Source of truth: this repo (`gvitolocs/pokoin`).
This repo is the public web. **As of 2026-10-03 the live host is a temporary Pi origin** (see [WEB_HOST.md](WEB_HOST.md) for the full host map). The target preview is Cloudflare Workers Static Assets project `pokoin-web` (not yet cut over). Android/iOS CardVault is a separate app: [APP.md](APP.md).

Action map canvas (clicks, not files): [pokoin-react-action-map.canvas.tsx](/home/nez/.cursor/projects/home-nez-Projects-pokoin-web/canvases/pokoin-react-action-map.canvas.tsx). Landing-only hops: [landing-action-map.canvas.tsx](/home/nez/.cursor/projects/home-nez-Projects-pokoin-web/canvases/landing-action-map.canvas.tsx).

---

## Pipeline (edit → live)

**Current temporary host (Pi):**
```
pokoin-web/                 scripts/build-web.sh          Pi: /srv/pokoin/web/current
index.html + home/  ──►     dist-web/                    (release f3aef6a of origin/main)
market/             ──►     dist-web/market/
pokoin-web-origin.mjs       GET /              = landing
                            GET /marketplace*   = the SPA
                            /api/*              → 127.0.0.1:18079 (api.pokoin.com)
                            /card-images/*      → 127.0.0.1:18081 (cdn.pokoin.com)
```

**Target preview (Cloudflare Workers Static Assets, not yet live):**
```
pokoin-web/                 scripts/build-web.sh          pokoin-web (Workers Static Assets)
index.html + home/  ──►     dist-web/                    preview: pokoin-web.vitologiuseppe17.workers.dev
market/             ──►     dist-web/market/
dist-web/_redirects         GET /              = landing (index.html copy)
                            GET /marketplace*   = Solid SPA (/market/app.html)
                            /api/*              = Worker proxy (run_worker_first)
                            /card-images/*      = Worker proxy (run_worker_first)
```

See [WEB_HOST.md](WEB_HOST.md) for the complete host map including DNS, ingress, and rollback.

Wallet, auth, `/extension/auth-bridge`, cart, checkout, forum, signal, scan,
inventory, and docs are the Solid SPA on this host. Android/iOS stays on `https://app.pokoin.com`. Links:
[CHROME.md](CHROME.md). App leftovers: [APP.md](APP.md). Do not deploy
`cardvault/.../build/web` as pokoin.com.

### Step 1 — Edit here

Work in `/home/nez/Projects/pokoin-web` (this repo).

Local landing preview (relative `home/` URLs):

```bash
python3 -m http.server 8766 --bind 0.0.0.0 --directory /home/nez/Projects/pokoin-web
```

Marketplace (Solid; run it in your own Paseo worktree, not the canonical checkout):

```bash
(cd market && npm install)   # packages of the shared modules
cd solid
npm install
npm run dev
# http://127.0.0.1:5175/marketplace
```

Cursor’s browser on the Mac cannot use `127.0.0.1` on this host. Use Tailscale
`http://100.107.164.33:8766/` or LAN `http://192.168.178.55:8766/`.

### Step 2 — Build and deploy this repo

**Live (Cloudflare Workers Static Assets, since 2026-10-04):** build from an exact
`origin/main` archive and publish with `scripts/with-cf-env wrangler versions upload` +
`versions deploy`; full procedure and rollback in [DEPLOY.md](DEPLOY.md). Quick form
(a shell on nezopt does not carry the Cloudflare variables; `scripts/with-cf-env` loads
`~/.config/pokoin/cloudflare.env` for the one command):
```bash
scripts/build-web.sh
node scripts/write-cloudflare-web-routing.mjs dist-web
scripts/with-cf-env npx wrangler deploy -c wrangler.pokoin-web.jsonc
```

**Legacy Vercel path (rollback only):**
```bash
cd /home/nez/Projects/pokoin-web
env -u VERCEL_TOKEN vercel pull --yes --environment=production
env -u VERCEL_TOKEN vercel build --prod --yes
env -u VERCEL_TOKEN vercel deploy --prebuilt --prod --yes --archive=tgz
```
Vercel project `web` and its environment variables were not deleted. Rollback: remove any `pokoin-web` custom-domain routes, then set `pokoin.com` and `www` CNAMEs back to `00dae56389d2f4d1.vercel-dns-017.com`.

| Flag / file | Why |
| --- | --- |
| `env -u VERCEL_TOKEN` | A stale `VERCEL_TOKEN` in the environment fails CLI login. CLI session `giuseppevitolo17` works. |
| `scripts/build-web.sh` | Writes `dist-web/` (landing with `/home/` paths + the Solid build as `market/`). |
| `dist-web/_redirects` | App routes rewrite to `/market/app.html`; hashed `/market/assets` are immutable. |
| `run_worker_first` | Only `/api/*`, `/card-images/*`, `/__/auth/*`, `/__/firebase/*`, `/chain/*`, `/cardscan/identify` run the Worker. |

`vercel deploy --prod` aliases `pokoin.com`. `explorer.pokoin.com` is served
by this same project through host-based rewrites to `/explorer/*` (vendored
PokoinPoS explorer UI — `explorer/README.md`). Never point that hostname at a
node or Caddy origin.

`scripts/sync-landing.sh` / `scripts/sync-market.sh` copy into CardVault. They are leftover and not the production path.

### Step 3 — What the current Pi origin serves

Filesystem `index.html` is evaluated **before** rewrites.

| Request | File | App |
| --- | --- | --- |
| `GET /` | `index.html` (landing) | Static HTML |
| `GET /home/landing.css` | `home/landing.css` | Static |
| `GET /marketplace` (and search / sets / cards, **with or without trailing `/`**) | `/market/index.html` | Solid SPA |
| `GET /api/*` | Pi API proxy | `api.pokoin.com` (Raspberry Pi tunnel) |
| `GET /wallet`, `/auth`, `/cart`, `/forum`, `/scan`, `/docs`, … | `/market/index.html` | Solid SPA |
| `https://explorer.pokoin.com/*` | `/explorer/*` (host rewrite) | PokoinPoS explorer UI (static, vendored from pokoinpos) |

`www.pokoin.com/` 301s to `https://pokoin.com/`.

**Target preview (Cloudflare Workers Static Assets):**
- Static files (landing, hashed `/market/assets/*`, HTML) return `200` from Static Assets.
- `/api/*`, `/card-images/*`, `/__/auth/*`, `/__/firebase/*`, `/chain/*`, `/cardscan/identify` run the Worker (currently `429` due to daily cap).
- Ordinary HTML, JS, CSS do **not** run the Worker.
- Extension zip (31 MB) is not in Static Assets; `/aab` stays on `pokoin-extension-download` Worker.

---

## Cache (why HTML can update while CSS stays lime)

**Current (Pi origin):**
`vercel.json` headers are not used; the Pi process sets headers directly.

**Target preview (Cloudflare Workers Static Assets):**
`dist-web/_headers` (generated by `scripts/write-cloudflare-web-routing.mjs`):

| Path | Cache-Control |
| --- | --- |
| `/`, `/index.html`, `/market/app.html` | `max-age=0, must-revalidate` |
| `/home/:path*` (css, js, font, logo) | `max-age=0, must-revalidate` |
| `/market/assets/:path*` (hashed) | `max-age=31536000, immutable` |

After a landing-only deploy, bump `?v=` on `landing.css` / `landing.js` if a browser still holds an old sheet. Origin is `must-revalidate`; query strings defeat leftover 1h caches from before this header change.

---

## Runtime (browser, after paint)

No wasm on `/`. Deferred `home/landing.js`:

- Mobile nav toggle (hamburger `400ms` inOutQuint; overlay slides from the right).
- Navbar tint: transparent → `rgba(0,0,0,0.4)` after a few pixels of scroll.
- Unregister leftover service workers.
- IntersectionObserver `.reveal` → `.is-visible` (slide 100px / 1s outQuart; `.reveal-fade` 20px / 1.2s ease + 300ms; `.reveal-grow` scale 0.75). Skipped if `prefers-reduced-motion`.
- Count-up on `[data-count]` (height, peer count).
- Motion inventory vs get.rarecandy.com: [ANIMATIONS.md](ANIMATIONS.md).
- Idle `fetch` `https://rpc.pokoin.com/health` → `[data-height]`, `[data-health]`.
- Idle `fetch` `https://rpc.pokoin.com/network/peer-status.json` → `[data-peers]` and `[data-peer-list]` (geo only, no `innerHTML`).

A tiny inline script in `<head>` sets `document.documentElement.classList.add("js")` **before** CSS so `.reveal` can start hidden. Without JS, `html:not(.js) .reveal` stays visible.

---

## Every file — this repo (`pokoin-web`)

| Path | Role |
| --- | --- |
| `index.html` | Source HTML for `pokoin.com/`. Relative `home/` URLs for local preview. Classic cookie bar (`pokoin.cookieConsent`). |
| `home/landing.css` | Satoshi, Pokoin gold `#FFD33D`, layout, `.reveal`, marquee, CTA glow, store icons, coming-soon cards. |
| `home/landing.js` | Nav, reveals, counters, idle RPC, SW unregister, cookie banner Accept. |
| `home/logo.png` | Nav + hero mark (7339 bytes). Also `/pokoin-512.png`. |
| `home/favicon-48x48.png` / `favicon-96x96.png` | Google Search favicon (multiples of 48px). First `<link rel="icon">` on `/`. |
| `home/working.html` + `home/working.gif` | API-down page. Copied to `/working.html`. Never show Cloudflare Tunnel 1033. No cookie banner. |
| `home/satoshi.woff2` | Self-hosted Satoshi variable font. |
| `scripts/build-web.sh` | Production build: landing + the Solid app (`/market/*`) into `dist-web/`. |
| `vercel.json` | Headers, www redirect, `/marketplace*` (slash and no-slash) → `/market/index.html`, card shortlinks 302 to `/marketplace/en/cards/:id` (fallback; live hop is Cloudflare Worker `pokoin-shortlink`), `/api/*` → `api.pokoin.com`. |
| `scripts/sync-landing.sh` | Leftover CardVault copy. Not production. |
| `docs/LANDING.md` | This file: pipeline, inventory, copy rules, proof. |
| `docs/CHROME.md` | Icon / route map. `pokoin.com` vs `app.pokoin.com`. |
| `docs/APP.md` | Android/iOS CardVault only. Flutter-web leftovers. |
| `docs/NEWS.md` | `news.pokoin.com` on `pokoin-a1` behind Cloudflare Tunnel. |
| `docs/BOOTSTRAP_PEERS.md` | Public vs operator peer JSON (OWASP API3). |
| `docs/ANIMATIONS.md` | get.rarecandy.com IX2 inventory and Pokoin mapping. |
| `README.md` | Ecosystem README. Points here for the landing. |
| `.gitignore` | Ignores `dist-web/`, `.vercel/`, `market/node_modules/`, `.cursor/`. |

OG banner, favicon, and the security PDF still 404 unless copied into this
repo. Historical CardVault `web/` paths: [APP.md](APP.md).

Visual reference only (not deployed): `/home/nez/Projects/candyext` (get.rarecandy clone). Lime `#cbf062` there. This page uses Pokoin gold `#FFD33D`, not Tailwind `#facc15` (that still reads as lime on a black page).

### `index.html` — document map

| Region | Markup | Notes |
| --- | --- | --- |
| Head | title, description, OG/Twitter, canonical, JSON-LD Organization, 48px Google favicon, robots.txt / sitemap | No “wrapped liquidity”. `theme-color` `#000`. GSC sitemap is `https://sitemap.pokoin.com/sitemap.xml` (grey-cloud; Bot Fight 403s Google’s fetch on orange-clouded hosts). |
| Skip | `.skip-link` → `#main` | Yellow on focus. |
| Header | logo `/`, marketplace, wallet, scan, `/docs`, forum | Hamburger `.nav-toggle` on ≤991px. |
| Hero | H1 white “The market belongs to the collectors.” + yellow “Buy. Sell. Settle in PKN.” | Lede: global P2P marketplace built for everyone. CTAs: Explore cards `/marketplace`, Start selling `/inventory`. |
| Protection | `#protection` | CardTrader-shaped three tiles. Escrow line, 7-day no-ship PKN refund, dispute 48h / 5 business days. Details `/protection`. |
| Features | three `<a class="feature">` | `/marketplace`, `/wallet`, `/scan`. |
| Live | marquee + four `.stat` | Height/peers/health live-updated. Chain ID `26062026` static. |
| Security | two `.card` | May 2026 PDF. Reserve proof (renounced, JSON, BscScan, Pancake). |
| Peers | `[data-peer-list]` | Snapshot then idle refresh. |
| Coming next | three `.soon-card` | iOS/Android: not in stores (web is live). More peers: permissioned, no open intake. |
| CTA | yellow `.cta-box` | Live: marketplace, signal, forum, cardscan. Placeholders: App Store / Play (`aria-disabled`). |
| Footer | four columns | Marketplace, account, network, legal. `/about` is the SPA story page (locked hero copy, no internals). `/careers` is the SPA hiring page. |
| Script | `home/landing.js` `defer` | Last. |

Hero copy (locked):

> The market belongs to the collectors.
> Buy. Sell. Settle in PKN.
> A global peer-to-peer marketplace built for everyone.
> Explore cards → Start selling (`/marketplace`, `/inventory`).

Tab / OG title uses a colon (`Pokoin: …`), not an em dash.

Do not put “wrapped liquidity” or “Live peers — not testimonials” on this page. wPKN stays in the **Reserve proof** card only.

Peer rows show city, country, and flag only — not hostnames and not host:port. Idle refresh: `https://rpc.pokoin.com/network/peer-status.json`. Do not fetch or link `bootstrap-peers.json` from this page (join list, IPs). Split and rationale: `docs/BOOTSTRAP_PEERS.md`.

Accent: `--yellow: #FFD33D`. Not Rare Candy lime `#cbf062`. Not Tailwind `#facc15`.

`/home/*` Cache-Control is `max-age=0, must-revalidate`. HTML also cache-busts `landing.css?v=…` so a stale hour-long sheet cannot keep the old lime.

Phone (iPhone 16 393×852 CSS px): `viewport-fit=cover` and `≤480px` safe-area
padding on the fixed nav, hero, and yellow CTA. Do not change desktop landing
rules for this. [MOBILE.md](MOBILE.md).

Crawlers get this HTML at `GET /`. `/marketplace` is the Solid marketplace.

### `home/landing.css` — classes that matter

`:root --yellow #FFD33D`, `--blue #4452d8`. `.reveal` / `.reveal-fade` / `.reveal-grow` / `.is-visible`, `html:not(.js) .reveal`. `.nav.is-scrolled`. `.btn-yellow`, `.store-btn.is-soon` (`pointer-events: none`). `.glow-olive-*` are gold, not olive. `.cta-box` yellow bar. `.soon-grid` / `.pill`. Apple / Play SVGs on the coming-soon store buttons. `@media (prefers-reduced-motion: reduce)` kills reveal, marquee, and motion transitions.

### `home/landing.js` — functions

Nav toggle + scroll tint; SW unregister; reveal observer (150ms sibling stagger, `data-delay`); `animateCounter` / `fill` (live height cancels the rAF count); `peerRow` (safe DOM, geo only); idle `/health` + `peer-status.json`; idle prefetch of the market SPA and `/api/marketplace-home?v=rising-month` (Worker strips `?v=`).

---

## App vs this landing

Android/iOS CardVault, leftover Flutter-web `web/home.html` / `app.html` /
`deploy-pokoin-web.sh`, and files that still 404 (`/audit/…`, OG banner):
**[APP.md](APP.md)**. Do not put those pipelines in this file.

---

## Hosts

| Host | What `/` is |
| --- | --- |
| `pokoin.com` | This landing |
| `www.pokoin.com` | 301 → `pokoin.com` |
| `onepiece.pokoin.com` | 301 → `https://pokoin.com/one-piece/marketplace` |
| `riftbound.pokoin.com` | 301 → `https://pokoin.com/riftbound/marketplace` |
| `app.pokoin.com` | Flutter CardVault (Android/iOS). Public chrome is `pokoin.com`. [APP.md](APP.md). |
| `forum.pokoin.com` | Legacy alias. Use `https://pokoin.com/forum`. |
| `explorer.pokoin.com` | **Vercel `web`** via host rewrite → `/explorer/*`. DNS must be a CNAME to `cname.vercel-dns.com` — never a node/home IP. |
| `rpc.pokoin.com` | PokoinPoS RPC (health, bootstrap peers, `eth_chainId`) |
| `api.pokoin.com` | Raspberry Pi marketplace API (`?game=one_piece` / `riftbound` for satellite catalogs) |
| `api2.pokoin.com` | Same Pi origin as `api.pokoin.com`. Oracle api2 CDN is removed. |
| `news.pokoin.com` | Hypemeter **target** is `pokoin-a1` via Cloudflare Tunnel; **today** DNS is still Vercel Hobby. [NEWS.md](NEWS.md). |
| `test.pokoin.com` | Same `web` project. `/` 307 → `/sanitize`. `/espurr` is the frozen Espurr board. `/ocr` is one leftover per expansion; Qwen3-VL calls Japanese vs Chinese vs English against DB `nationality`. `/artwork` is the SAM figure-mask review board ([FIGURE_MASKS.md](FIGURE_MASKS.md)). `/poko` plays Poko Part 5 (EN/IT, Azure Dragon HD Omni excited voice) from `cdn.pokoin.com/poko-video/`. |

`test.pokoin.com` is a **manual alias**, not a project domain, so it does not
follow production deploys by itself. Finish every deploy with:

```
env -u VERCEL_TOKEN vercel alias set <new-deployment-url> test.pokoin.com
```

Otherwise review boards keep serving the deployment the alias was last pinned
to (this bit the artwork hover board on 16 Sep 2026). Do not use
`vercel project add test.pokoin.com` — that creates an empty project named
after the domain instead of attaching it to `web`.

Vercel project name: `web`. Inspect example: `https://vercel.com/giuseppevitolo17s-projects/web`.

---

## Honesty rules (do not regress)

- No fake reviews, no `aggregateRating`, no “Certified by”, no fake user counts.
- Security section = 28 May 2026 PDF only. Not Certik. Mythril N/A (Go node).
- Peer proof from `https://rpc.pokoin.com/network/peer-status.json` (geo only). Join IPs stay off this page.
- Coming soon is labeled and not a store link.
- Hero does not say wrapped liquidity. Reserve proof may name the BNB contract.

---

## Proof (honest)

**Audit PDF** (28 May 2026): `/audit/PokoinPOS_Official_Security_Audit_2026-05-28.pdf`

- Independent technical report for the PokoinPoS Go node and public RPC. Target was `/Users/giuseppe/pokoinpos`. Network chainId `26062026` / `0x18dacca`.
- PASS: `go test`, `go vet`, `go test -race`, `govulncheck` (0 reachable), `gosec` (0 issues, 22 files), secret-pattern scan, live `/health` `/ready`, `eth_chainId`.
- Mythril is N/A (EVM bytecode tool; node is Go). Finding F-01 informational. F-02: permissioned PoS with `finalityDepth` 1, to be documented for integrators.
- Scope **does not** assert economic, validator-governance, or third-party infra guarantees beyond the listed live checks.
- Snapshot that day: height 791, peerCount 3, PokoinPoS/v0.2.0. Live height is higher; the landing refreshes from `/health`.

**Peers** (30 Aug 2026, then idle refresh):

- Public proof: `https://rpc.pokoin.com/network/peer-status.json` (Frankfurt ×2, no hostnames, no IPs).
- Node join list: `https://rpc.pokoin.com/network/bootstrap-peers.json` and `https://pokoin.com/bootstrap-peers.json` (host:port of the two live nodes only). See `docs/BOOTSTRAP_PEERS.md`.

**wPKN:** owner `0x0` (renounced), max backed 2,000,000, contract `0x91A17E2bddfF839078BD395482B38e4AC15276f4`.

---

## Why this stack

Marketing `/` must be fast.

- **Static HTML + CSS** is the performance ceiling for a one-pager.
- **Astro** if the marketing site grows. A single file does not need it.
- Do **not** put Next.js/React on `/`. The market SPA starts at `/marketplace`.
- Self-host Satoshi, preload font + logo, defer a tiny script, LCP is H1 + logo (visible without JS).

---

## Previous `/`

Before this static landing, `/` was a Flutter `LandingScreen` (under 820px the
header hid Wallet / Host node / Forum). That UI is app history:
[APP.md](APP.md). Current header/hero/footer actions are in the tables above.

---

## Qwen

Local `qwen3.8:27b-128k` was given a copy brief.

- First run: `done_reason: length`, empty `response`. Useful bits in the chain-of-thought: short hero, no fake reviews, no invented Certik.
- Second run (`think: false`): JSON came back but was too generic (`Pokoin Marketplace` / `PKN`). Discarded.
- Page copy was checked against the decoded 28 May 2026 PDF and live RPC (height 994, two bootstrap peers).

---

## Verify

```bash
curl -sS https://pokoin.com/ | grep -F 'The market belongs to the collectors'
curl -sS https://pokoin.com/ | grep -F 'built for everyone'
curl -sS https://pokoin.com/ | grep -F 'Buy. Sell. Settle in PKN'
curl -sS https://pokoin.com/ | grep -F 'btn-yellow'
curl -sS https://pokoin.com/home/landing.css | grep -F '#ffd33d'
curl -sI https://pokoin.com/marketplace | head
curl -sS https://pokoin.com/marketplace | grep -F '/market/assets/'
```

Hard-refresh if a cached `landing.css` still shows lime; the live sheet is `#ffd33d`.
