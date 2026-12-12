import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';

const SCRIPT = readFileSync(new URL('./nezopt-k3s.sh', import.meta.url), 'utf8');

function functionBody(text, name) {
  const lines = text.split('\n');
  const start = lines.findIndex((line) => line === `${name}() {`);
  assert.ok(start >= 0, `the script holds ${name}`);
  const end = lines.findIndex((line, index) => index > start && line === '}');
  assert.ok(end > start, `${name} has a closing line`);
  return lines.slice(start + 1, end);
}

const SYNC_ONCE = functionBody(SCRIPT, 'sync_once');

function lineAt(marker) {
  const index = SYNC_ONCE.findIndex((line) => line.includes(marker));
  assert.ok(index >= 0, `sync_once holds ${marker}`);
  return index;
}

test('sync_once restarts the listing sync Deployment after the pokoin-api roll', () => {
  assert.ok(lineAt('rollout restart deploy/pokoin-listing-sync')
    > lineAt('rollout status deploy/pokoin-api --timeout=180s'));
});

test('the listing sync restart sits behind an existence check for its Deployment', () => {
  const guard = SYNC_ONCE[lineAt('get deploy pokoin-listing-sync')];
  assert.match(guard, /^\s*if /, guard);
  assert.match(guard, /\$roll/, guard);
  assert.ok(lineAt('get deploy pokoin-listing-sync') < lineAt('rollout restart deploy/pokoin-listing-sync'));
});

test('the listing sync restart is followed by its own rollout status', () => {
  assert.ok(lineAt('rollout status deploy/pokoin-listing-sync --timeout=180s')
    > lineAt('rollout restart deploy/pokoin-listing-sync'));
});

test('sync_once still restarts the pokoin-api Deployment and waits for it', () => {
  assert.ok(lineAt('rollout restart deploy/pokoin-api >/dev/null')
    < lineAt('rollout status deploy/pokoin-api --timeout=180s'));
});