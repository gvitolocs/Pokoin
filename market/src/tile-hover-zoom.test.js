import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const here = dirname(fileURLToPath(import.meta.url));
const css = readFileSync(join(here, 'styles.css'), 'utf8');
const landing = readFileSync(join(here, '..', '..', 'home', 'home.css'), 'utf8');

const atMedia = (source, media) =>
  (source.match(new RegExp(`@media \\(${media}\\) \\{[\\s\\S]*?\\n\\}`, 'g')) || []).join('\n');
/** Everything a hovering pointer can match: the tap block is left out. */
const pointerOnly = (source) => source.replace(/@media \(hover: none\) \{[\s\S]*?\n\}/g, '');

// The tile's own image frame: the element that carries the edge crop. A
// skeleton or a tile whose scan never arrived has no picture to enlarge.
const TILE = '.tile:not(.tile-album):not(.tile-row):not(.tile-skel)';
const ART = '.tile-art:has(> img)';
const esc = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const frameZoom = (tile, art) =>
  new RegExp(`^\\s*${esc(tile)}:hover > \\s*${esc(art)},\\s*${esc(tile)}:focus-visible > ${esc(art)} \\{`, 'm');

test('hover and keyboard focus zoom the image tile frame, not the bare scan', () => {
  assert.match(css, frameZoom(TILE, ART));
  assert.match(atMedia(css, 'hover: hover'), /transform: scale\(1\.12\)/);
  // The frame is what animates, upward from its own bottom edge as the scan did.
  assert.match(css, /\.tile-art \{[^}]*transform-origin: 50% 100%;[^}]*transition: transform 0\.12s ease-out/);
  // Nothing enlarges the scan on its own for a hovering pointer.
  assert.doesNotMatch(pointerOnly(css), /\.tile[^{]*:hover[^{]*img \{[^}]*transform: scale/);
  assert.doesNotMatch(pointerOnly(landing), /\.tile[^{]*:hover[^{]*img \{[^}]*transform: scale/);
});

test('a skeleton or an unloaded tile never enlarges', () => {
  for (const [source, tile, art] of [[css, TILE, ART], [landing, '.landing-rail .tile:not(.tile-skel)', ART]]) {
    assert.match(source, frameZoom(tile, art));
    assert.ok(tile.includes('.tile-skel'), 'the zoom selector dropped the skeleton exclusion');
    assert.ok(art.includes(':has(> img)'), 'the zoom selector dropped the loaded-scan guard');
  }
});

test('a keyboard-focused tile stacks above its neighbours like a hovered one', () => {
  assert.match(css, /\.tile:hover \{[^}]*z-index: 4[\s\S]*?\}\s*\n\s*(\/\*[\s\S]*?\*\/\s*)?\.tile:focus-visible \{[^}]*z-index: 4/);
  assert.match(landing, /\.landing-rail \.tile:hover \{[^}]*z-index: 4[\s\S]*?\}\s*\n\s*(\/\*[\s\S]*?\*\/\s*)?\.landing-rail \.tile:focus-visible \{[^}]*z-index: 4/);
});

test('the zoomed tile keeps the frame rounding and the crop it shows', () => {
  assert.match(
    atMedia(css, 'hover: hover'),
    new RegExp(`${esc(TILE)}:hover > \\.tile-art > img,[\\s\\S]*?border-radius: inherit`),
  );
});

test('the rail and the page column reserve the grown art, from the factor', () => {
  // 12% of the 63:88 art height, so the scroll container cannot slice the zoom.
  assert.match(css, /--rail-hover-bleed: calc\(var\(--rail-tile\) \* 88 \/ 63 \* 0\.12 \+ 0\.5rem\)/);
  assert.match(landing, /--rail-hover-bleed: calc\(var\(--rail-tile\) \* 88 \/ 63 \* 0\.11 \+ 0\.5rem\)/);
  // The bleed rises past the rail heading, which keeps its own clicks.
  assert.match(css, /\.carousel-head \{[^}]*position: relative;[^}]*z-index: 1/);
  assert.match(landing, /\.home-head \{[^}]*z-index: 1/);
  // Edge tiles turn the (1.12 - 1) / 2 = 6% sideways growth inward instead of
  // growing toward the clip: rails at both ends, grids at both ends too.
  assert.match(
    css,
    new RegExp(
      `\\.carousel-track > \\.tile:first-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art,\\s*` +
        `\\.grid > \\.tile:first-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art \\{[^}]*transform-origin: 0 100%`,
    ),
  );
  assert.match(
    css,
    new RegExp(
      `\\.carousel-track > \\.tile:last-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art,\\s*` +
        `\\.grid > \\.tile:last-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art \\{[^}]*transform-origin: 100% 100%`,
    ),
  );
  assert.match(landing, /\.landing-rail \.carousel-track > \.tile:first-child > \.tile-art \{[^}]*transform-origin: 0 100%/);
  assert.match(landing, /\.landing-rail \.carousel-track > \.tile:last-child > \.tile-art \{[^}]*transform-origin: 100% 100%/);
  // The home column keeps its pan lock and the grid keeps a zoomed tile inside it:
  // the sideways reach is computed from the scale factor against the widest track
  // the grid can produce, and the grid takes it as an inset. No clip-margin needed.
  assert.match(
    css,
    /\.page\.home \{[^}]*overflow: clip;[^}]*--tile-zoom-reach: calc\(\(1\.12 - 1\) \/ 2 \* \(\(3 \* 10\.5rem \+ 0\.85rem\) \/ 2\)\)/,
  );
  assert.match(css, /\.page\.home \.grid \{[^}]*padding-inline: calc\(var\(--tile-zoom-reach\) \+ 0\.25rem\)/);
  assert.doesNotMatch(css, /overflow-clip-margin\s*:/);
  // Set desk tiles clip themselves with their own paint containment.
  assert.match(css, /\.set-desk \.grid > \.tile:hover,\s*\.set-desk \.grid > \.tile:focus-visible \{[^}]*content-visibility: visible/);
});

test('reduced motion drops the zoom and touch keeps the old pop-out', () => {
  const reduce = atMedia(css, 'prefers-reduced-motion: reduce');
  assert.match(reduce, /\.tile-art\s*[,{][\s\S]*?transition: none/);
  assert.match(reduce, new RegExp(`^\\s*${esc(TILE)}:hover > \\.${esc('tile-art:has(> img)')},`, 'm'));
  assert.match(reduce, new RegExp(`${esc(TILE)}:hover > \\.tile-art:has\\(> img\\),[\\s\\S]*?transform: none`));
  // A tap surface has no frame to grow, so the bare scan enlarges as it always
  // did, and a list thumb still cancels it the way it always did.
  const touch = atMedia(css, 'hover: none');
  assert.match(touch, /\.tile:not\(\.tile-album\):hover img \{[^}]*transform: scale\(1\.12\)/);
  assert.doesNotMatch(touch, /:not\(\.tile-row\):hover img/);
  assert.doesNotMatch(touch, /:hover > \.tile-art\s*\{[^}]*transform/);
  assert.ok(
    css.indexOf('.tile-row:hover .art-cut img') > css.search(/\.tile:not\(\.tile-album\):hover img \{/),
    'the list-thumb cancel rule must win over the touch pop-out',
  );

  const landingReduce = atMedia(landing, 'prefers-reduced-motion: reduce');
  assert.match(landingReduce, /\.landing-rail \.tile-art,[\s\S]*?transition: none/);
  assert.match(landingReduce, /\.landing-rail \.tile:not\(\.tile-skel\):hover > \.tile-art:has\(> img\),[\s\S]*?transform: none/);
  const landingTouch = atMedia(landing, 'hover: none');
  assert.match(landingTouch, /\.landing-rail \.tile:hover img \{[^}]*transform: scale\(1\.1\)/);
  assert.doesNotMatch(landingTouch, /:hover > \.tile-art\s*\{[^}]*transform/);
});

test('the landing rail zooms its tile frame the same way', () => {
  assert.match(
    landing,
    /\.landing-rail \.tile-art \{[\s\S]*?overflow: hidden;[\s\S]*?border-radius: 18px 18px 0 0;[\s\S]*?transform-origin: 50% 100%/,
  );
  // The landing scan no longer pops out of its tile for a hovering pointer.
  assert.doesNotMatch(pointerOnly(landing), /^\.landing-rail \.tile:hover img \{/m);
});
