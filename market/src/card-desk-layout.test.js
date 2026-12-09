import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { DEAL_BOOK_PHONE_MAX_WIDTH } from './deal-book.js';

const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'styles.css'), 'utf8');

test('card desk version row cannot overflow past the scan', () => {
  assert.match(css, /\.art-num-row \{[^}]*grid-template-columns:\s*auto minmax\(0,\s*1fr\) auto/);
  assert.match(css, /select\.collector-badge\.version-badge \{[^}]*width:\s*100%/);
  assert.match(css, /select\.collector-badge\.version-badge \{[^}]*min-width:\s*0/);
  assert.match(css, /\.card-page\.flutter-page \{[^}]*overflow-x:\s*clip/);
  assert.match(css, /\.card-desk \{[^}]*min-width:\s*0/);
});

// The App/SearchBox side is guarded in solid/src/components/{Chrome,SearchBox}.test.js.
test('extension side-panel desk clips chrome and keeps the version select shrinking', () => {
  assert.match(css, /html\.is-extension-desk \.foot \{[^}]*display:\s*none/);
  assert.match(css, /html\.is-extension-desk \.art-num-row \{[^}]*2\.25rem minmax\(0,\s*1fr\) 2\.25rem/);
});

test('card desk is one tile, its inner panels are flat, the title tile is borderless and Related cards keeps the panel look', () => {
  const rule = (selector) => {
    const at = css.indexOf(selector);
    assert.notEqual(at, -1, selector);
    return css.slice(css.indexOf('{', at), css.indexOf('}', at));
  };
  const flat = 'html:root:root .card-page.flutter-page';
  const tile = rule(`${flat} .card-desk {`);
  assert.match(tile, /background:\s*var\(--g2\)/);
  assert.match(tile, /border:\s*1px solid var\(--g5\)/);
  assert.match(tile, /padding:/);
  assert.match(rule('html.desk-tinted:root:root .card-page.flutter-page .card-desk {'), /background:\s*var\(--desk-surface\)/);
  for (const cls of ['.panel', '.sell-form', '.add-panel', '.reserve-blurb', '.shop-panel']) {
    assert.ok(css.includes(`${flat} .card-desk ${cls}`), cls);
    // Only inside the desk: the flat rule never targets a bare card-page panel.
    assert.ok(!css.includes(`${flat} ${cls}`), `${cls} must stay scoped to .card-desk`);
  }
  const panels = rule(`${flat} .card-desk .shop-panel {`);
  assert.match(panels, /background:\s*transparent/);
  assert.match(panels, /border-color:\s*transparent/);
  assert.match(panels, /box-shadow:\s*none/);
  assert.match(panels, /outline:\s*none/);
  const head = rule(`${flat} .asset-header.shaded {`);
  assert.match(head, /border-color:\s*transparent/);
  assert.match(head, /box-shadow:\s*none/);
  assert.doesNotMatch(head, /background/);
  // Related cards is a plain .panel outside the desk: the shared rule is untouched.
  assert.match(css, /\n\.panel \{\s*background:\s*var\(--g2\);\s*border:\s*1px solid var\(--g5\)/);
});

test('the Shop header shares the desktop row grid, never wraps on phones, and the old select styles are gone', () => {
  assert.match(css, /\.shop-header,\n\s*\.shop-terminal \.shop-row:not\(\.is-profile\) \{[^}]*grid-template-columns:\s*minmax\(9rem, 1\.6fr\) minmax\(0, 1\.3fr\) minmax\(5\.5rem, 1fr\) minmax\(2\.5rem, 0\.5fr\) 4\.25rem/);
  assert.match(css, /\.shop-hseller,\n\s*\.shop-hqty \{ display: none; \}/);
  const phone = css.slice(css.indexOf('.shop-header {\n    flex-wrap: nowrap;'));
  assert.match(phone.slice(0, 120), /flex-wrap:\s*nowrap/);
  assert.doesNotMatch(css, /\.shop-tools/);
});

test('the Vault has no hiding rule any more: an empty one is not rendered at all', () => {
  // Replaces the phone-only `.is-empty` display rule: the row is now conditional
  // markup, so there is no empty box to hide at any width (see Card.test.js for
  // the `<Show when={split().vault.length}>` pin).
  assert.doesNotMatch(css, /vault-panel\.is-empty/);
  assert.doesNotMatch(css, /\.vault-panel \{[^}]*display:\s*none/);
});

test('the Vault and the listing cells are their own bordered, raised boxes inside the flat desk tile; Shop stays transparent', () => {
  assert.match(css, /\.card-desk \.shop-panel \{\s*background: transparent;\s*border-color: transparent;/);
  const box = css.match(/\.card-desk \.vault-panel,\s*[^{]*\.desk-cell \{([^}]*)\}/);
  assert.ok(box, 'the raised box rule must cover both the Vault and the two cells');
  assert.match(box[1], /background:\s*var\(--g3\)/);
  assert.match(box[1], /border:\s*1px solid var\(--g5\)/);
  assert.match(box[1], /padding:/);
  assert.doesNotMatch(box[1], /box-shadow/);
  assert.match(css, /desk-tinted:root:root \.card-page\.flutter-page \.card-desk \.vault-panel,\s*[^{]*\.desk-cell \{\s*background: color-mix\(in srgb, var\(--desk-surface\) 93%, #fff\);\s*border-color: var\(--desk-border\)/);
});

test('the Vault title shares the Seller label style', () => {
  const label = css.match(/\.shop-label \{([^}]*)\}/);
  assert.ok(label);
  for (const rule of [/font-size:\s*0\.72rem/, /font-weight:\s*700/, /letter-spacing:\s*0\.03em/, /text-transform:\s*uppercase/, /gap:\s*0\.35rem/]) {
    assert.match(label[1], rule);
  }
  const header = css.match(/\.shop-header \{([^}]*)\}/)[1];
  assert.match(header, /font-size:\s*0\.72rem/);
  assert.match(header, /letter-spacing:\s*0\.03em/);
});

test('the desk is one grid: art for the whole height, then band, graph, the two cells beside each other, and the sell strip', () => {
  const desk = css.match(/\n\.card-desk \{([^}]*)\}/)[1];
  assert.match(desk, /display:\s*grid/);
  assert.match(desk, /grid-template-columns:\s*300px minmax\(0, 1fr\) minmax\(0, 1fr\)/);
  assert.match(desk, /grid-template-areas:\s*"art band band"\s*"art graph graph"\s*"art cheap offers"\s*"art form form"/);
  // Only the graph row is elastic: it absorbs what the card column has left.
  assert.match(desk, /grid-template-rows:\s*auto 1fr auto auto/);
  // An empty named area still costs a track and a gap, so the two optional rows
  // (Vault, full Shop) must stay out of the map and place themselves instead.
  assert.doesNotMatch(desk, /vault|shop/, 'Vault and Shop must not be declared grid areas');

  const area = (cls, name) => {
    const at = css.indexOf(`\n${cls} {`);
    assert.notEqual(at, -1, cls);
    assert.match(css.slice(at, css.indexOf('}', at)), new RegExp(`grid-area: ${name}`), `${cls} grid-area`);
  };
  area('.hero-art-col', 'art');
  area('.desk-band', 'band');
  area('.desk-graph', 'graph');
  area('.desk-form', 'form');
  area('.cell-cheap', 'cheap');
  area('.cell-offers', 'offers');

  // The optional rows span every column, as rows of their own.
  assert.match(css, /\.card-desk > \.vault-panel,\s*\.card-desk > \.shop-terminal \{\s*grid-column: 1 \/ -1/);
});

test('rows size to their content: the cells hug what they hold and only the graph stretches', () => {
  // The band hugs its content; the two cells stretch to each other so they stay level.
  const band = css.indexOf('\n.desk-band {');
  assert.match(css.slice(band, css.indexOf('}', band)), /align-self:\s*start/, '.desk-band must not stretch');
  for (const cls of ['.cell-cheap', '.cell-offers']) {
    const at = css.indexOf(`\n${cls} {`);
    assert.notEqual(at, -1, cls);
    assert.doesNotMatch(css.slice(at, css.indexOf('}', at)), /align-self:\s*start/, `${cls} must stay level with its neighbour`);
  }
  // A cell is as tall as its rows: no minimum that leaves empty slots under one row. The row cap
  // (three, in deal-book.js) is what keeps 100 listings from stretching the desk.
  assert.doesNotMatch(css, /\.desk-cell \.cell-rows,\s*\.desk-cell \.empty-shop,\s*\.desk-cell \.cell-empty \{[^}]*min-height/);
  assert.match(css, /\.desk-cell \.cell-skel > span:nth-child\(n \+ 2\) \{ display: none; \}/);
  // The set icons under the card scale with the free height of the card column on the wide desk.
  assert.match(css, /\.hero-art-col \.version-links \{\s*flex: 1 1 auto;[^}]*container-type: size;/);
  assert.match(css, /--shortcut-size: min\(clamp\(2\.5rem, 62cqh, 4\.6rem\), \(100cqw - \(var\(--set-count\) - 1\) \* 0\.35rem\) \/ var\(--set-count\)\);/);
  assert.match(css, /\.hero-art-col \.version-shortcuts \{[^}]*flex-wrap: nowrap/);
  assert.match(css, /\.hero-art-col \.set-shortcut-code \{[^}]*overflow: hidden/);
  // The title is one line: no divider under it and See all inside it, not in a footer row.
  const title = css.match(/\n\.desk-cell \.cell-title \{([^}]*)\}/)[1];
  assert.doesNotMatch(title, /border-bottom/);
  assert.match(css, /\.desk-cell \.cell-title \.cell-more \{[^}]*margin:\s*0 0 0 auto/);
  // The sell strip is one line for everyone; the opened form leaves the desk rows for a full-width row.
  assert.match(css, /\.desk-form:has\(> \.sell-form:not\(\.is-collapsed\)\) \{\s*grid-area: auto;\s*grid-column: 1 \/ -1/);
  // The listing form is the tall one; the graph takes whatever height the row has.
  const graph = css.match(/\.desk-graph \.sold-graph \{([^}]*)\}/)[1];
  assert.match(graph, /flex:\s*1 1 auto/);
  assert.match(graph, /max-height:\s*none/);
  // The art column is the one element allowed to span rows, and its shortcuts
  // sink to the bottom so the long left column ends on something.
  assert.match(css, /\.hero-art-col \.art-panel \{[^}]*flex:\s*1/);
  assert.match(css, /\.hero-art-col \.version-links \{[^}]*margin-top:\s*auto/);
});

test('the price band is one strip: a label line, then price + chips, then the buy side', () => {
  const main = css.match(/\.band-main \{([^}]*)\}/)[1];
  assert.match(main, /display:\s*flex/);
  assert.match(main, /flex-wrap:\s*wrap/);
  // The buy side always starts its own line, right-aligned: the band is two
  // content lines at every desk width, never a price line the chips fall off.
  const actions = css.match(/^\.band-actions \{([^}]*)\}/m)[1];
  assert.match(actions, /flex:\s*1 1 100%/);
  assert.match(actions, /justify-content:\s*flex-end/);
  // The chips share the price line at any width: their base is zero, so they
  // fold inside their own box instead of pushing the row count up.
  const facets = css.match(/\.desk-band \.deal-facets \{([^}]*)\}/)[1];
  assert.match(facets, /flex-direction:\s*row/);
  assert.match(facets, /flex:\s*1 1 0/);
  assert.match(facets, /min-width:\s*0/);
  assert.doesNotMatch(facets, /width:\s*100%/);
  // Both chip rows drop the rail's full-width grids: five images that fit, and a
  // language row that folds (a western printing names nine codes).
  const conds = css.match(/\.desk-band \.deal-facet-row\[aria-label="Condition"\] \{([^}]*)\}/)[1];
  assert.match(conds, /grid-template-columns:\s*repeat\(5,\s*minmax\(0,\s*2\.6rem\)\)/);
  const langs = css.match(/\.desk-band \.deal-facet-row\[aria-label="Language"\] \{([^}]*)\}/)[1];
  assert.match(langs, /display:\s*flex/);
  assert.match(langs, /flex-wrap:\s*wrap/);
  // The buy side keeps the heights it had in the old column.
  // The bar is a size container: in a content-sized flex line it needs a width
  // of its own or it collapses to nothing (the signed-out desktop lost it that way).
  assert.match(css, /\.band-actions \.offer-wrap \{ flex: none; width: 17rem; \}/);
  // On desktop the band is one line (price, marketplace links, buy side) over the chips.
  assert.match(css, /grid-template-areas:\s*"price head actions"\s*"facets facets facets"/);
  assert.match(css, /\.desk-band \.band-main \{ display: contents; \}/);
  // Narrower desks give the links their own line instead of sliding them under the bar.
  assert.match(css, /\(min-width: 721px\) and \(max-width: 1279px\) \{[^}]*\{[^}]*"price actions"\s*"head head"\s*"facets facets"/);
  assert.match(css, /\.band-actions \.buy-btn \{ width: auto;/);
});

test('phones restack the desk in the order the owner asked for', () => {
  const at = css.indexOf('@media (max-width: 720px) {\n  .card-desk {\n    grid-template-columns: 1fr;');
  assert.notEqual(at, -1, 'the phone restack must be the desk rule inside the 720 block');
  const block = css.slice(at, css.indexOf('}', at));
  assert.match(
    block,
    /grid-template-areas:\s*"art"\s*"band"\s*"cheap"\s*"offers"\s*"graph"\s*"form"/,
  );
  // The band cannot keep one line: price, chips, offer bar and cart each take a row.
  assert.match(css, /\.desk-band \.band-main \{\s*flex-direction: column;\s*align-items: stretch;/);
  assert.match(css, /\.desk-band \.band-actions \{[^}]*flex-direction: column;/);
  // Stacked, neither box keeps the desktop line-splitting flex.
  assert.match(css, /\.desk-band \.band-actions \{[^}]*flex:\s*none/);
  assert.match(css, /\.desk-band \.deal-facets \{[^}]*flex:\s*none/);
  // and the chips go back to the rail's full-width rows, inside this block.
  assert.match(css.slice(at), /\.desk-band \.deal-facets \{[^}]*flex-direction:\s*column/);
});

test('the row cap deal-book.js counts with is the width the desk restacks at', () => {
  assert.equal(DEAL_BOOK_PHONE_MAX_WIDTH, 720);
  assert.match(css, /@media \(max-width: 720px\) \{\s*\n\s*\.card-desk \{\s*\n\s*grid-template-columns: 1fr/);
});

test('the listing cells are one line per row and the offer line shares their height', () => {
  // The compact line is the Shop's own parts, laid out as a row of the cell.
  const row = css.match(/\.cell-cheap \.shop-row \{([^}]*)\}/)[1];
  assert.match(row, /display:\s*grid/);
  assert.match(row, /grid-template-columns:\s*minmax\(0, 1fr\) auto auto auto/);
  assert.match(row, /padding:\s*0/);
  assert.match(row, /min-height:\s*2\.4rem/);
  assert.match(css, /\.cell-cheap \.shop-offer \{[^}]*display: inline-flex/);
  // One line per offer, and it is as tall as a listing line.
  const offer = css.match(/\.deal-offer \{([^}]*)\}/)[1];
  assert.match(offer, /min-height:\s*2\.4rem/);
  assert.match(offer, /display:\s*flex/);
});

test('the set desk title reserves its print-flag row', () => {
  const deskCss = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'desk.css'), 'utf8');
  const head = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), '../../solid/src/components/Desk.jsx'),
    'utf8',
  );
  // The flag is a 2.7rem round image inside the h1, so the h1 grows when it lands.
  assert.match(head, /class=\{props\.printFlag \? 'page-title has-print-flag' : 'page-title'\}/);
  assert.match(head, /<header class="page-head">/);
  assert.match(deskCss, /\.page-print-flag img \{[^}]*width:\s*2\.7rem;[^}]*height:\s*2\.7rem/);
  const rule = deskCss.match(/\n\.set-desk \.page-head \.page-title \{([^}]*)\}/);
  assert.ok(rule, 'the set desk title has a rule of its own');
  assert.match(rule[1], /min-height:\s*2\.7rem/);
});

test('a narrow desktop keeps the graph readable: tightened filters, then the cells take the full desk', () => {
  // Half a desk is not enough for the overlay filter line at its desktop size.
  const at = css.indexOf('@media (max-width: 1200px) {');
  const tight = css.slice(at, css.indexOf('\n}', at));
  assert.match(tight, /\.sold-graph-filters select \{[^}]*flex:\s*1 1 0/);
  assert.match(tight, /\.sold-graph-filters select,\s*\.sold-graph-filters button,\s*\.sold-graph-units \{[^}]*font-size: 0\.64rem/);
  const stackAt = css.indexOf('@media (max-width: 1000px) {');
  const stack = css.slice(stackAt, css.indexOf('\n}', stackAt));
  assert.match(
    stack,
    /grid-template-areas:\s*"art band band"\s*"graph graph graph"\s*"cheap cheap cheap"\s*"offers offers offers"\s*"form form form"/,
  );
  // The coarse map spans nothing: here no row at all sits beside the art column.
  assert.doesNotMatch(stack, /"art (graph|cheap|offers|form)/);
  // 721–1000px refines it and must therefore come after it: the graph returns to the
  // card's lower half, and only the cheap / offers / form rows stay full-width.
  const mediumAt = css.indexOf('@media (min-width: 721px) and (max-width: 1000px) {');
  assert.ok(mediumAt > stackAt, 'the medium map must refine the stacked one');
  assert.match(
    css.slice(mediumAt, css.indexOf('\n}', mediumAt)),
    /grid-template-areas:\s*"art band band"\s*"art graph graph"\s*"cheap cheap cheap"/,
  );
  // The phone restack (720) still wins over this one, so it must come later.
  assert.ok(
    stackAt < css.indexOf('@media (max-width: 720px) {\n  .card-desk {\n    grid-template-columns: 1fr;'),
    'the 1000px stack must precede the phone restack so the phone wins below 720',
  );
});

test('a narrow desktop band gives the buy side its own line, on one compact row', () => {
  // Even with the art column compacted, the band track here is around 470–550px
  // while the offer bar (17rem) plus the cart button (9.5rem) plus their gap is
  // already 434px: on the shared "price actions" line the actions track took the
  // price track and the two painted over each other. So the buy side takes a line
  // of its own under the price — and on that line it stays one row, the bar giving
  // width and the button keeping its own, instead of wrapping or ballooning.
  const at = css.indexOf('@media (min-width: 721px) and (max-width: 1020px) {');
  assert.notEqual(at, -1, 'the narrow-desktop band rule must exist');
  const block = css.slice(at, css.indexOf('\n}', at));
  // Price and links on the first line, the buy side alone on the second, chips last.
  assert.match(
    block,
    /html:root \.desk-band \{[^}]*grid-template-columns:\s*minmax\(0, auto\) minmax\(0, 1fr\)[^}]*grid-template-areas:\s*"price head"\s*"actions actions"\s*"facets facets"/,
  );
  // Price and the marketplace links read as one line: a shared baseline, tight rows.
  assert.match(block, /html:root \.desk-band \{[^}]*align-items:\s*baseline/);
  assert.match(block, /html:root \.desk-band \{[^}]*gap:\s*0\.35rem 0\.6rem/);
  // Neither track may push out of the band.
  assert.match(block, /\.desk-band \.band-actions \{[^}]*max-width:\s*100%/);
  assert.match(block, /\.desk-band \.band-actions \{[^}]*justify-content:\s*flex-start/);
  // One row at every width in the range: the bar folds to its 10rem basis (it may
  // shrink further), so nothing is left to break and no full-width pill appear.
  assert.match(block, /\.desk-band \.band-actions \{[^}]*flex-wrap:\s*nowrap/);
  assert.doesNotMatch(block, /\.desk-band \.band-actions \{[^}]*flex-wrap:\s*wrap/);
  assert.match(block, /\.desk-band \.band-actions \.offer-wrap \{[^}]*flex:\s*1 1 10rem/);
  assert.match(block, /\.desk-band \.band-actions \.offer-wrap \{[^}]*min-width:\s*0/);
  assert.match(block, /\.desk-band \.band-actions \.offer-wrap \{[^}]*max-width:\s*17rem/);
  assert.doesNotMatch(block, /\.desk-band \.band-actions \.offer-wrap \{[^}]*flex:\s*none/);
  // The cart button is content-sized: `flex: 1 1 auto` handed it the whole line.
  assert.match(block, /\.desk-band \.band-actions \.buy-btn \{[^}]*flex:\s*0 0 auto/);
  assert.doesNotMatch(block, /\.desk-band \.band-actions \.buy-btn \{[^}]*flex:\s*1 1 auto/);
  assert.match(block, /\.desk-band \.band-actions \.buy-btn \{[^}]*width:\s*auto/);
  assert.match(block, /\.desk-band \.band-actions \.buy-btn \{[^}]*min-width:\s*7\.75rem/);
  // The chips are two short rows, not a header taller than the card beside it.
  assert.match(block, /\.desk-band \.deal-facets \{\s*gap:\s*0\.28rem 0\.45rem;\s*\}/);
  assert.match(block, /\.desk-band \.deal-chip \{\s*padding:\s*0\.2rem 0\.36rem;\s*\}/);
  assert.match(block, /\.desk-band \.deal-chip \.deal-flag \{\s*width:\s*16px;\s*height:\s*16px;\s*\}/);
  assert.match(
    block,
    /\.desk-band \.deal-facet-row\[aria-label="Condition"\] \{[^}]*grid-template-columns:\s*repeat\(5,\s*minmax\(0,\s*2\.25rem\)\)/,
  );
  // The finish chips follow the smaller flag instead of holding the row at the old height.
  assert.match(
    block,
    /\.desk-band \.deal-facet-row\[aria-label="Finish"\] \.deal-chip \{[^}]*min-height:\s*calc\(16px \+ 0\.4rem \+ 4px\)/,
  );
  // Same selectors as the rules it overrides, so it has to come after both of them.
  assert.ok(
    at > css.indexOf('@media (min-width: 721px) and (max-width: 1279px) {'),
    'the 1020 rule must follow the 1279 rule so it wins between 721 and 1020',
  );
  assert.ok(
    at > css.indexOf('.desk-band .band-actions {\n    grid-area: actions;'),
    'the 1020 rule must follow the desktop band rule so the buy side can fold',
  );
  // The phone stack keeps its own column layout for the buy side, untouched here.
  const phone = css.indexOf('@media (max-width: 720px) {\n  .card-desk {\n    grid-template-columns: 1fr;');
  assert.match(
    css.slice(phone, css.indexOf('\n}', phone)),
    /\.desk-band \.band-actions \{\s*flex: none;\s*flex-direction: column;/,
  );
});

test('721–1000px the art column follows the viewport and the graph sits back beside it', () => {
  // Stacked under 1000px the desk kept paying the wide art column: ~480px of card
  // beside a band that had ~470px left, which pushed the sold graph off the first
  // screen. The track is fluid here instead, so at 850px the column is ~230px wide
  // (~320px of scan) and the band gains ~80px.
  const at = css.indexOf('@media (min-width: 721px) and (max-width: 1000px) {');
  assert.notEqual(at, -1, 'the medium desk must size its art column dynamically');
  const block = css.slice(at, css.indexOf('\n}', at));
  assert.match(
    block,
    /\.card-desk \{\s*grid-template-columns:\s*clamp\(190px, 27vw, 240px\) minmax\(0, 1fr\) minmax\(0, 1fr\);/,
  );
  // A band that buys on one row is ~200px against a ~390px column, so the stacked map
  // left ~180px of empty tile beside the lower half of the scan and put the chart
  // below the fold again. The graph returns beside the art, and the art spans ONLY
  // band + graph: a half-desk listing cell still cuts the price out of a Shop row.
  assert.match(
    block,
    /grid-template-areas:\s*"art band band"\s*"art graph graph"\s*"cheap cheap cheap"\s*"offers offers offers"\s*"form form form";/,
  );
  assert.doesNotMatch(block, /"art (cheap|offers|form)/, 'the column must stop above the cells');
  // The graph row is the elastic one, exactly as above 1001px: it absorbs whatever
  // the column has left, down to a floor that still draws a readable plot.
  assert.match(block, /grid-template-rows:\s*auto minmax\(11\.5rem, 1fr\) auto auto auto;/);
  // The plot floor drops with the row, so it fills it instead of bursting past it:
  // the 12rem floor belongs to the wide desk, where the form sizes the row.
  assert.match(block, /\.desk-graph \.sold-graph \{\s*min-height: 11\.5rem;/);
  assert.match(css.match(/\.desk-graph \.sold-graph \{([^}]*)\}/)[1], /min-height: 12rem/);
  // It refines both the stacked areas and the 1100px cap, so it must sit after them…
  assert.ok(at > css.indexOf('@media (max-width: 1000px) {'));
  assert.ok(at > css.indexOf('@media (max-width: 1100px) {'));
  // …and the phone restack must still come last so 1fr wins below 720.
  assert.ok(
    at < css.indexOf('@media (max-width: 720px) {\n  .card-desk {\n    grid-template-columns: 1fr;'),
    'the phone restack must follow the medium track',
  );
  // The wide desk and the phone keep the tracks the other tests pin.
  assert.match(css.match(/\n\.card-desk \{([^}]*)\}/)[1], /grid-template-columns:\s*300px/);
  // The shortcuts only grow into a spanning column, so a medium desk keeps them at
  // their normal size: the height-driven clamp lives inside a wide-desk block.
  const tall = css.indexOf('--shortcut-size: min(clamp(2.5rem, 62cqh, 4.6rem)');
  const enclosing = css.slice(0, tall).match(/^@media [^\n]*\{$/gm);
  assert.equal(
    enclosing[enclosing.length - 1],
    '@media (min-width: 1001px) {',
    'the scaling shortcuts must stay a wide-desk rule',
  );
});

test('1021–1279px the price keeps its own width and the buy side folds instead', () => {
  // The 721–1279 line stays "price actions"; what must not stay is a price track
  // that shrinks below its own words (a 61px track for a 140px price at 1021px,
  // painting the digits over the offer bar).
  const at = css.indexOf('@media (min-width: 1021px) and (max-width: 1279px) {');
  assert.notEqual(at, -1, 'the 1021–1279 rule must exist');
  const block = css.slice(at, css.indexOf('\n}', at));
  // Price hugs its content, the buy side takes what is left and wraps inside it.
  assert.match(block, /html:root \.desk-band \{\s*grid-template-columns:\s*auto minmax\(0, 1fr\);\s*\}/);
  assert.match(block, /\.desk-band \.band-actions \{[^}]*flex-wrap:\s*wrap/);
  assert.match(block, /\.desk-band \.band-actions \{[^}]*min-width: 0/);
  assert.match(block, /\.desk-band \.band-actions \.offer-wrap \{ width: min\(17rem, 100%\); \}/);
  // It refines the shared line, so it must not restack the areas, and the wide
  // desk above it keeps the one-line band.
  assert.doesNotMatch(block, /grid-template-areas/);
  assert.ok(at > css.indexOf('@media (min-width: 721px) and (max-width: 1279px) {'));
  assert.ok(at > css.indexOf('.desk-band .band-actions {\n    grid-area: actions;'));
});

test('a version shortcut can never scale past the icon cap the clamp gives it', () => {
  // The shortcuts size from container query units, which resolve against a
  // container that may not have a height yet (or an empty --set-count, which
  // invalidates the whole min() and leaves the icon box auto-sized).
  // The row clips whatever the container query hands it. The symbol cap below is
  // what actually stops a runaway scan; the clip is the backstop.
  assert.match(css, /\.hero-art-col \.version-links \{[^}]*overflow:\s*hidden/);
  const sym = css.match(/\.hero-art-col \.set-shortcut-sym \{([^}]*)\}/);
  assert.ok(sym, 'the desk symbol has a bounding rule of its own');
  assert.match(sym[1], /max-width:\s*4\.6rem/);
  assert.match(sym[1], /max-height:\s*4\.6rem/);
  // The cap is the one the desktop clamp already uses, so a bounded symbol is
  // still the size the row was designed for.
  assert.match(css, /--shortcut-size: min\(clamp\(2\.5rem, 62cqh, 4\.6rem\)/);
});
