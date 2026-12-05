import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');
const desk = read('./Card.jsx');
const unknown = read('./UnknownPath.jsx');
const head = read('../components/SeoHead.jsx');
const seo = read('../../../market/src/seo-head.js');

/**
 * A page that says `not found` is a real document to Googlebot: the desk and the
 * router's fallback render at a stable URL, so every crawl of a mistyped id added
 * a page to the index that only ever says the id is wrong.
 */
test('both not-found surfaces ask the crawler to drop the url', () => {
  assert.match(head, /noindex: Boolean\(props\.noindex\),/);
  assert.match(seo, /noindex \? 'noindex, follow' : /);
  // The desk's not-found Match, not the skeleton or the desk itself.
  const missing = desk.slice(desk.indexOf('<Match when={error() && !page()?.card}>'), desk.indexOf('<Match when={!page()?.card && !stubCard()}>'));
  assert.match(missing, /<SeoHead title="Card not found \| Pokoin" description="This card is not on Pokoin\." noindex \/>/);
  assert.match(unknown, /<SeoHead title="Page not found \| Pokoin" description="This page is not on Pokoin\." noindex \/>/);
  // A desk that is loading is not a 404: only the not-found branch carries it.
  const rest = desk.replace(missing, '');
  assert.equal((rest.match(/<SeoHead[^>]*noindex/g) || []).length, 0, 'no other noindex on the desk');
});
