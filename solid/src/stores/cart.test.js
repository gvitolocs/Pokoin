import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { before, test } from 'node:test';
import { fileURLToPath } from 'node:url';

// node --test loads the server build of solid-js, where a write shows at once.
// The child gets the browser condition and none of the test runner's own
// environment.
let report;
before(() => {
  const env = { ...process.env };
  delete env.NODE_TEST_CONTEXT;
  const scenario = fileURLToPath(new URL('./cart.scenario.js', import.meta.url));
  report = JSON.parse(execFileSync(process.execPath, ['--conditions=browser', scenario], { env, encoding: 'utf8' }));
});

test('the first read after loading shows the stored basket', () => {
  assert.deepEqual(report.first, { items: ['a=2'], saved: ['s'], gift: true, count: 2 });
});

test('a gift flag switched on and off in one turn ends off, on the page and in storage', () => {
  assert.equal(report.giftOff, false);
  assert.equal(report.giftOnOff, false);
  assert.equal(report.giftStored, '');
});

test('a basket that changes and changes back in one turn shows its lines', () => {
  assert.deepEqual(report.itemsBack, ['a=2']);
});
