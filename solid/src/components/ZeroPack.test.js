import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');
const pack = read('./ZeroPack.jsx');
const page = read('../pages/CardTraderZero.jsx');
const list = read('./zero/ZeroList.jsx');
const picking = read('./zero/PickingMode.jsx');
const dialogs = read('./zero/ZeroDialogs.jsx');
const bits = read('./zero/zero-bits.jsx');
const css = read('../../../market/src/zero-pack.css');

const tile = read('./zero/ZeroTile.jsx');
const sortBar = read('./zero/ZeroSortBar.jsx');
const nav = read('./StockNav.jsx');

test('images views keep two rows, To pick then Picked, keyed by lineKey', () => {
  assert.match(pack, /title="To pick"/);
  assert.match(pack, /title="Picked"/);
  assert.match(tile, /draggable="false"/);
  assert.match(pack, /setPicked\(line, action\.to === 'picked' \? lineQuantity\(line\) : 0\)/);
  assert.match(tile, /lineKey: lineKeyOf\(item\(\)\)/);
  assert.match(pack, /'Nothing left to pick\.'/);
  assert.match(pack, /groupLinesByGame/);
  assert.match(pack, /groupsFor\(lines\(\), groupMode\(\)\)/);
});

test('the PT tile: name, # cn - set, price, bin, Picked x/y, rarity, flag, condition, location, comment, Pick, Report issue', () => {
  assert.match(tile, /lineSetText\(item\(\)\)/);
  assert.match(tile, /Bin \{item\(\)\.powerTools\.bin\}/);
  assert.match(tile, /Picked: \{pick\(\)\.picked\}\/\{quantity\(\)\}/);
  assert.match(tile, /rarityBadge\(item\(\)\.rarity\)/);
  assert.match(tile, /listingLanguageFlag\(item\(\)\.language\)/);
  assert.match(tile, /conditionChipSrc\(item\(\)\.condition\)/);
  assert.match(tile, /<PinIcon \/>/);
  assert.match(tile, /locationTakeText\(item\(\)\)/);
  assert.match(tile, /<CommentIcon text=\{comment\(\)\} \/>/);
  assert.match(tile, /'zero-pick-main'/);
  assert.match(tile, />Report issue</);
  assert.match(tile, /Picked from another box…/);
  assert.match(tile, /'is-horizontal': Boolean\(props\.horizontal\)/);
  assert.match(bits, /\{quantity\(\)\} of \{props\.item\.itemQuantity\}/);
  assert.match(bits, /also in: \{alsoInLabels\(props\.item\)\.join\(', '\)\}/);
});

test('a pick moves inventory: sent once, disabled in flight, never replayed offline', () => {
  assert.match(pack, /pickActionBody\(untrack\(order\), line, action, listingId\)/);
  assert.match(pack, /if \(pickFlight\.has\(key\)\) return; \/\/ a double click never sends twice/);
  assert.match(pack, /disabled|isBusy/);
  assert.match(tile, /disabled=\{props\.busy\}/);
  assert.match(list, /disabled=\{busy\(\)\}/);
  assert.match(pack, /inventoryNote\(\{ inventory, action, listingId: body\.listingId \}, lineCopies\(line\)\)/);
  assert.match(pack, /dropUnsentPicks/);
  assert.match(pack, /pickSaveBody\(untrack\(orderId\), lineKey, entry, \['issue'\]\)/);
  assert.match(pack, /if \(props\.preview \|\| inFlight\.has\(lineKey\)\) return false;/);
  assert.match(pack, /window\.addEventListener\('online', flushDirty\)/);
  assert.match(pack, /if \(retryableSaveError\(err\)\) return false;/);
  assert.match(pack, /Not saved: /);
  // An issue never calls pick.
  assert.match(pack, /onClearIssue: \(line\) => setIssue\(line, null\)/);
  assert.match(page, /preview=\{props\.preview\}/);
});

test('four views remembered in pokoin.ctZero.view; single image is the inline picking card', () => {
  assert.match(page, /<For each=\{ZERO_VIEWS\}>/);
  assert.match(page, /normalizeView\(window\.localStorage\.getItem\(VIEW_KEY\)\)/);
  assert.match(pack, /view\(\) === 'images-vertical'/);
  assert.match(pack, /view\(\) === 'images-horizontal'/);
  assert.match(pack, /view\(\) === 'list'/);
  assert.match(pack, /view\(\) === 'single'/);
  assert.match(pack, /<PickingMode\s+inline/);
  assert.match(picking, /props\.inline \? 'Single image' : 'Picking'/);
  assert.match(picking, /window\.removeEventListener\('keydown', onKey\)/);
  assert.match(picking, /event\.key === 'Backspace'/);
});

test('header: Switch list, Reload picking list, Export; search, print, PT order', () => {
  assert.match(page, />\s*Switch list\s*</);
  assert.match(page, /'Reload picking list'/);
  assert.match(page, />Export</);
  assert.match(page, /downloadCsv\(/);
  assert.match(page, /<PendingList items=\{pendingItems\(\)\}/);
  assert.match(pack, /Sort by PT order/);
  assert.match(pack, /disabled=\{!ptComparable\(\)\}/);
  assert.match(pack, /title=\{ptSortTitle\(\)\}/);
  assert.match(pack, /const ptComparable = \(\) => order\(\)\.ptPicking\?\.comparable === true;/);
  assert.match(pack, /in a different place than in Power Tools/);
  assert.match(pack, /Your picking order matches the Power Tools order/);
  assert.match(pack, /Ct Zero closed/);
  assert.match(pack, /step\(event\.shiftKey \? -1 : 1\)/);
  assert.match(pack, /window\.print\(\)/);
  assert.match(list, /zero-print-box/);
  assert.match(css, /@media print/);
  assert.match(css, /break-inside: avoid/);
});

test('sort bar: 4 levels, Apply sort, Reset, duplicate message, CardTrader hint, Smart locations', () => {
  assert.match(sortBar, /chooseSortField\(draft\(\), level, value\)/);
  assert.match(sortBar, /disabled=\{!sortLevelEnabled\(draft\(\), level\) \|\| props\.busy\}/);
  assert.match(sortBar, /'Apply sort'/);
  assert.match(sortBar, />Reset</);
  assert.match(sortBar, /Click Apply sort to update the list on CardTrader too/);
  assert.match(sortBar, /Smart locations/);
  assert.match(sortBar, /role="switch"/);
  assert.match(pack, /sortZeroLines\(order\(\)\.items, sortFields\(\)\)/);
});

test('Apply sort: local, save on Pokoin, PT dry run then confirmed write with expectCount, restore', () => {
  assert.match(page, /setSortFields\(checked\.fields\); \/\/ instant/);
  assert.match(page, /saveCardTraderZeroSort\(token, \{ fields: checked\.fields, smartLocations: smartLocations\(\) \}\)/);
  assert.match(page, /dryRun: true/);
  assert.match(page, /expectCount: target\.count/);
  assert.match(dialogs, /Send this order \(\{props\.count\} cards\) to CardTrader through Power Tools\?/);
  assert.match(page, /'CardTrader order updated'/);
  assert.match(page, /'Power Tools kept a different order'/);
  assert.match(page, /Restore previous order/);
  assert.match(page, /sequence: restore\.before/);
  assert.match(page, /Your Power Tools session expired\. Reconnect Power Tools\./);
  assert.match(page, /href="#zero-powertools"/);
  assert.match(page, /'Saved on Pokoin\. No Power Tools picking list for this shipment\.'/);
  for (const code of ['powertools_cardtrader_not_connected', 'pt_picking_list_missing', 'pt_sort_throttled']) {
    assert.match(page, new RegExp(code));
  }
  assert.match(page, /saveCardTraderZeroSort\(token, \{ fields: sortFields\(\), smartLocations: on \}\)/);
});

test('box choice does not depend on smart locations: interactive, not done, another box exists; choosing one is the swap pick', () => {
  // The chooser's options come from pickChoices, enabled only for an interactive
  // line that is not done; no smart-locations term reaches the tile.
  const chooser = tile.match(/const chooser = [^\n]*/)?.[0] || '';
  const choose = tile.match(/const choose = [^\n]*/)?.[0] || '';
  assert.match(choose, /const choose = \(\) => chooser\(\)\.offers\.length > 0;/);
  assert.match(chooser, /pickChoices\(item\(\), \{ enabled: interactive\(\) && !done\(\) \}\)/);
  assert.doesNotMatch(choose, /smartLocations/);
  assert.doesNotMatch(chooser, /smartLocations/);
  assert.match(tile, /props\.onPick\(item\(\), copy\.listingId\)/);
  assert.match(list, /props\.onPick\(line\(\), copy\.listingId\)/);
  assert.match(dialogs, /props\.onChoose\(copy\.listingId\)/);
});

test('dialogs are labelled modals: issue, swap, PT confirmation', () => {
  assert.match(dialogs, /role="dialog" aria-modal="true" aria-labelledby=\{props\.titleId\}/);
  assert.match(dialogs, /What issue would you like to report\?/);
  assert.match(dialogs, /maxlength=\{ISSUE_NOTE_MAX\}/);
  assert.match(dialogs, /<LocationText item=\{props\.line\} \/>/);
  assert.match(dialogs, /export function SwapDialog/);
  assert.match(dialogs, /export function PtSortDialog/);
});

test('the page explains the game-first picking order and shows the refresh time', () => {
  assert.match(page, /Magic, Pokémon, Yu-Gi-Oh!, Riftbound, then the other games/);
  assert.match(page, /Refreshed at \{refreshedAt\(\)\}/);
  assert.match(page, /<ShipmentPanel/);
  assert.match(page, /onSession=\{\(\) => load\(\{ refresh: true \}\)\}/);
});

test('Power Tools locations are tagged', () => {
  assert.match(bits, /title="Location from Power Tools"/);
  assert.match(bits, /lineLocationFromPt\(props\.item\)/);
  assert.match(tile, /lineLocationFromPt\(item\(\)\) \? 'Location from Power Tools'/);
  assert.match(list, /<LocationText item=\{line\(\)\} \/>/);
  assert.match(picking, /lineLocationFromPt\(line\(\)\)/);
});

test('MyPokoin nav has Picked next to Collection', () => {
  assert.match(nav, /label: 'Collection'[^\n]*\n\s*\{ to: '\/mypokoin\/picked', label: 'Picked'/);
});

test('a big pack loads fast: lazy dialogs, print list only while printing, two-phase load', () => {
  assert.match(pack, /lazy\(\(\) => import\('\.\/zero\/PickingMode\.jsx'\)\)/);
  assert.match(pack, /lazy\(\(\) => import\('\.\/zero\/ZeroDialogs\.jsx'\)/);
  assert.doesNotMatch(pack, /^import PickingMode/m);
  assert.match(pack, /<Show when=\{printing\(\)\}><ZeroList \{\.\.\.rowProps\} groups=\{allGroups\(\)\} printOnly \/><\/Show>/);
  assert.match(pack, /addEventListener\('beforeprint', startPrint\)/);
  assert.match(page, /fetchCardTraderZero\(token, \{ powerTools: false, refresh \}\)/);
  assert.match(page, /if \(inflight\) return inflight;/);
  assert.match(page, /readLastPack\(storage\(\), authUid\(\)\)/);
  assert.match(page, /load\(\{ refresh: true \}\)/);
});

test('reverse holo is a glowing capital R mark, not a Reverse text pill, on tiles and facet badges', () => {
  assert.doesNotMatch(bits, /ReverseSparkles/);
  assert.match(bits, /<span class="zero-reverse" title="Reverse holo" aria-label="Reverse holo" role="img">\s*<span class="zero-reverse-r" aria-hidden="true">R<\/span>\s*<\/span>/);
  assert.match(bits, /<Show when=\{lineIsReverse\(props\.item\)\}><ReverseMark \/><\/Show>/);
  assert.match(bits, /<For each=\{lineTextFacets\(props\.item\)\}>/);
  assert.doesNotMatch(bits, /lineFacets\(/);
  assert.match(tile, /<Show when=\{lineIsReverse\(item\(\)\)\}><ReverseMark \/><\/Show>/);
  assert.match(tile, /lineTextFacets\(\{ \.\.\.line, condition: '', language: '' \}\)/);
  assert.doesNotMatch(tile, /lineFacets\(/);
  assert.match(css, /\.zero-reverse \{[^}]*animation: zero-reverse-glow/);
  assert.match(css, /\.zero-reverse-r \{[^}]*text-shadow:/);
  assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{\s*\.zero-reverse \{ animation: none; \}/);
  assert.match(css, /\.zero-reverse-r \{ color: #000 !important; font-size: 9pt; text-shadow: none !important; \}/);
});
test('foil is a rainbow mark, not a Foil text pill, on tiles and facet badges', () => {
  assert.match(bits, /<span class="zero-foil" title=\{label\(\)\} aria-label=\{label\(\)\} role="img">\s*<span class="zero-foil-text" aria-hidden="true">\{label\(\)\}<\/span>\s*<\/span>/);
  assert.match(bits, /<Show when=\{lineIsFoil\(props\.item\)\}><FoilMark item=\{props\.item\} \/><\/Show>/);
  assert.match(tile, /<Show when=\{lineIsFoil\(item\(\)\)\}><FoilMark item=\{item\(\)\} \/><\/Show>/);
  assert.match(css, /\.zero-foil \{[^}]*animation: zero-foil-shimmer/);
  assert.match(css, /\.zero-foil-text \{[^}]*font-weight: 800/);
  assert.match(css, /\.zero-foil-text \{ color: #000 !important; font-size: 9pt; \}/);
  assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{\s*\.zero-foil \{ animation: none; \}/);
});

test('the chooser shows in every interactive view and never gates on smart locations', () => {
  assert.doesNotMatch(tile, /smartLocations/);
  assert.doesNotMatch(list, /smartLocations/);
  assert.doesNotMatch(picking, /smartLocations/);
  // Images (both layouts) and the list ask the one chooser for the other
  // copies; the own box the Pick button already is never repeats in the group.
  assert.match(tile, /pickChoices\(item\(\), \{ enabled: interactive\(\) && !done\(\) \}\)/);
  assert.match(tile, /<For each=\{chooser\(\)\.choices\}>/);
  assert.doesNotMatch(tile, /lineChoices/);
  assert.match(list, /const chooser = \(\) => pickChoices\(line\(\), \{ enabled: true \}\);/);
  assert.match(list, /!props\.printOnly && !props\.readOnly && !done\(\) && chooser\(\)\.choices\.length/);
  // Single image: the same buttons, wired to the same pick-from-a-box call.
  assert.match(picking, /const chooser = \(\) => pickChoices\(line\(\), \{ enabled: true \}\);/);
  assert.match(picking, /props\.onPick\(line\(\), copy\.listingId\)/);
  assert.match(pack, /<PickingMode\s+inline[\s\S]*?onPick=\{onPick\}/);
});

test('the suggested Pick stays one tap next to the chooser; the swap link stays too', () => {
  assert.match(tile, /: props\.onPick\(item\(\)\)\)/);
  assert.match(tile, /'zero-pick-main'/);
  assert.doesNotMatch(tile, /<Show when=\{!choose\(\)\}>\s*<button\s+class=\{\['btn', 'zero-pick-main'/);
  assert.match(tile, /Picked from another box…/);
  assert.match(tile, /!done\(\) && choose\(\)\}/);
  assert.match(list, /Other box…/);
  assert.match(pack, /onChoose=\{\(listingId\) => \{ setSwapKey\(''\); onPick\(line\(\), listingId\); \}\}/);
});

test('another box shows its available count; the own box Pick button does not', () => {
  assert.match(tile, /\{choice\.quantityAvailable\} available|\(\{[a-z().]*quantityAvailable[a-z().]*\} available\)/);
  assert.doesNotMatch(tile, /item\(\)\.quantityAvailable/);
  assert.match(list, /available\)/);
  assert.match(picking, /available\)/);
  assert.match(dialogs, /available/);
});

test('a copy that cannot cover the line is never a pick action, and a taken default disables Pick too', () => {
  // Only an eligible copy is a button; a taken or short one reads struck through
  // beside it, so no button of the group can be clicked for nothing.
  assert.match(tile, /<Show\s+when=\{copy\.eligible\}/);
  assert.match(tile, /disabled=\{props\.busy\} onClick=\{\(\) => props\.onPick\(item\(\), copy\.listingId\)\}/);
  assert.match(tile, /class="zero-box-off is-out"/);
  assert.match(tile, /· taken/);
  assert.match(tile, /· too few/);
  assert.match(tile, /const ownTaken = \(\) => Boolean\(item\(\)\.ownTaken\);/);
  assert.match(tile, /disabled=\{props\.busy \|\| \(ownTaken\(\) && !done\(\)\)\}/);
  assert.match(list, /copy\.eligible/);
  assert.match(list, /ownTaken/);
  assert.match(picking, /copy\.eligible/);
  assert.match(picking, /ownTaken/);
  assert.match(dialogs, /disabled=\{props\.busy \|\| !copy\.eligible\}/);
  assert.match(pack, /copy_already_picked: /);
  assert.match(pack, /That box's copy was already picked for another line; choose another box/);
  assert.match(pack, /pick_changed: /);
  assert.match(pack, /That pick changed meanwhile; reload and try again\./);
});

test('read-only tiles and single boxes have no chooser', () => {
  assert.match(tile, /const interactive = \(\) => Boolean\(props\.onPick\);/);
  // A read-only or already picked line enables nothing, and a line the list
  // named no other box for has no options at all (pickChoices, tested in
  // market/src/zero-pick.test.js).
  assert.match(tile, /const chooser = \(\) => pickChoices\(item\(\), \{ enabled: interactive\(\) && !done\(\) \}\);/);
  assert.match(tile, /const choose = \(\) => chooser\(\)\.offers\.length > 0;/);
  assert.match(pack, /return <ZeroTile item=\{props\.item\} horizontal=\{props\.horizontal\} \/>;/);
  assert.match(list, /readOnly/);
});

test('picked from another box is named on tiles, list rows and the single image, at once and after reload', () => {
  assert.match(pack, /pickedFromText\(line, boxes\(\)\[lineKeyOf\(line\)\] \|\| null\)/);
  assert.match(pack, /pickedFromOf/);
  assert.match(tile, /props\.pickedFrom/);
  assert.match(list, /props\.pickedFromOf/);
  assert.match(picking, /props\.pickedFromOf/);
});

test('undo reverses the copies physically picked (stored picks), also after a reload', () => {
  assert.match(pack, /undoListingIds\(line, /);
  assert.match(pack, /pickActionBody\(untrack\(order\), line, 'undo', id\)/);
});

test('a taken box is refused before sending, whatever started the pick (button, drag, keyboard)', () => {
  const run = pack.slice(pack.indexOf('async function runPick('), pack.indexOf('const onPick = '));
  assert.match(run, /if \(action === 'pick' && pickTaken\(line, listingId\)\) \{\s*setError\(key, `Not saved: \$\{pickRefusalMessage\(line\)\}`\);\s*return;\s*\}/);
  assert.ok(run.indexOf('pickTaken(line, listingId)') < run.indexOf('saveCardTraderZeroPick('), 'guard before the request');
  // "choose another box" is said only while a box is offered; otherwise the
  // refusal repeats why there is none.
  const refusal = pack.slice(pack.indexOf('function pickRefusalMessage('), pack.indexOf('function DropRow('));
  assert.match(refusal, /if \(chooser\.offers\.length\) return PICK_ERRORS\.copy_already_picked;/);
  assert.match(refusal, /return chooser\.notice \|\| PICK_ERRORS\.copy_already_picked;/);
  // Drag and the single image go through setPicked -> onPick -> runPick.
  assert.match(pack, /const setPicked = \(line, picked\) => \{\s*if \(picked > 0 && !isDone\(line\)\) onPick\(line\);/);
  assert.match(pack, /if \(line\) setPicked\(line, action\.to === 'picked' \? lineQuantity\(line\) : 0\);/);
});

test('after a pick, an undo, a taken refusal or a partial undo the server list is read again', () => {
  const run = pack.slice(pack.indexOf('async function runPick('), pack.indexOf('const onPick = '));
  assert.match(run, /confirm\(data\?\.inventory[^\n]*\n(\s*\/\/[^\n]*\n)?\s*props\.onChanged\?\.\(\);/);
  assert.match(run, /if \(PICK_STALE_CODES\.has\(err\?\.body\?\.code\) \|\| sent > 0\) props\.onChanged\?\.\(\);/);
  // A shortage the list did not know about is stale data too: same reload, so the
  // taken flags and the copy counts the chooser reads are the server's again.
  for (const code of ['copy_already_picked', 'insufficient_quantity', 'line_already_picked']) {
    assert.match(pack, new RegExp(`PICK_STALE_CODES = new Set\\(\\[([^\\]]*?'${code}')`));
  }
  assert.match(pack, /const refusal = err\?\.body\?\.code === 'copy_already_picked' \? pickRefusalMessage\(line\) : pickErrorMessage\(err\);/);
  assert.match(page, /onChanged=\{refreshLines\}/);
  const refresh = page.slice(page.indexOf('function refreshLines('), page.indexOf('createEffect(signedIn'));
  assert.match(refresh, /if \(props\.preview\) return null;/);
  assert.match(refresh, /fetchCardTraderZero\(token, overlay \? \{\} : \{ powerTools: false \}\)/);
  assert.doesNotMatch(refresh, /refresh: true/);
  assert.match(refresh, /while \(again\)/);
});

test('"picked from" is gone as soon as the line is no longer picked', () => {
  assert.match(pack, /pickedFromOf: \(line\) => \(pickOf\(line\)\.picked > 0 \? pickedFromText\(line, boxes\(\)\[lineKeyOf\(line\)\] \|\| null\) : ''\)/);
});

test('a failed picked-boxes read is said on the page, and the server stays the guard', () => {
  assert.match(page, /<Show when=\{data\(\)\?\.picksUnavailable === true\}>/);
  assert.match(page, /Picked boxes could not be read, so boxes other lines took are not marked taken\. A pick from one is still refused when you save it\./);
  // A failed listing read says so too: the taken flags and the picked-box
  // location are then absent, never invented.
  assert.match(page, /<Show when=\{data\(\)\?\.listingsUnavailable === true\}>/);
  assert.match(page, /Your inventory could not be read, so no box is marked taken and a picked box shows no location\./);
});

test('REGRESSION: a blocked line says no other copy is available instead of naming a box to choose', () => {
  // The screenshot: "Pick · taken", 0/1 and "choose another box" while no other
  // copy of the card exists. Every view now reads the chooser's `blocked` and
  // says what is in the way (market/src/zero-pick.test.js proves the rule).
  for (const [name, source] of [['tile', tile], ['list', list], ['single image', picking]]) {
    assert.match(source, /zero-no-other/, `${name} says the line has no other copy`);
    assert.match(source, /\{chooser\(\)\.notice\}/, `${name} reads it from the chooser`);
    assert.match(source, /Mark unavailable/, `${name} offers the missing report`);
    assert.match(source, /props\.onUnavailable/, `${name} wires it to the issue save`);
  }
  assert.match(tile, /const blocked = \(\) => chooser\(\)\.blocked;/);
  assert.match(tile, /\{blocked\(\) \? ' · no copy left' : ' · taken'\}/);
  assert.match(tile, /title=\{mainTitle\(\)\}/);
  assert.match(tile, /chooser\(\)\.notice \|\| 'That box has no copy left for this line\.'/);
  // An alternate action exists only for a copy that can cover the whole line.
  assert.match(tile, /!done\(\) && choose\(\)/, 'the swap link needs an eligible copy');
  assert.match(list, /!done\(\) && chooser\(\)\.offers\.length/);
  assert.match(picking, /const blocked = \(\) => pickLine\(\) && chooser\(\)\.blocked;/);
  assert.match(picking, /setIndex\(\(current \+ 1\) % props\.lines\.length\)/, 'guided mode walks past a blocked line');
  assert.doesNotMatch(picking.slice(picking.indexOf('if (blocked()) {'), picking.indexOf('if (entry.ownTaken')), /onSetPicked/, 'and credits no pick while doing it');
  assert.match(picking, /blocked\(\) \? 'Skip, next' : 'Picked, next'/);
  assert.match(picking, /disabled=\{!line\(\) \|\| props\.isBusy\?\.\(line\(\)\)\}/, 'the blocked line never disables the way forward');
  // The report itself: the existing `missing` issue through the existing issue
  // save, never a pick call.
  assert.match(pack, /UNAVAILABLE_ISSUE,/);
  const markStart = pack.indexOf('const markUnavailable =');
  const mark = pack.slice(markStart, pack.indexOf('};', markStart) + 2);
  assert.match(mark, /setIssue\(line, \{ \.\.\.UNAVAILABLE_ISSUE \}\)/);
  assert.doesNotMatch(mark, /runPick|onPick|pickActionBody/, 'marking unavailable cannot move inventory');
  assert.match(pack, /onUnavailable: markUnavailable,/);
  assert.match(pack, /onUnavailable=\{props\.onUnavailable\}/);
  assert.match(pack, /onUnavailable=\{markUnavailable\}/);
  // Edit and clear stay available wherever the mark was made.
  assert.match(tile, /Edit issue/);
  assert.match(tile, /Clear issue/);
  assert.match(list, /Edit issue/);
  assert.match(list, /Clear issue/);
  assert.match(picking, />Edit<\/button>/);
  assert.match(picking, />Clear<\/button>/);
  // The swap dialog is opened with the offers only, and says so when there are none.
  assert.match(pack, /copies=\{chooser\(\)\.offers\}/);
  assert.match(pack, /notice=\{chooser\(\)\.notice\}/);
  assert.match(dialogs, /when=\{props\.copies\.length\}/);
  assert.match(dialogs, /\{props\.notice \|\| 'No other copy of this card is available for this line\.'\}/);
  for (const rule of [
    /\.zero-no-other \{[^}]*#f0b86e/,
    /\.zero-box-off \{[^}]*line-through/,
    /\.btn\.zero-unavailable/,
  ]) {
    assert.match(css, new RegExp(rule), rule);
  }
});
