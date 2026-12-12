import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (rel) => fs.readFileSync(new URL(rel, import.meta.url), 'utf8');
const tile = read('./CardTile.jsx');
const cardArt = read('./CardArt.jsx');

test('unpriced CardTile copy is Out of stock, not an em dash', () => {
  assert.match(tile, /price\(\) \? <PriceStack[^;]*: 'Out of stock'/);
  assert.doesNotMatch(tile, /price\(\) \|\| '—'/);
  const related = read('./desk/RelatedCards.jsx');
  assert.match(related, /overlayCatalogTilePrices/);
  assert.match(related, /\.slice\(0, 12\)/);
});

test('grid tiles cover the tile art frame: flush slot, 63:88 box, cover fit', () => {
  assert.match(tile, /<span class="tile-art">\s*<Show when=\{art\(\)\} fallback=\{<span class="tile-ph" \/>}/);
  const css = read('../../../market/src/styles.css');
  const frames = css.match(/\.tile-art \{[^}]*\}/g) || [];
  const flush = frames.find((block) => /border-radius:\s*16px 16px 0 0/.test(block));
  assert.ok(flush, '.tile-art frame flush with the tile');
  assert.match(flush, /padding:\s*0;/);
  assert.match(flush, /overflow:\s*hidden;/);
  assert.equal(frames.filter((block) => /padding:\s*0\.[45]rem/.test(block)).length, 0, 'inset art padding left');
  // The aspect-ratio box reserves the slot height, so the grid does not shift on load.
  assert.match(css, /\.tile-art img,\s*\.tile-art \.tile-ph \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.match(css, /\.tile-art img \{[^}]*object-fit:\s*cover;[^}]*object-position:\s*center/);
  assert.match(css, /\.tile-meta \{[^}]*padding:\s*0\.55rem 0\.55rem 0\.75rem/);
  // The grid scan reaches the frame as a direct img, never the album crop wrapper.
  assert.match(cardArt, /<Show when=\{props\.cut\} fallback=\{image\(\)\}>/);
  // Hover and keyboard focus still pop the preview out of the frame; the shimmer fills it.
  assert.match(
    css,
    /\.tile:not\(\.tile-album\):hover > \.tile-art,\s*\.tile:not\(\.tile-album\):focus-visible > \.tile-art \{[^}]*overflow:\s*visible/,
  );
  assert.match(
    css,
    /\.tile:not\(\.tile-album\):not\(\.tile-row\) \.tile-art > \.tile-ph \{[^}]*border-radius:\s*16px 16px 0 0/,
  );
  // List rows and album cells keep their own frames.
  assert.match(css, /\.tile-row \.tile-art \{[^}]*border-radius:\s*0;[^}]*overflow:\s*visible/);
  assert.match(css, /\.tile-album \.tile-art \{[^}]*padding:\s*0;[^}]*overflow:\s*hidden;[^}]*border-radius:\s*0/);
});

test('album tiles are photos of the leftover illustration, not hover-scaled cards', () => {
  assert.match(tile, /const cut = \(\) => Boolean\(props\.cut\)/);
  assert.match(tile, /imageSrc\(card\(\), 'hero'\)/);
  assert.match(tile, /full=\{cut\(\)\}/);
  assert.match(tile, /card=\{cut\(\) \? card\(\) : undefined\}/);
  assert.match(tile, /albumShadeStyle\(card\(\)\)/);
  assert.match(tile, /identity\(\)\.tileLine/);
  // The album caption is the printing line only, never the card name.
  const albumMeta = tile.slice(tile.indexOf('when={!cut()}'), tile.indexOf('<div class="tile-meta">\n            <strong>'));
  assert.match(albumMeta, /fallback=/);
  assert.doesNotMatch(albumMeta, /displayName/);
  assert.match(tile, /'tile-tall': tall\(\)/);
  assert.match(tile, /'tile-item': item\(\)/);
  assert.match(tile, /isLandscapePrintName\(card\(\)\.name\)/);
  assert.match(tile, /'is-landscape': landscape\(\)/);
  assert.match(tile, /cut=\{cut\(\) && !landscape\(\) && !item\(\)\}/);
  assert.match(tile, /cutSurface="album"/);
  assert.match(cardArt, /figureMask\(\) && showFigure\(\)/);
  assert.match(cardArt, /class="art-figure-layer art-figure-hover"/);
  assert.match(cardArt, /class="art-figure-layer art-figure-shadow"/);
  assert.match(cardArt, /--art-figure-mask/);
  assert.match(cardArt, /loadFigureBox/);
  assert.match(cardArt, /--figure-cx/);
  assert.match(cardArt, /data-figure/);
  assert.match(cardArt, /matchMedia\('\(prefers-reduced-motion: reduce\)'\)/);
});

test('artwork piles span two rows when tall and extend the selection on modified clicks', () => {
  const pile = read('./ArtworkPile.jsx');
  assert.match(pile, /class=\{\['tile-pile-wrap', \{ 'tile-pile-tall': tall\(\) \}\]\}/);
  assert.match(pile, /event\.metaKey \|\| event\.ctrlKey \|\| event\.shiftKey/);
  assert.match(pile, /select\.click\(rep\(\)\.id, event\)/);
  assert.match(read('./Carousel.jsx'), /props\.album/);
});

test('the artist album grid, its loading and its filters', () => {
  const artist = read('../pages/Artist.jsx');
  assert.match(artist, /albumShadeStyle\(row\)/);
  assert.match(artist, /<CardTile card=\{group\(\)\.cards\[0\]\} rank=\{index\(\)\} cut \/>/);
  assert.match(artist, /<ArtistPileTile group=\{group\(\)\} rank=\{index\(\)\} onOpen=/);
  // Fast flings that skip past the sentinel must still load more tiles.
  assert.match(artist, /rect\.bottom >= 0 && rect\.top <= window\.innerHeight \+ 800/);
  assert.doesNotMatch(artist, /if \(upward\) return/);
  assert.match(artist, /album-other-prints/);
  assert.match(artist, /fetchArtist\(slug, \{ limit: ARTIST_FIRST \}\)/);
  // A stored album paints at once; the revalidated one replaces it in place.
  assert.match(artist, /fetchArtist\(slug, \{ limit: 5000, onUpdate: \(data\) => paintArtist\(data, \{ replace: true \}\) \}\)/);
  assert.match(artist, /peekArtist\(slug, 5000\)/);
  assert.match(artist, /restoredView/);
  assert.match(artist, /'singles'/);
  assert.match(artist, /sort\(\) !== 'pokedex'/);
  assert.match(read('./SearchToolbar.jsx'), /value="pokedex"/);
  assert.match(artist, /class="tile artist-tile tile-cut tile-album"/);
  assert.match(artist, /class="grid album-grid/);
  assert.match(artist, /<SkeletonTile album \/>/);
  // Filtered printings go to the cart in one click.
  assert.match(artist, /addCatalogCards\(list, addCartItem\)/);
  assert.match(artist, /Add all to cart/);
});

test('the homepage is an unclipped page of plain tiles; era names link the setlist', () => {
  const home = read('../pages/Home.jsx');
  assert.match(home, /class="page home"/);
  assert.doesNotMatch(home, /<CardTile[^>]*\scut/);
  assert.match(read('../pages/Sets.jsx'), /headingHref\(/);
});

test('the opened pile prices a card the way the tiles behind it do', () => {
  const pile = read('./ArtworkPile.jsx');
  // buyerFormat is the tiles' own rule: PKN while the balance covers it, local
  // first when it does not, nothing at all until the buyer is known.
  assert.match(pile, /const price = \(\) => buyerFormat\(tilePricePkn\(card\)\);/);
  assert.match(pile, /import \{ buyerFormat \} from '\.\.\/stores\/buyer\.js';/);
  assert.doesNotMatch(pile, /formatPkn\(/);
});

test('the set desk skeleton paints a caption-less quote tile in grid view', () => {
  const carousel = read('./Carousel.jsx');
  const skel = carousel.slice(0, carousel.indexOf('export default function Carousel'));
  // The grid tile that replaces it is a quote: art only, no caption block. A
  // skeleton that reserves the caption line shifts the whole grid on load.
  assert.match(skel, /<Show when=\{!props\.quote \|\| props\.layout === 'list'\}>\s*<div class="tile-meta">/);
  assert.match(read('../pages/Expansion.jsx'), /<SkeletonTile layout=\{view\(\)\} quote=\{view\(\) !== 'list'\} \/>/);
  // A list row is not a quote: it keeps its caption, and every other skeleton is untouched.
  assert.match(read('../pages/Home.jsx'), /<SkeletonTile \/>/);
  assert.match(read('../pages/Artist.jsx'), /<SkeletonTile album \/>/);
  for (const page of ['Home', 'Artist', 'Search', 'Products', 'Versions', 'PokemonHub', 'RarityHub']) {
    assert.doesNotMatch(read(`../pages/${page}.jsx`), /<SkeletonTile[^>]*quote/);
  }
});

test('PH-C051: a single-card grid tile becomes a stock quote (ask / bid / trend)', () => {
  const css = read('../../../market/src/styles.css');
  const landing = read('../../../home/home.css');

  // ONE decision gates the text-free quote: a single card in the grid/rail.
  assert.match(tile, /const quote = \(\) => !list\(\) && !cut\(\) && isSingleKind\(card\(\)\)/);
  assert.match(tile, /import \{ displayName, isSingleKind, printingIdentity \} from '@market\/identity\.js'/);
  assert.match(tile, /import \{ askHalf, bidFromCard, buyQuery, quoteAmount, sellQuery, trendFromCard \} from '@market\/tile-quote\.js'/);
  // PKN is opt-in only; the tile reads the viewer store and prefers local by default.
  assert.match(tile, /const preferPkn = \(\) => priceUnit\(\) === 'pkn'/);
  assert.match(tile, /import \{ priceUnit \} from '\.\.\/stores\/price-unit\.js'/);

  // D4: the tile uses NO router hook, so it renders on the router-less landing.
  assert.doesNotMatch(tile, /useGameNavigate|useNavigate|@solidjs\/router/);

  // A real Ask button (keyboard reachable, never nested inside the tile link).
  assert.match(tile, /<button[\s\S]*?class=\{\['quote-ask', \{ 'is-busy': busy\(\) \}\][\s\S]*?disabled=\{busy\(\)\}[\s\S]*?onClick=\{onAsk\}[\s\S]*?aria-label=\{askName\(\)\}/);
  const linkOpen = tile.indexOf('class="tile-link"');
  const linkClose = tile.indexOf('</a>', linkOpen);
  const askBtn = tile.indexOf("'quote-ask'");
  assert.ok(linkOpen > 0 && linkClose > linkOpen && askBtn > linkClose,
    'the ask button must be a sibling after the link, not inside it');
  // An ask press never bubbles into navigation.
  assert.match(tile, /async function onAsk\(event\) \{[\s\S]*?event\.stopPropagation\(\)/);

  // D1: Ask is ONE concrete listing — the cheapest. Its face is a compact Buy pill
  // (label + price + currency on one line); the count and the facet live in the
  // accessible name, not on the picture.
  assert.match(tile, /import \{ createAskFlow \} from '@market\/cart-add\.js'/);
  assert.match(tile, /const askFlow = createAskFlow\(\{ onAdd: addCartItem \}\)/);
  assert.match(tile, /await askFlow\.run\(quoteCard\(\)\)/);
  assert.match(tile, /<span class="quote-tag">\{note\(\) === 'Added' \? 'Added' : 'Buy'\}<\/span>\s*<Show when=\{askView\(\)\.hasAmount\}>\s*<span class="quote-amt">\{askView\(\)\.amount\}<\/span>\s*<span class="quote-cur">\{askView\(\)\.code\}<\/span>/);
  assert.doesNotMatch(tile, /Ask × \{askView\(\)\.offers\}/, 'the offer count is off the face');
  assert.doesNotMatch(tile, /class="quote-facet">\{askView\(\)\.facet\}/, 'the ask facet is off the face');
  assert.match(tile, /track\(Action\.buyIntent, card\(\)/);
  // D2: success shows a short "Added" state on the button; D1 failure flashes a note.
  assert.match(tile, /'Added' \? 'Added' : 'Buy'/);
  assert.match(tile, /Price changed: \$\{shown\.amount\} \$\{shown\.code\}/);
  assert.match(tile, /<span class="quote-note" role="status">\{note\(\)\}<\/span>/);
  // D3: the button is disabled while a request is in flight (a second click is a no-op).
  assert.match(tile, /if \(busy\(\)\) return;/);
  // D1: no listing → NOT a button, reads "Last sold" / "No offers".
  assert.match(tile, /<Show when=\{askView\(\)\.kind === 'ask'\} fallback=\{/);
  assert.match(tile, /class="quote-ask is-static"[\s\S]*?Last sold/);
  assert.match(tile, /<span class="quote-tag">No offers<\/span>/);
  // PH-C051 Also/N1: a CardTrader-cheapest price with no facet is TEXT labelled
  // "CardTrader" (never a bare buy=1 link) drawn in the static half, and its
  // accessible name says "on CardTrader".
  assert.match(tile, /<Show when=\{askView\(\)\.kind === 'cardtrader'\}>[\s\S]*?<span class="quote-tag">CardTrader<\/span>/);
  assert.match(tile, /view\.kind === 'cardtrader' && view\.hasAmount[\s\S]*?Cheapest on CardTrader/);
  // Item 2 (PH-C051): a cheaper CardTrader-live offer is a LINK to the desk buy
  // flow (buyQuery), NOT an add button and NOT "Last sold".
  assert.match(tile, /const askHref = \(\) => `\$\{deskUrl\(\)\}\$\{buyQuery\(askView\(\)\)\}`/);
  assert.match(tile, /<Show when=\{askView\(\)\.kind === 'link'\} fallback=\{/);
  assert.match(tile, /<a[\s\S]*?class=\{\['quote-ask', 'is-link'\]\}[\s\S]*?href=\{askHref\(\)\}[\s\S]*?onClick=\{onAskLink\}[\s\S]*?aria-label=\{askName\(\)\}/);
  // The link face reads "Buy" like the native button; CardTrader stays in the
  // accessible name/title, not on the visible label.
  assert.match(tile, /class=\{\['quote-ask', 'is-link'\]\}[\s\S]*?<span class="quote-tag">Buy<\/span>/);
  assert.match(tile, /function onAskLink\(\) \{[\s\S]*?track\(Action\.buyIntent, card\(\)/);

  // D9: Bid is a real link (no router) carrying the best buy offer's own facet.
  assert.match(tile, /const sellHref = \(\) => `\$\{deskUrl\(\)\}\$\{sellQuery\(bidView\(\) \|\| \{\}\)\}`/);
  assert.match(tile, /<a[\s\S]*?class="quote-bid"[\s\S]*?href=\{sellHref\(\)\}[\s\S]*?onClick=\{onBidSideEffects\}[\s\S]*?aria-label=\{bidName\(\)\}/);
  assert.match(tile, /track\(Action\.sell, card\(\)/);
  assert.match(tile, /Bid × \{bidView\(\)\.bids\}<\/span>[\s\S]*?class="quote-facet">\{bidView\(\)\.facet\}/);

  // Accessible names carry amount, unit, offer count AND the concrete facet.
  assert.match(tile, /Buy from \$\{view\.amount\} \$\{view\.code\}, \$\{view\.offers\} offers, \$\{view\.facet \|\| 'any condition'\}/);
  assert.match(tile, /Sell to best offer \$\{amount\.amount\} \$\{amount\.code\}, \$\{bid\.bids\} offers, \$\{bid\.facet \|\| 'any condition'\}/);
  // The dropped name/rarity/number/set stay reachable via the link + sr-only text.
  assert.match(tile, /aria-label=\{hiddenIdentity\(\)\}[\s\S]*?title=\{hiddenIdentity\(\)\}/);
  assert.match(tile, /<span class="sr-only">\{hiddenIdentity\(\)\}<\/span>/);

  // Trend chip: only where the tile carries its sold-day evidence (trendFromCard),
  // drawn for a non-zero move, coloured up / down, named by trendName().
  assert.match(tile, /const showTrend = \(\) => trend\(\) != null/);
  assert.match(tile, /class=\{\['quote-trend', trend\(\)\.dir === 'up' \? 'is-up' : 'is-down'\]\}/);
  assert.match(tile, /class="quote-trend-value"/);
  assert.match(tile, /aria-label=\{trendName\(\)\.label\}/);
  assert.match(tile, /title=\{trendName\(\)\.title\}/);
  assert.doesNotMatch(tile, /over the last week/);
  // PH-C083: the chip paints the figure and stops there — what it measured is
  // carried by the accessible name and the title, never as a word on the tile.
  assert.match(
    tile,
    /<span class="quote-trend-value">\{`\$\{Math\.abs\(trend\(\)\.pct\)\}%`\}<\/span>\s*<\/span>/,
  );
  assert.doesNotMatch(tile, /quote-trend-facet/, 'the facet label is not rendered on the tile');

  // The bar is a ROW OF CONTROLS at the bottom inset, never a full-width strip.
  assert.match(css, /\.tile-quote \.quote-bar \{[^}]*position: absolute;[^}]*bottom: 0/);
  // A chip keeps its own text: the bar wraps to a second line instead of
  // shrinking the pill, and the pill clips rather than painting over the Bid.
  assert.match(css, /\.tile-quote \.quote-bar \{[^}]*flex-wrap: wrap/);
  assert.doesNotMatch(css, /\.tile-quote \.quote-bar \{[^}]*justify-content: space-between/);
  assert.match(css, /\.tile-quote \.quote-bid \{[^}]*margin-left: auto/);
  assert.match(css, /\.tile-quote \.quote-ask,[\s\S]*?overflow: hidden/);
  assert.doesNotMatch(css, /\.tile-quote \.quote-bar\.is-full \.quote-ask \{ flex-basis: 100%; \}/);
  assert.match(css, /\.tile-quote \.quote-bar\.is-full \.quote-ask \{ flex: 0 0 auto; \}/);
  assert.match(css, /\.tile-quote \.quote-ask,[\s\S]*?background: rgb\(0 0 0 \/ 0\.55\)/);
  assert.match(css, /\.tile-quote \.quote-bar \{[^}]*pointer-events: none/);
  assert.match(css, /\.tile-quote \.quote-ask,[\s\S]*?pointer-events: auto/);
  // Buy is compact, red, ONE line and AA-legible; Bid keeps its dark caption.
  assert.match(css, /\.tile-quote \.quote-ask \{[^}]*flex-direction: row;[^}]*white-space: nowrap;[^}]*background: #d0202a/);
  assert.match(css, /\.tile-quote \.quote-ask:hover,[\s\S]*?background: #b3161f/);
  assert.match(css, /\.tile-quote \.quote-ask\.is-static \{[^}]*background: rgb\(0 0 0 \/ 0\.55\)/);
  assert.match(css, /\.tile-quote \.quote-bid:hover,[\s\S]*?background: rgb\(0 0 0 \/ 0\.74\)/);
  // Bid price sits one size class below the ask amount.
  assert.match(css, /\.tile-quote \.quote-amt \{[^}]*font-size: 0\.95rem/);
  assert.match(css, /\.tile-quote \.quote-bid \.quote-amt \{[^}]*font-size: 0\.8rem/);
  // D7: the trend chip background is OPAQUE so the text reaches 4.5:1 on any card.
  assert.match(css, /\.tile-quote \.quote-trend \{[\s\S]*?background: #161d29;/);
  assert.match(css, /\.tile-quote \.quote-trend\.is-up \{ color: #3dcf74; \}/);
  assert.match(css, /\.tile-quote \.quote-trend\.is-down \{ color: #ff7a7a; \}/);
  // The chip inherits `.tile-art` line-height: 0 — so it sets its own, stays on one
  // line and ellipsises an extreme figure inside the art instead of overflowing.
  assert.match(css, /\.tile-quote \.quote-trend \{[^}]*line-height: 1\.25;[^}]*white-space: nowrap;[^}]*max-width: calc\(100% - 0\.9rem\)/);
  assert.match(css, /\.tile-quote \.quote-trend-value \{[^}]*text-overflow: ellipsis/);
  // The facet caption sits under the value and keeps its own room: the chip clips the
  // figure, never the words that say what it measured (the chip's gap spaces it).
  assert.match(
    css,
    /\.tile-quote \.quote-trend-facet \{[^}]*font-size: 0\.8em;[^}]*opacity: 0\.8;[^}]*flex: none;[^}]*white-space: nowrap;/,
  );
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-trend \{[^}]*line-height: 1\.25;[^}]*white-space: nowrap;/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-trend-value \{[^}]*text-overflow: ellipsis/);
  assert.match(
    landing,
    /\.landing-rail \.tile-quote \.quote-trend-facet \{[^}]*font-size: 0\.8em;[^}]*opacity: 0\.8;[^}]*flex: none;[^}]*white-space: nowrap;/,
  );
  // D8: focus-within (not focus-visible on the div) drives the keyboard zoom + rings.
  assert.match(css, /\.tile-quote:focus-within > \.tile-art:has\(> img\) \{[\s\S]*?transform: scale\(1\.12\)/);
  assert.match(css, /\.tile-quote \.tile-link:focus-visible,[\s\S]*?outline: 2px solid var\(--yellow\)/);
  // The landing rails use the same quote DOM, so home.css carries the mirror.
  assert.match(landing, /\.landing-rail \.tile-quote > \.tile-art \{/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-bar \{/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-bar \{[^}]*flex-wrap: wrap/);
  assert.doesNotMatch(landing, /\.landing-rail \.tile-quote \.quote-bar \{[^}]*justify-content: space-between/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-bid \{[^}]*margin-left: auto/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-ask,[\s\S]*?overflow: hidden/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-ask \{[^}]*white-space: nowrap;[^}]*background: #d0202a/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-bar\.is-full \.quote-ask \{ flex: 0 0 auto; \}/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-trend \{[\s\S]*?background: #161d29;/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-trend\.is-up \{ color: #3dcf74; \}/);
});

test('the trend chip says month, near mint and language for up and for down', () => {
  // Run the tile's own naming code with the evidence the producer ships, so the
  // sentences are asserted exactly as a buyer hears or hovers them.
  const words = new Function(`return ${tile.match(/const TREND_FACET_WORDS = (\{[^}]*\});/)[1]}`)();
  const start = tile.indexOf('function trendName() {');
  const end = tile.indexOf('\n  }', start);
  assert.ok(start > 0 && end > start, 'trendName is present');
  const trendName = (trend) =>
    new Function('trend', 'TREND_FACET_WORDS', `${tile.slice(start, end + 4)}\nreturn trendName();`)(
      () => trend,
      words,
    );

  const up = trendName({ dir: 'up', pct: 12.5, condition: 'NM', language: 'EN', recentDays: 6, baselineDays: 5 });
  assert.equal(
    up.label,
    'Up 12.5 percent over the last month, near mint English, 6 sale days against 5 the month before',
  );
  assert.equal(
    up.title,
    'Up 12.5% over the last month (near mint, English; 6 sale days against 5 the month before)',
  );

  const down = trendName({ dir: 'down', pct: -3.5, condition: 'NM', language: 'JP', recentDays: 2, baselineDays: 3 });
  assert.equal(
    down.label,
    'Down 3.5 percent over the last month, near mint Japanese, 2 sale days against 3 the month before',
  );
  assert.equal(
    down.title,
    'Down 3.5% over the last month (near mint, Japanese; 2 sale days against 3 the month before)',
  );

  const zh = trendName({ dir: 'up', pct: 4, condition: 'NM', language: 'ZH', recentDays: 4, baselineDays: 7 });
  assert.equal(
    zh.label,
    'Up 4 percent over the last month, near mint Chinese, 4 sale days against 7 the month before',
  );
  assert.equal(
    zh.title,
    'Up 4% over the last month (near mint, Chinese; 4 sale days against 7 the month before)',
  );
});

test('the fallback chip names all conditions and languages, never near mint', () => {
  const words = new Function(`return ${tile.match(/const TREND_FACET_WORDS = (\{[^}]*\});/)[1]}`)();
  assert.equal(words.ALL, 'all conditions and languages');
  const start = tile.indexOf('function trendName() {');
  const end = tile.indexOf('\n  }', start);
  const trendName = (trend) =>
    new Function('trend', 'TREND_FACET_WORDS', `${tile.slice(start, end + 4)}\nreturn trendName();`)(
      () => trend,
      words,
    );

  // `trendFromCard` hands the pooled facet with no language, so nothing may be
  // claimed about condition or language beyond "all of them".
  const up = trendName({ dir: 'up', pct: 12.5, condition: 'ALL', language: null, recentDays: 6, baselineDays: 5 });
  assert.equal(
    up.label,
    'Up 12.5 percent over the last month, all conditions and languages, 6 sale days against 5 the month before',
  );
  assert.equal(
    up.title,
    'Up 12.5% over the last month (all conditions and languages; 6 sale days against 5 the month before)',
  );

  const down = trendName({ dir: 'down', pct: -3.5, condition: 'ALL', language: null, recentDays: 2, baselineDays: 3 });
  assert.equal(
    down.label,
    'Down 3.5 percent over the last month, all conditions and languages, 2 sale days against 3 the month before',
  );
  assert.equal(
    down.title,
    'Down 3.5% over the last month (all conditions and languages; 2 sale days against 3 the month before)',
  );
});

test('PH-C051: the Buy pill wears the offer condition and language', () => {
  const css = read('../../../market/src/styles.css');
  const landing = read('../../../home/home.css');
  const meta = read('../../../market/src/listing-meta.js');

  // One shared palette in listing-meta.js — the stylesheets never repeat the hexes.
  assert.match(tile, /import \{ conditionChipColors, conditionTone, listingLanguageFlag \} from '@market\/listing-meta\.js'/);
  assert.match(meta, /export const CONDITION_CHIP_COLORS = Object\.freeze\(\{/);
  assert.match(meta, /nm: \{ background: '#6f8f3a', color: '#000000' \}/);
  assert.match(meta, /sp: \{ background: '#9bb84a', color: '#000000' \}/);
  assert.match(meta, /mp: \{ background: '#d4a017', color: '#000000' \}/);
  assert.match(meta, /pl: \{ background: '#c45a22', color: '#000000' \}/);
  assert.match(meta, /poor: \{ background: '#d32f2f', color: '#ffffff' \}/);
  assert.match(meta, /fallback: \{ background: '#d0202a', color: '#ffffff' \}/);
  assert.doesNotMatch(css, /#6f8f3a|#9bb84a|#d4a017|#c45a22|#d32f2f/);
  assert.doesNotMatch(landing, /#6f8f3a|#9bb84a|#d4a017|#c45a22|#d32f2f/);

  // The current ask offer (not the card scan/currency) picks the hue and flag.
  assert.match(tile, /const askColors = \(\) => conditionChipColors\(askView\(\)\.condition\)/);
  assert.match(tile, /const askTone = \(\) => conditionTone\(askView\(\)\.condition\) \|\| 'fallback'/);
  assert.match(tile, /const askFlag = \(\) => \{[\s\S]*?view\.kind !== 'ask' && view\.kind !== 'link'[\s\S]*?listingLanguageFlag\(view\.language\)/);

  // Native button: inline condition tint + flag before Buy.
  assert.match(tile, /class=\{\['quote-ask', \{ 'is-busy': busy\(\) \}\]\}\s*style=\{askColors\(\)\}\s*data-condition=\{askTone\(\)\}[\s\S]*?<Show when=\{askFlag\(\)\}>[\s\S]*?<img class="quote-flag"[\s\S]*?<span class="quote-tag">\{note\(\) === 'Added' \? 'Added' : 'Buy'\}<\/span>/);
  // The CardTrader link wears the same pill treatment; its buy deep link is untouched.
  assert.match(tile, /class=\{\['quote-ask', 'is-link'\]\}\s*style=\{askColors\(\)\}\s*data-condition=\{askTone\(\)\}\s*href=\{askHref\(\)\}[\s\S]*?<Show when=\{askFlag\(\)\}>[\s\S]*?<span class="quote-tag">Buy<\/span>/);

  // Static captions (Last sold / No offers / CardTrader text) stay dark and flag-free.
  const staticRegion = tile.slice(
    tile.indexOf('class="quote-ask is-static"'),
    tile.indexOf("class={['quote-ask', 'is-link']}"),
  );
  assert.doesNotMatch(staticRegion, /askColors|quote-flag/);
  assert.match(css, /\.tile-quote \.quote-ask\.is-static \{[^}]*background: rgb\(0 0 0 \/ 0\.55\)/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-ask\.is-static \{[^}]*background: rgb\(0 0 0 \/ 0\.55\)/);

  // Small existing flag inside the one-line pill, on both surfaces.
  assert.match(css, /\.tile-quote \.quote-flag \{[^}]*width: 0\.85rem;[^}]*height: 0\.85rem;[^}]*border-radius: 50%;[^}]*object-fit: cover/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-flag \{[^}]*width: 0\.85rem;[^}]*height: 0\.85rem;[^}]*border-radius: 50%;[^}]*object-fit: cover/);
  // Keyboard focus keeps the hue (inline style wins) and its visible ring.
  assert.match(css, /\.tile-quote \.tile-link:focus-visible,[\s\S]*?outline: 2px solid var\(--yellow\)/);
  assert.match(landing, /\.landing-rail \.tile-quote \.tile-link:focus-visible,[\s\S]*?outline: 2px solid var\(--yellow, #ffd33d\)/);
  assert.match(css, /\.tile-quote \.quote-ask\[data-condition\]:hover,[\s\S]*?filter: brightness\(0\.94\) saturate\(1\.04\)/);
  assert.match(landing, /\.landing-rail \.tile-quote \.quote-ask\[data-condition\]:hover,[\s\S]*?filter: brightness\(0\.94\) saturate\(1\.04\)/);
});

test('PH-C051: tile identity survives for search engines and no-script readers', () => {
  // (B) Tiles — quote tiles included — are only ever rendered by client scripts.
  // There is no server render in the repo, and the landing rail is mounted by the
  // island's `render`, so the first HTML a no-JS crawler receives carries no tile.
  assert.doesNotMatch(tile, /renderToString|@solidjs\/server/);
  const island = read('../landing/island.jsx');
  assert.match(island, /import \{ render \} from '@solidjs\/web'/);
  assert.doesNotMatch(island, /renderToString/);
  const landingHtml = read('../../../index.html');
  assert.match(landingHtml, /data-landing-rail="bestSellers"/);
  assert.doesNotMatch(landingHtml, /tile-quote|tile-art|tile-link|CardTile/);

  // The shared identity strings the tile and every image alt are built from keep
  // name + number + set — exactly what the quote redesign dropped from the visible
  // footer — so they survive for JS crawlers, screen readers and the DOM.
  const identityModule = read('../../../market/src/identity.js');
  assert.match(identityModule, /tileLine: \[rarity, number, set\]\.filter\(Boolean\)\.join\(' · '\)/);
  const seo = read('../../../market/src/seo.js');
  assert.match(seo, /\[displayName\(card\), identity\.set, identity\.number, label\]/);

  // Inside the quote tile that identity is REAL text (visually hidden) on the link
  // and in the alt of the card image.
  const quoteRegion = tile.slice(tile.indexOf("'tile-quote'"), tile.indexOf("class={['quote-bar'"));
  assert.match(tile, /const hiddenIdentity = \(\) => \{[\s\S]*?displayName\(card\(\)\), line[\s\S]*?join\(' · '\);/);
  assert.match(quoteRegion, /<span class="sr-only">\{hiddenIdentity\(\)\}<\/span>/);
  assert.match(quoteRegion, /aria-label=\{hiddenIdentity\(\)\}/);
  assert.match(quoteRegion, /alt=\{cardImageAlt\(card\(\)\)\}/);

  // The only crawler-first card HTML that exists is the OG page, and it keeps the
  // identity as real heading text and image alt (name · set · number) too.
  const cardOg = read('../../../workers/marketplace-card-og.js');
  assert.match(cardOg, /imageCaption = \[payload\.name, payload\.setName, payload\.number, cardLabel\]/);
  assert.match(cardOg, /<img src="\$\{image\}" alt="\$\{imageAlt\}" \/>/);
  assert.match(cardOg, /<h1>\$\{h1\}<\/h1>/);
});

