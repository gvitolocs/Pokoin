import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const form = readFileSync(new URL('./ListingForm.jsx', import.meta.url), 'utf8');

/** Source between two unique markers (end exclusive). */
function between(source, startMarker, endMarker, from = 0) {
  const start = source.indexOf(startMarker, from);
  assert.ok(start >= 0, `${startMarker} exists`);
  const end = source.indexOf(endMarker, start);
  assert.ok(end > start, `${endMarker} exists after ${startMarker}`);
  return source.slice(start, end);
}

/** The collapsed strip's action span, up to "List yours": the Sell now half of it. */
function stripActions() {
  const actions = form.slice(form.indexOf('<span class="sell-strip-actions">'));
  assert.ok(actions.length > 20, 'the strip actions exist');
  return actions.slice(0, actions.indexOf('List yours'));
}

test('the form never lists in a hidden PKN state after a reset', () => {
  assert.match(form, /const listIn = untrack\(currencyManual \? currency : sellerCurrency\);/);
  assert.match(form, /LIST_CURRENCIES\.filter\(\(code\) => code !== 'PKN'\)/);
});

test('the form sells in the languages of the game the card belongs to', () => {
  assert.match(form, /const gameId = currentGame\(\)\.id;/);
  assert.match(form, /return deskLanguageChips\(\{\n\s*game: gameId,/);
  assert.match(form, /listLangs\(\), \{\n\s*game: gameId,\n\s*nationality: card\(\)\.nationality,/);
});

// CARD-07 in the sell form: the trailing number of a box name is never read as a
// stack unless the seller says so. The rule is unit-tested in
// market/src/box-name.test.js; these asserts pin that the form asks, waits, and
// writes the chosen reading through the same location read the save already used.

test('a box the seller picks is theirs, and the ask comes after the pick', () => {
  assert.match(form, /function chooseBox\(name\) \{\n\s*boxTouched = true;\n\s*setBoxSlot\(NO_BOX_SLOT\);\n\s*setBox\(name\);\n\s*askBoxName\(name\);/);
  assert.match(form, /if \(!shouldAskBoxName\(\{ name, boxes: stockBoxes\(\), answered: readBoxNameChoices\(\) \}\)\) return false;/);
  assert.equal(form.match(/onChange=\{\(event\) => chooseBox\(event\.currentTarget\.value\)\}/g).length, 2, 'both box selects answer through chooseBox');
  assert.doesNotMatch(form, /onChange=\{\(event\) => setBox\(event\.currentTarget\.value\)\}/, 'no select writes the box behind the question');
});

test('as typed keeps the name, and only the chosen split writes box·stack', () => {
  assert.match(form, /if \(choice !== 'stack'\) \{\n\s*setBoxSlot\(NO_BOX_SLOT\);\n\s*return;\n\s*\}/);
  assert.match(form, /rememberBoxNameChoice\(reading\.raw, choice\);/);
  assert.match(form, /setBoxSlot\(\{ box: reading\.asStack\.box, suffix: `·\$\{reading\.asStack\.stack\}` \}\);/);
  assert.match(form, /setBox\(reading\.asStack\.box\);/, 'the split moves the box to the head of the name');
  // The slot only ever decorates the box it was written for.
  assert.match(form, /if \(slot\.suffix && slot\.box\.toLowerCase\(\) === current\.toLowerCase\(\)\) return `\$\{current\}\$\{slot\.suffix\}`;/);
  assert.match(form, /return sameBox \? keptLocation\(\) : nextBoxLocation\(stockBoxes\(\), current\);/, 'untouched, the location is what it was before');
  // Both writes read the location through the one signal the question can move.
  assert.equal(form.match(/location: locationValue\(\)/g).length, 2);
});

test('the save waits while the question is open', () => {
  assert.match(form, /disabled=\{saving\(\) \|\| Boolean\(boxAsk\(\)\) \|\| \(!props\.preview && !ready\(\)\)\}/);
  assert.match(form, /disabled=\{saving\(\) \|\| Boolean\(boxAsk\(\)\) \|\| \(!props\.preview && \(!ready\(\) \|\| !signedIn\(\)\)\)\}/);
  assert.match(form, /disabled=\{!ready\(\) \|\| \(!signedIn\(\) && ready\(\)\) \|\| Boolean\(boxAsk\(\)\)\}/);
  assert.match(form, /<Show when=\{boxAsk\(\)\} keyed>[\s\S]{0,40}BoxNameAsk reading=\{reading\} onAnswer=\{answerBoxName\}/);
  assert.match(form, /import BoxNameAsk from '\.\.\/BoxNameAsk\.jsx';/, 'the desk and the sell form ask with one dialog');
});

// Finding D, pinned: the sell form has no place to type a box. The only free-text
// writer left would let the pop-up fire for a name the seller typed, and the review
// asked whether that path exists. It does not — the box arrives from a select or
// from the listing that is being edited, and both of those paths are asserted here.

test('a box name cannot be typed in the sell form, so the ask only ever meets a listed or carried name', () => {
  // Both controls are native selects over boxOptions(); one of them is in the drawer.
  assert.equal(form.match(/<select\n\s*value=\{box\(\)\}\n\s*onChange=\{\(event\) => chooseBox\(event\.currentTarget\.value\)\}\n\s*>/g).length, 2, 'two box selects, no third control');
  assert.equal(form.match(/<For each=\{boxOptions\(\)\}>/g).length, 2, 'every select lists the same options');
  // Options are the seller's own boxes, plus the one the listing being edited already
  // carries when that box is not in their stock. Nothing else can ever be an option.
  const options = between(form, 'const boxOptions = () => {', 'const keptLocation');
  assert.match(options, /stockBoxes\(\)\.map\(\(entry\) => String\(entry\?\.box \|\| ''\)\)\.filter\(Boolean\)/);
  assert.match(options, /if \(current && !names\.some\(\(name\) => name\.toLowerCase\(\) === current\.toLowerCase\(\)\)\) return \[current, \.\.\.names\];/);
  // Which is the complete set of writers of the box signal, and none of them is text:
  // the one effect that follows the listing being edited, the select, the split answer.
  assert.equal(form.match(/setBox\(/g).length, 4, 'the follow effect (both branches), chooseBox, the split answer');
  const follow = between(form, 'createEffect(\n    () => [editingId(), stockBoxes(), ownLocation()', 'const boxOptions');
  assert.match(follow, /setBox\(listingBox\(location \|\| ''\)\);/, 'a carried box is read off the listing');
  assert.match(follow, /const first = String\(boxes\[0\]\?\.box \|\| ''\);/, 'a seeded box is the first of the seller’s own stock');
  // The label that would have been the free-text field is a label for the select.
  assert.match(form, /<label class="sell-field location-pick">\n\s*<span class="sell-drawer-label">Location · private<\/span>\n\s*<select/);
  assert.doesNotMatch(form, /onInput=\{\(event\) => (setBox|chooseBox)/, 'no typing writes a box');
});

// PH-C072: the collapsed desk strip. The desk only hands over a Sell when a buyer
// has an offer to sell into, and says why when it has none — the button stays on
// the strip disabled rather than vanishing, and its reason is where a keyboard can
// reach it, because a disabled button takes no focus of its own.
test('the strip keeps a disabled Sell now with its reason instead of dropping it', () => {
  const actions = form.slice(form.indexOf('<span class="sell-strip-actions">'));
  assert.ok(actions.length > 20, 'the strip actions exist');
  const strip = actions.slice(0, actions.indexOf('List yours'));
  // Both states render the same button; only the desk's Sell decides whether it works.
  assert.match(strip, /<Show when=\{props\.onSellNow \|\| props\.sellNowProblem \|\| props\.sellNowPending\}>/);
  assert.match(strip, /class="btn ghost sell-open sell-now"/);
  assert.match(strip, /disabled=\{!props\.onSellNow\}/);
  assert.match(strip, /aria-disabled=\{props\.onSellNow \? undefined : 'true'\}/);
  // The reason is the sentence next to the button and its accessible description.
  assert.match(strip, /<span class="sell-strip-note" id=\{sellHintId\} tabindex="0">\{props\.sellNowProblem\}<\/span>/);
  assert.match(strip, /aria-describedby=\{props\.sellNowProblem \? sellHintId : undefined\}/);
  assert.match(form, /const sellHintId = `sell-now-hint-\$\{\(sellHintSeq \+= 1\)\}`;/);
  // A press sells through the desk only: with nothing to sell into there is no handler.
  assert.match(strip, /onClick=\{\(\) => props\.onSellNow\?\.\(\)\}/);
  // "List yours" is the same button in every state of the offer.
  assert.match(actions, /<button type="button" class="btn ghost sell-open" onClick=\{\(\) => setOpened\(true\)\}>List yours<\/button>/);
});

// PH-R152: the strip has a third state the desk hands over — the buy offers have
// not answered and the read has not failed. The form decides nothing: it renders
// what it is given, and the sentence and its description both hang off
// props.sellNowProblem, so an empty one is a silent button.
test('while the buy offers are not known the strip is a disabled button with no sentence', () => {
  const strip = stripActions();
  // Pending alone keeps the button on the strip: dropping it would be a second claim.
  assert.match(strip, /<Show when=\{props\.onSellNow \|\| props\.sellNowProblem \|\| props\.sellNowPending\}>/);
  // The sentence only ever exists under its own Show, on the problem.
  assert.match(strip, /<Show when=\{props\.sellNowProblem\}>\n\s*<span class="sell-strip-note" id=\{sellHintId\} tabindex="0">\{props\.sellNowProblem\}<\/span>\n\s*<\/Show>/);
  // Neither the description nor a press: both are keyed to the problem / handler.
  assert.match(strip, /aria-describedby=\{props\.sellNowProblem \? sellHintId : undefined\}/);
  assert.match(strip, /disabled=\{!props\.onSellNow\}/);
  assert.match(strip, /aria-disabled=\{props\.onSellNow \? undefined : 'true'\}/);
  assert.match(strip, /onClick=\{\(\) => props\.onSellNow\?\.\(\)\}/);
  // The one sentence the form never invents: no text of its own beside the button.
  assert.doesNotMatch(strip, /No buy offer/);
});

test('a known book with no offer gives the strip its sentence and its description', () => {
  const strip = stripActions();
  // The desk's sentence arrives as props.sellNowProblem; the button points at it.
  assert.match(strip, /<span class="sell-strip-note" id=\{sellHintId\} tabindex="0">\{props\.sellNowProblem\}<\/span>/);
  assert.match(strip, /aria-describedby=\{props\.sellNowProblem \? sellHintId : undefined\}/);
  // Still no handler until an offer stands, so the button is off and marked off.
  assert.match(strip, /disabled=\{!props\.onSellNow\}/);
  assert.match(strip, /aria-disabled=\{props\.onSellNow \? undefined : 'true'\}/);
});
