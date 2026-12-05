import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'styles.css'), 'utf8');

test('home rail arrows sit in a reserved gutter beside the track', () => {
  assert.match(css, /grid-template-columns:\s*var\(--rail-gutter\) minmax\(0, 1fr\) var\(--rail-gutter\)/);
  assert.match(css, /\.rail-next:disabled,\s*\.rail-prev:disabled \{[^}]*opacity:\s*0/);
  assert.match(css, /\.rail-scroll > \.carousel-track \{[^}]*overflow:\s*visible/);
  assert.match(css, /\.rail-scroll \{[^}]*margin-top:\s*calc\(-1 \* var\(--rail-hover-bleed\)\)/);
  assert.match(css, /\.rail-scroll \{[^}]*padding-top:\s*var\(--rail-hover-bleed\)/);
  assert.match(css, /\.rail-wrap > \.rail-scroll \{[^}]*padding-inline:\s*calc\(var\(--rail-gutter\) \+ var\(--rail-gutter-gap\)\)/);
  assert.match(css, /\.rail-wrap \{[^}]*--rail-tile:\s*13\.5rem/);
  assert.match(css, /\.carousel-track \{[^}]*grid-auto-columns:\s*var\(--rail-tile\)/);
  assert.match(css, /\.carousel-track \{[^}]*gap:\s*0\.4rem/);
  assert.match(css, /\.rail-next,\s*\.rail-prev \{[^}]*var\(--rail-tile\) \* 88 \/ 63/);
  assert.doesNotMatch(css, /\.tile\.rail-end:hover img/);
  assert.doesNotMatch(css, /\.rail-prev \{ left: 0; \}/);
});

test('phone card info header stays a fixed height so printings do not jump the scan', () => {
  assert.match(css, /@media \(max-width: 480px\) \{[\s\S]*?\.asset-header \{[^}]*height:\s*5\.75rem/);
  assert.match(css, /@media \(max-width: 480px\) \{[\s\S]*?\.asset-title-row h1 \{[^}]*text-overflow:\s*ellipsis/);
  assert.match(css, /@media \(max-width: 480px\) \{[\s\S]*?\.asset-sub \{[^}]*white-space:\s*nowrap/);
});

test('CardTile art is a fixed 63:88 slot so missing or oddly sized scans do not shrink the tile', () => {
  assert.match(css, /\.tile-art img,\s*\.tile-art \.tile-ph \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.match(css, /\.tile-ph \{[^}]*width:\s*100%/);
  assert.match(css, /\.tile-ph \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.match(css, /\.art-frame img\.missing-card[^}]*border-radius:\s*var\(--tcg-corner\)/);
});

test('desk scan is a fixed 63:88 poker slot that does not flex with the panel', () => {
  assert.match(css, /\.art-frame \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.match(css, /\.hero-art-col \.art-frame \{[^}]*flex:\s*none/);
  assert.match(css, /\.hero-art-col \.art-frame \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.doesNotMatch(css, /\.hero-art-col \.art-frame \{[^}]*flex:\s*1/);
});

test('sold graph tile is a fixed 12rem whether empty or plotted', () => {
  assert.match(css, /\.sold-graph \{[^}]*height:\s*12rem/);
  assert.match(css, /\.sold-graph \{[^}]*max-height:\s*12rem/);
  assert.match(css, /\.sold-graph-empty \{[^}]*position:\s*absolute/);
  assert.match(css, /\.sold-graph-filters \{[^}]*position:\s*absolute/);
  assert.match(css, /\.sold-graph-filters \{[^}]*flex-wrap:\s*nowrap/);
  assert.match(css, /\.sold-graph-filters \{[^}]*align-items:\s*center/);
  assert.doesNotMatch(css, /\.sold-graph-filter-row \{/);
  assert.match(css, /\.sold-graph-units \{[^}]*height:\s*1\.7rem/);
  assert.match(css, /\.sold-graph-units \{[^}]*align-items:\s*center/);
  assert.match(css, /\.sold-graph-tip \{[^}]*z-index:\s*5/);
  assert.match(css, /\.sold-graph-filters select \{[^}]*min-width:\s*0/);
  assert.match(css, /\.sold-graph-filters select \{[^}]*flex:\s*0 1 9\.4rem/);
  assert.match(css, /@media \(max-width: 720px\)[\s\S]*?\.sold-graph-filters \{[^}]*gap:\s*0\.12rem/);
  assert.match(css, /\.sold-graph-filters select\.is-solo \{[^}]*appearance:\s*none/);
  assert.match(css, /\.sold-graph\.is-all \{[^}]*--sold-line:\s*#f3f4f7/);
  assert.match(css, /\.sold-graph\.is-nm \{[^}]*--sold-line:\s*#147a3f/);
  assert.match(css, /\.sold-graph\.is-sp \{[^}]*--sold-line:\s*#3dcf74/);
  assert.match(css, /\.sold-graph\.is-mp \{[^}]*--sold-line:\s*var\(--yellow\)/);
  assert.match(css, /\.sold-graph\.is-pl \{[^}]*--sold-line:\s*#b87333/);
  assert.match(css, /\.sold-graph\.is-poor \{[^}]*--sold-line:\s*#e44545/);
  assert.doesNotMatch(css, /\.analytics-empty \{/);
});

test('CardTile art covers the tile frame: flush slot, cover fit, tile top radius', () => {
  const frames = css.match(/\.tile-art \{[^}]*\}/g) || [];
  const flush = frames.find((block) => /border-radius:\s*16px 16px 0 0/.test(block));
  assert.ok(flush, '.tile-art frame with the tile top radius');
  assert.match(flush, /padding:\s*0;/);
  assert.match(flush, /overflow:\s*hidden;/);
  // No .tile-art rule pads the scan on any side any more (desktop 0.5rem / phone 0.45rem inset).
  assert.equal(frames.filter((block) => /padding:\s*0\.[45]rem/.test(block)).length, 0, 'inset art padding left');
  // The scan fills the 63:88 slot: an off-ratio file crops, never letterboxes.
  assert.match(css, /\.tile-art img,\s*\.tile-art \.tile-ph \{[^}]*aspect-ratio:\s*63 \/ 88/);
  assert.match(css, /\.tile-art img \{[^}]*object-fit:\s*cover;[^}]*object-position:\s*center/);
  // The caption keeps its gap: .tile-meta pads its own top, the art slot no longer does.
  assert.match(css, /\.tile-meta \{[^}]*padding:\s*0\.55rem 0\.55rem 0\.75rem/);
  // The hover and keyboard-focus preview still pops the scan out of the frame.
  assert.match(
    css,
    /\.tile:not\(\.tile-album\):hover > \.tile-art,\s*\.tile:not\(\.tile-album\):focus-visible > \.tile-art \{[^}]*overflow:\s*visible/,
  );
  // The loading shimmer fills the same flush slot instead of a smaller card inside it.
  assert.match(
    css,
    /\.tile:not\(\.tile-album\):not\(\.tile-row\) \.tile-art > \.tile-ph \{[^}]*border-radius:\s*16px 16px 0 0/,
  );
  // List rows and album cells keep their own frames.
  assert.match(css, /\.tile-row \.tile-art \{[^}]*border-radius:\s*0;[^}]*overflow:\s*visible/);
  assert.match(css, /\.tile-album \.tile-art \{[^}]*padding:\s*0;[^}]*overflow:\s*hidden;[^}]*border-radius:\s*0/);
});

test('More versions sits on a gold halo so the link is visible without set circles', () => {
  assert.match(css, /\.more-versions \{[^}]*box-shadow:/);
  assert.match(css, /\.more-versions \{[^}]*color:\s*var\(--yellow\)/);
  assert.match(css, /\.more-versions\.is-solo \{[^}]*box-shadow:/);
});

test('era names are gold links to the era setlist (CSS)', () => {
  assert.match(css, /\.era-link \{[^}]*color:\s*var\(--yellow\)/);
});

test('set browse list view is one column with compact row tiles', () => {
  assert.match(css, /\.grid\.is-list \{[^}]*grid-template-columns:\s*1fr/);
  assert.match(css, /\.tile-row \{[^}]*flex-direction:\s*row/);
  assert.match(css, /\.tile-row \.tile-art \{[^}]*flex:\s*0 0 auto/);
  assert.match(css, /\.tile-row \.art-cut \{[^}]*width:\s*5\.6rem/);
});

test('an off-screen set desk grid tile reserves the quote height, not a list row', () => {
  const base = css.match(/\n\.set-desk \.grid > \.tile \{([^}]*)\}/);
  const grid = css.match(/\n\.set-desk \.grid:not\(\.is-list\) > \.tile \{([^}]*)\}/);
  assert.ok(base, 'off-screen tiles still skip layout and paint');
  assert.match(base[1], /content-visibility:\s*auto/);
  assert.match(base[1], /contain-intrinsic-size:\s*auto 360px/);
  assert.ok(grid, 'the grid reserves its own height');
  assert.match(grid[1], /contain-intrinsic-size:\s*auto 237px/);
  assert.equal(grid[1].includes('content-visibility'), false, 'the grid rule only changes the reserve');
  assert.ok(css.indexOf('.set-desk .grid:not(.is-list) > .tile {') > css.indexOf('.set-desk .grid > .tile {'));
  // The list-mode class the :not() keys on is the one the set desk sets.
  const expansion = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), '../../solid/src/pages/Expansion.jsx'),
    'utf8',
  );
  assert.match(expansion, /class=\{view\(\) === 'list' \? 'grid is-list' : 'grid'\}/);
});

test('unpriced CardTile copy is Out of stock, not an em dash (CSS)', () => {
  assert.match(css, /\.tile-meta \.oos \{[^}]*font-size:\s*0\.72rem/);
});

// The tile/artist/pile markup is guarded in solid/src/components/tiles.test.js.
test('artist album tiles are photos of the leftover illustration, not hover-scaled cards (CSS)', () => {
  // Piles wrap the tile in a div, so two-row tall cards must span from the wrapper.
  assert.match(css, /\.tile-pile-wrap\.tile-pile-tall \{[^}]*grid-row:\s*span 2/);
  // Shift/ctrl/meta on a pile extends the selection; only plain clicks open the overlay.
  // Fast flings that skip past the sentinel must still load more tiles.
  // Once the sentinel is above the viewport, appending reflows rows above the user.
  assert.doesNotMatch(css, /\.tile-album \.tile-art::before \{[^}]*backdrop-filter:/);
  assert.doesNotMatch(css, /\.tile-album \.tile-art::after \{[^}]*backdrop-filter:/);
  assert.match(css, /\.grid\.album-grid \{[^}]*grid-template-columns:\s*repeat\(4/);
  assert.match(css, /\.grid\.album-grid \{[^}]*grid-auto-flow:\s*dense/);
  assert.doesNotMatch(css, /html, body \{\s*overflow-x:\s*clip/);
  assert.doesNotMatch(css, /\.page, \.card-page \{[^}]*overflow-x:\s*clip/);
  assert.doesNotMatch(css, /\.tile-album \{[^}]*overscroll-behavior:\s*none/);
  assert.match(css, /\.tile-album \{[^}]*contain:\s*paint/);
  assert.match(css, /\.shell \{[^}]*max-width:\s*100%/);
  assert.match(css, /html \{\s*overscroll-behavior-x:\s*none/);
  assert.match(css, /\.page\.home \{\s*overflow:\s*clip/);
  assert.match(css, /html:has\(\.page\.home\) \{\s*overflow-x:\s*clip/);
  assert.match(
    css,
    /@supports \(object-view-box: none\) \{[\s\S]*?left:\s*0;[\s\S]*?object-view-box:\s*xywh\(/,
  );
  assert.match(css, /\.tile-album \{/);
  assert.match(css, /\.tile-album\.tile-tall \{[^}]*grid-row:\s*span 2/);
  assert.match(css, /\.tile-album\.tile-tall \{[^}]*width:\s*100%/);
  assert.match(css, /\.tile-album\.tile-tall \{[^}]*align-self:\s*stretch/);
  assert.match(css, /\.tile-album\.tile-tall::before \{[^}]*88 \/ \(2 \* 63\)/);
  assert.match(
    css,
    /\.tile-album:not\(\.tile-tall\):not\(\.is-landscape\):not\(\.tile-item\) \.art-cut,[\s\S]*?aspect-ratio:\s*88 \/ 63/,
  );
  assert.match(css, /\.tile-album\.tile-tall \.art-cut \{[^}]*aspect-ratio:\s*auto/);
  assert.match(css, /\.tile\.tile-album\.tile-tall \.tile-art \.art-cut img,[^}]*width:\s*calc\(100% \/ var\(--art-width\)\)/);
  assert.match(css, /\.tile\.tile-album\.tile-tall \.tile-art \.art-cut img,[^}]*margin-top:\s*calc\(-100% \* var\(--art-top\)/);
  assert.doesNotMatch(css, /\.tile\.tile-album\.tile-tall \.tile-art \.art-cut img,[^}]*height:\s*calc\(100% \/ var\(--art-height\)\)/);
  assert.match(css, /\.tile-album\.tile-item \.tile-art img \{[^}]*object-fit:\s*contain/);
  assert.doesNotMatch(css, /\.tile-album\.tile-tall \.tile-art img \{[^}]*object-fit:\s*contain/);
  assert.doesNotMatch(css, /\.tile-album\.tile-wide \{/);
  assert.match(css, /\.tile-album \.tile-art \{[^}]*padding:\s*0/);
  assert.match(css, /\.tile-album \.tile-meta \{[^}]*position:\s*absolute/);
  assert.match(css, /\.tile-album \.tile-meta \{[^}]*text-align:\s*center/);
  assert.match(css, /\.tile-album \.tile-meta \{[^}]*background:\s*none/);
  assert.doesNotMatch(
    css,
    /\.tile-album:not\(\.tile-tall\):not\(\.is-landscape\):not\(\.tile-item\) \.art-cut img \{[^}]*var\(--art-top\) \* 0\.42/,
  );
  assert.match(
    css,
    /\.tile\.tile-album:not\(\.tile-tall\):not\(\.is-landscape\):not\(\.tile-item\) \.tile-art \.art-cut img,[^}]*width:\s*calc\(100% \/ var\(--art-width\)\)/,
  );
  assert.match(
    css,
    /\.tile\.tile-album:not\(\.tile-tall\):not\(\.is-landscape\):not\(\.tile-item\) \.tile-art \.art-cut img,[^}]*50% - 100%/,
  );
  assert.doesNotMatch(css, /--art-view-y:/);
  assert.doesNotMatch(css, /--art-view-h:/);
  assert.match(
    css,
    /@supports \(object-view-box: none\) \{[\s\S]*?\.tile-album:not\(\.tile-tall\)[\s\S]*?object-fit:\s*contain;[\s\S]*?object-position:\s*center;[\s\S]*?var\(--art-top\)/,
  );
  assert.match(
    css,
    /@supports \(object-view-box: none\) \{[\s\S]*?\.tile-album\.tile-tall[\s\S]*?object-fit:\s*cover;[\s\S]*?var\(--art-height\)/,
  );
  assert.doesNotMatch(
    css,
    /object-view-box:\s*xywh\([\s\S]*?\(1 - var\(--art-top\)\)/,
  );
  assert.match(
    css,
    /\.tile-album:not\(\.is-landscape\):not\(\.tile-item\) \.art-cut \{[^}]*mask-image:\s*linear-gradient\(to bottom, transparent/,
  );
  assert.match(css, /\.tile-album \.tile-art::before \{[^}]*z-index:\s*1/);
  assert.match(
    css,
    /\.tile-album \.tile-art::before \{[^}]*color-mix\(in srgb, var\(--album-shade/,
  );
  assert.match(
    css,
    /\.tile-album \.tile-art::after \{[^}]*color-mix\(in srgb, var\(--album-shade/,
  );
  assert.doesNotMatch(css, /\.tile-album \.tile-art::before \{[^}]*rgb\(8 10 16/);
  assert.match(css, /\.tile-album \.tile-art::before \{[^}]*mask-image:\s*linear-gradient\(to bottom/);
  assert.match(css, /\.tile-album \.tile-art::after \{[^}]*mask-image:\s*linear-gradient\(to top/);
  assert.doesNotMatch(css, /\.tile-album \.tile-meta \{[^}]*backdrop-filter:/);
  assert.doesNotMatch(css, /\.tile-album \.tile-meta::before/);
  assert.match(css, /\.tile\.tile-album:hover img,/);
  assert.match(css, /transform:\s*none !important/);
  assert.match(
    css,
    /\.tile\.tile-album \.art-cut img\.art-figure-layer \{[^}]*transform-origin:[\s\S]*?var\(--figure-cx, calc\(var\(--art-left\) \+ var\(--art-width\) \* 0\.5\)\)/,
  );
  assert.match(
    css,
    /\.tile\.tile-album \.art-cut img\.art-figure-layer \{[^}]*var\(--figure-cy, calc\(var\(--art-top\) \+ var\(--art-height\) \* 0\.5\)\)/,
  );
  assert.match(css, /@keyframes album-figure-in \{[\s\S]*?to \{[^}]*scale:\s*1\.08/);
  assert.match(css, /@keyframes album-figure-out \{[\s\S]*?scale:\s*1\.08[\s\S]*?opacity:\s*0/);
  assert.match(css, /img\.art-figure-hover\[data-figure="in"\] \{[^}]*animation:[^;]*0\.22s/);
  assert.match(css, /img\.art-figure-hover\[data-figure="out"\] \{[^}]*animation:[^;]*0\.2s/);
  assert.match(css, /img\.art-figure-shadow\[data-figure="in"\] \{[^}]*translate:\s*0 6px/);
  assert.doesNotMatch(css, /art-figure-hover[^}]*translateY\(-3%\)/);
  assert.doesNotMatch(css, /art-figure-shadow[^}]*translateY\(-3%\)/);
  assert.doesNotMatch(css, /art-figure-hover[^}]*scale\(1\.18\)/);
  assert.doesNotMatch(css, /art-figure-shadow[^}]*scale\(1\.18\)/);
  assert.match(css, /@property --album-figure-w/);
  assert.match(css, /\.tile-album\.tile-tall \.art-cut \{[^}]*container-type:\s*size/);
  assert.match(
    css,
    /\.tile\.tile-album\.tile-tall \.tile-art \.art-cut img\.art-figure-layer,[\s\S]*?--album-figure-w:\s*max\(/,
  );
  assert.doesNotMatch(
    css,
    /\.tile\.tile-album\.tile-tall \.tile-art \.art-cut img\.art-figure-layer[\s\S]{0,800}?var\(--art-height\) \* 0\.36/,
  );
  assert.match(
    css,
    /\.tile\.tile-album:not\(\.is-landscape\):not\(\.tile-item\):has\(img\.art-figure-hover\) \.art-cut \{[^}]*mask-image:\s*none/,
  );
  // Unclipped grid items get a content-based min height; the pop-out must not grow the track.
  assert.match(
    css,
    /\.tile\.tile-album:has\(img\.art-figure-hover\) \{[^}]*overflow:\s*visible;[^}]*min-height:\s*0/,
  );
  assert.match(
    css,
    /@media \(prefers-reduced-motion: reduce\) \{\s*\.tile\.tile-album \.art-cut img\.art-figure-hover\[data-figure="in"\],[\s\S]*?animation:\s*none !important/,
  );
  assert.match(css, /mask-image:\s*var\(--art-figure-mask\)/);
  assert.match(css, /img\.art-figure-shadow \{[^}]*brightness\(0\) blur\(9px\)/);
  assert.match(css, /img:not\(\.art-figure-layer\)/);
  assert.match(css, /\.tile-cut \.tile-art \.art-cut img \{/);
  assert.match(css, /\.tile-album\.is-landscape \.tile-art \{[^}]*aspect-ratio:\s*88 \/ 63/);
  assert.match(css, /\.tile-album\.is-landscape \.tile-art \{[^}]*container-type:\s*size/);
  assert.match(css, /\.tile\.tile-album\.is-landscape img,[^}]*rotate\(90deg\)/);
});

test('list-form selects use a transparent chevron so Standard is not covered', () => {
  assert.match(css, /\.sell-field select \{[^}]*appearance:\s*none/);
  assert.match(css, /\.sell-field select \{[^}]*background-image:\s*url\("data:image\/svg\+xml/);
  assert.match(css, /\.sell-options-row \.foil-pick \{[^}]*width:\s*7\.4rem/);
});

