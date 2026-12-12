import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { before, test } from 'node:test';
import { fileURLToPath } from 'node:url';

// The scenario runs where Solid's effects do run: node --test loads the server
// build of solid-js, in which they do not. The child gets the browser
// condition and none of the test runner's own environment.
const scenario = fileURLToPath(new URL('./checkout-quote.scenario.js', import.meta.url));
const checkout = fs.readFileSync(new URL('../pages/Checkout.jsx', import.meta.url), 'utf8');
const NO_ROUTE = 'Shipping is not available for this route.';

function runScenario() {
  return new Promise((resolve, reject) => {
    const env = { ...process.env };
    delete env.NODE_TEST_CONTEXT;
    const child = spawn(process.execPath, ['--conditions=browser', scenario], { env });
    let out = '';
    let err = '';
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => { out += chunk; });
    child.stderr.on('data', (chunk) => { err += chunk; });
    child.on('error', reject);
    child.on('close', (code) => {
      if (code !== 0) {
        reject(new Error(`the quote scenario did not finish (exit ${code}):\n${err}`));
        return;
      }
      try {
        resolve(JSON.parse(out.trim()));
      } catch {
        reject(new Error(`the quote scenario printed no JSON:\n${out}${err}`));
      }
    });
  });
}

let report;
before(async () => { report = await runScenario(); });

test('the page is open and answered once', () => {
  assert.equal(report.open, 1);
  assert.equal(report.openAnswered, true);
});

test('a changed address asks once more', () => {
  assert.equal(report.address, 1);
});

test('ticking the balance box asks once more', () => {
  assert.equal(report.balance, 1);
});

test('a new pause and the quote it drops ask once, not twice', () => {
  assert.equal(report.pauseNew, 1);
});

test('a dropped quote asks once more when the pause was already known', () => {
  assert.equal(report.pauseKnown, 1);
});

test('a pause that changes on its own asks once, and once when it ends', () => {
  assert.equal(report.pauseAlone, 1);
  assert.equal(report.pauseEnded, 1);
});

test('back in the foreground after four minutes asks nothing', () => {
  assert.equal(report.freshRecent, 0);
});

test('back in the foreground after six minutes asks once and the quote is there', () => {
  assert.equal(report.freshOld, 1);
  assert.equal(report.freshQuote, true);
});

test('back twice in a row while the new request is on its way asks once', () => {
  assert.equal(report.freshTwice, 1);
});

test('six minutes in the foreground without coming back asks nothing', () => {
  assert.equal(report.freshIdle, 0);
});

test('back in the foreground with an error on the page asks nothing', () => {
  assert.equal(report.freshError, 0);
});

test('an error asks once for the change that led to it and then stays quiet', () => {
  assert.equal(report.errorChanged, 1);
  assert.equal(report.errorQuote, null);
  assert.equal(report.errorText, NO_ROUTE);
  assert.equal(report.errorQuiet, 0);
});

test('Try again asks once more and the quote is back', () => {
  assert.equal(report.retryChanged, 1);
  assert.equal(report.retryQuote, true);
  assert.equal(report.retryError, '');
});

test('an answer naming another country for the seller changes the request once', () => {
  assert.equal(report.originsTotal, 2);
  assert.equal(report.originsQuiet, 0);
  assert.equal(report.originsErrorChanged, 1);
  assert.equal(report.originsErrorQuiet, 0);
  assert.deepEqual(report.originsKept, { red: 'JP' });
});

test('a request that is gone clears the quote and the error without asking', () => {
  assert.equal(report.dropped, 0);
  assert.equal(report.droppedQuote, null);
  assert.equal(report.droppedErrorWas, NO_ROUTE);
  assert.equal(report.droppedError, '');
});

test('the wiring the page had asks over and over while it is quiet', () => {
  assert.ok(report.beforeRequests > 5, `six quiet seconds asked ${report.beforeRequests} times`);
});

test('checkout asks through lib/checkout-quote.js and retries from the shipping panel', () => {
  assert.match(checkout, /import \{ createCheckoutQuote \} from '\.\.\/lib\/checkout-quote\.js';/);
  assert.match(checkout, /ask: async \(request\) => quoteMarketplaceCheckout\(request, await getBearer\(\)\),/);
  // The refused card payment drops the quote and asks for a new round.
  assert.match(checkout, /setQuote\(quoteAfterCardPause\(\{ paused, quote: quote\(\) \}\)\);\s*\n\s*askAgain\(\);/);
  assert.match(checkout, /<button class="btn ghost" type="button" onClick=\{\(\) => askAgain\(\)\}>\s*\n\s*Try again/);
});

test('checkout re-asks an old quote when the tab comes back', () => {
  assert.match(
    checkout,
    /onSettled\(\(\) => \{\s*\n\s*const onVisible = \(\) => \{\s*\n\s*if \(document\.visibilityState === 'visible'\) refreshIfOld\(\);/,
  );
  assert.match(
    checkout,
    /document\.addEventListener\('visibilitychange', onVisible\);\s*\n\s*return \(\) => document\.removeEventListener\('visibilitychange', onVisible\);/,
  );
});

test('the parcels read the sellers\' countries, not the quote', () => {
  const line = checkout.split('\n').find((row) => row.includes('const sellerParcels'));
  assert.match(line, /checkoutSellerParcels\(items\(\), sellerOrigins\(\)\)/);
  assert.doesNotMatch(line, /quote\(\)/);
});
