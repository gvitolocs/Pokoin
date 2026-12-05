import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const page = fs.readFileSync(new URL('./Search.jsx', import.meta.url), 'utf8');

const countLine = () => page.slice(page.indexOf('<p class="result-count">'), page.indexOf('</p>', page.indexOf('<SearchToolbar')));
const resultsSwitch = () => page.slice(page.indexOf('      <Switch\n        fallback={('), page.indexOf('      <Show when={hasMore()'));
const readBody = () => page.slice(page.indexOf('reload = (retry) => {'), page.indexOf('    reload();'));

/**
 * A search whose read never answered used to paint the two sentences that belong
 * to an answered one: "No cards match that search." in the toolbar and an empty
 * desk below it. A zero-result search is market news and must keep them exactly.
 */
test('the count line stops naming the market once the read failed', () => {
  const counts = countLine();
  assert.match(counts, /<Match when=\{!results\.cards\.length && error\(\)\}>Search unavailable\.<\/Match>/);
  // The old arm, and the same two sentences, now gated on having an answer.
  assert.match(counts, /<Match when=\{!results\.cards\.length && !error\(\)\}>\s*\{tab\(\) === 'product' \? 'No products match that search\.' : 'No cards match that search\.'\}/);
  // Loading still answers first, so a read in flight says neither thing.
  assert.ok(counts.indexOf('<Match when={loading()}>') < counts.indexOf('&& error()}'), 'loading wins over the failure');
  // A failure that arrives while rows are on screen (a later page) keeps counting them.
  assert.match(counts, /fallback=\{<><strong>\{\(total\(\) \|\| results\.cards\.length\)/);
});

test('a search that was never answered is its own desk, with a way back in', () => {
  const body = resultsSwitch();
  const failed = body.indexOf('<Match when={!loading() && !results.cards.length && error()}>');
  const empty = body.indexOf('<Match when={!loading() && !results.cards.length && !error()}>');
  assert.ok(failed > -1 && empty > failed, 'the failure arm comes before the empty state');
  const arm = body.slice(failed, empty);
  assert.match(arm, /<EmptyDesk title="Search unavailable"/);
  assert.match(arm, /data-testid="search-retry" onClick=\{\(\) => reload\?\.\(true\)\}/);
  assert.match(arm, /Try again/);
  // And the empty desk is still reached by the search that really found nothing.
  assert.match(body.slice(empty, body.indexOf('</Match>', empty)), /title=\{emptyTitle\(\)\} lede=\{emptyLede\(\)\}/);
});

test('the retry asks again rather than replaying what failed', () => {
  const read = readBody();
  // Re-running the effect is not a retry: it resets the filter chips, so the read
  // is the thing kept callable, and it touches no filter.
  assert.doesNotMatch(read, /putFilters|restoredView|saveEntry/);
  assert.match(read, /const warm = retry \? null : hot;/);
  // The warmed page is used by the first read only; a retry goes to the API.
  assert.match(read, /: \(warm\?\.promise \|\| fetchPage\(0\)\);/);
  assert.match(read, /if \(state\.cancelled\) return;/);
  // The effect still runs the same read once, unchanged, for every real search.
  assert.match(page, /    reload\(\);\n    return cleanup;\n  \}\);/);
});
