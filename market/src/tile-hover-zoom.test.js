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

// The tile's own image frame: the element that carries the edge crop.
const FRAME = '.tile:not(.tile-album):not(.tile-row)';
const esc = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

test('hover and keyboard focus zoom the image tile frame, not the bare scan', () => {
  const zoom = new RegExp(
    `^\\s*${esc(FRAME)}:hover > \\.tile-art,\\s*${esc(FRAME)}:focus-visible > \\.tile-art \\{[^}]*transform: scale\\(1\\.12\\)`,
    'm',
  );
  assert.match(css, zoom);
  // The frame is what animates, upward from its own bottom edge as the scan did.
  assert.match(css, /\.tile-art \{[^}]*transform-origin: 50% 100%;[^}]*transition: transform 0\.12s ease-out/);
  // Nothing enlarges the scan on its own for a hovering pointer.
  assert.doesNotMatch(pointerOnly(css), /\.tile[^{]*:hover[^{]*img \{[^}]*transform: scale/);
  assert.doesNotMatch(pointerOnly(landing), /\.tile[^{]*:hover img \{[^}]*transform: scale/);
});

test('the zoomed tile keeps the frame rounding and the crop it shows', () => {
  assert.match(
    atMedia(css, 'hover: hover'),
    new RegExp(`${esc(FRAME)}:hover > \\.tile-art > img,[\\s\\S]*?border-radius: inherit`),
  );
});

test('the rail reserves the grown art and edge tiles grow inward', () => {
  // 12% of the 63:88 art height, so the scroll container cannot slice the zoom.
  assert.match(css, /--rail-hover-bleed: calc\(var\(--rail-tile\) \* 88 \/ 63 \* 0\.12 \+ 0\.5rem\)/);
  assert.match(landing, /--rail-hover-bleed: calc\(var\(--rail-tile\) \* 88 \/ 63 \* 0\.11 \+ 0\.5rem\)/);
  // The bleed rises past the rail heading, which keeps its own clicks.
  assert.match(css, /\.carousel-head \{[^}]*position: relative;[^}]*z-index: 1/);
  assert.match(landing, /\.home-head \{[^}]*z-index: 1/);
  assert.match(
    css,
    new RegExp(
      `\\.carousel-track > \\.tile:first-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art,\\s*` +
        `\\.grid > \\.tile:first-child:not\\(\\.tile-album\\):not\\(\\.tile-row\\) > \\.tile-art \\{[^}]*transform-origin: 0 100%`,
    ),
  );
  assert.match(css, /\.grid > \.tile:last-child:not\(\.tile-album\):not\(\.tile-row\) > \.tile-art \{[^}]*transform-origin: 100% 100%/);
  assert.match(landing, /\.landing-rail \.carousel-track > \.tile:last-child > \.tile-art \{[^}]*transform-origin: 100% 100%/);
  // The home column clips to stop panning; the clip leaves the enlargement room.
  assert.match(css, /\.page\.home \{[^}]*overflow: clip;[^}]*overflow-clip-margin: 24px/);
  // Set desk tiles clip themselves with their own paint containment.
  assert.match(css, /\.set-desk \.grid > \.tile:hover,\s*\.set-desk \.grid > \.tile:focus-visible \{[^}]*content-visibility: visible/);
});

test('reduced motion drops the zoom and touch keeps the old pop-out', () => {
  for (const source of [css, landing]) {
    const reduce = atMedia(source, 'prefers-reduced-motion: reduce');
    assert.match(reduce, /\.tile-art\s*[,{][\s\S]*?transition: none/);
    assert.match(reduce, /:hover > \.tile-art,[\s\S]*?transform: none/);
    // A tap surface has no frame to grow, so its scan keeps enlarging alone.
    const touch = atMedia(source, 'hover: none');
    assert.match(touch, /:hover img \{[^}]*transform: scale\(1\./);
    assert.doesNotMatch(touch, /:hover > \.tile-art\s*\{[^}]*transform/);
  }
});

test('the landing rail zooms its tile frame the same way', () => {
  assert.match(
    landing,
    /^(\s*)\.landing-rail \.tile:hover > \.tile-art,\s*\.landing-rail \.tile:focus-visible > \.tile-art \{[^}]*transform: scale\(1\.1\)/m,
  );
  assert.match(
    landing,
    /\.landing-rail \.tile-art \{[\s\S]*?overflow: hidden;[\s\S]*?border-radius: 18px 18px 0 0;[\s\S]*?transform-origin: 50% 100%/,
  );
  // The landing scan no longer pops out of its tile on its own.
  assert.doesNotMatch(landing, /^\.landing-rail \.tile:hover img \{/m);
});
