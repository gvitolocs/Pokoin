import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const src = fs.readFileSync(new URL('./SyncReview.jsx', import.meta.url), 'utf8');

// A sync row restates the ask the seller's own listing carries, and the desk
// shows that price in his local currency (docs/SCAN_LISTING_WORKFLOW.md
// "Price": seller's local currency, stored in PKN). PKN is what the row is
// stored in, not what the reconciliation table is for.
test('a sync row prints the stored ask in the seller currency, never PKN', () => {
  assert.equal((src.match(/\{row\.pricePkn \? ` · \$\{formatSellerPrice\(row\.pricePkn, sellerCurrency\(\)\)\}` : ''/g) || []).length, 2);
  assert.match(src, /import \{ formatSellerPrice \} from '@market\/seller-currency\.js';/);
  assert.match(src, /import \{ sellerCurrency \} from '\.\.\/stores\/buyer\.js';/);
  assert.doesNotMatch(src, /formatPkn\(/);
});

// One press makes one listing: the key that names the send, and when the server
// spends it, are unit-tested in market/src/listing-submission.test.js.

test('a row is listed under a key of its own, and its line names the listing', () => {
  assert.match(src, /import \{ createSubmissionKey, listingAlreadySent \} from '@market\/listing-submission\.js';/);
  // The row's own key, from the id that already tells two Power Tools rows apart:
  // two rows of one card are two listings, never the same send.
  assert.match(src, /const submissions = new Map\(\);/);
  assert.match(src, /function submissionFor\(key\) \{\n\s*const held = submissions\.get\(key\);\n\s*if \(held\) return held;\n\s*const holder = createSubmissionKey\(\);\n\s*submissions\.set\(key, holder\);\n\s*return holder;\n\s*\}/);
  assert.match(src, /\}, token, submissionFor\(key\)\);/);
  assert.match(src, /const key = ptRowKey\(row, index\);/);
  // The sentence is the <Alert> line this desk already has — and it names where the
  // listing is, since this review shows no link to it — in the same currency it
  // prints its prices in; nothing of the key is written down.
  assert.match(src, /setError\(listingAlreadySent\(err\)\?\.boardLine \|\| err\.message \|\| 'Could not list that Power Tools card\.'\)/);
  assert.doesNotMatch(src, /setError\([^)]*<[A-Za-z/]/, 'the alert line of this desk is text');
  assert.match(src, /<Alert>\{error\(\)\}<\/Alert>/);
  assert.doesNotMatch(src, /localStorage|sessionStorage|document\.cookie/, 'the key is memory only');
});
