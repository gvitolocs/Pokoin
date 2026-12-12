import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';

const SCRIPT = readFileSync(new URL('./nezopt-k3s.sh', import.meta.url), 'utf8');
const NAMES = ['PKN_PURCHASES', 'PKN_PAYOUTS', 'PKN_TOP_UPS', 'PKN_CARD_SALES'];

function skipSet() {
  const start = SCRIPT.indexOf('skip = {');
  assert.ok(start >= 0, 'the script holds a skip set');
  const end = SCRIPT.indexOf('\n}', start);
  assert.ok(end > start, 'the skip set has a closing line');
  return SCRIPT.slice(start, end);
}

function noticeLines() {
  return SCRIPT.split('\n').filter((line) => line.includes('print(f"'));
}

test('the skip set holds the four PKN settings', () => {
  const set = skipSet();
  for (const name of NAMES) {
    assert.ok(set.includes(`"${name}"`), `the skip set holds ${name}`);
  }
});

test('every notice interpolates the name only', () => {
  const lines = noticeLines();
  assert.ok(lines.length >= 2, 'the script prints the notices');
  for (const line of lines) {
    assert.match(line, /^\s*print\(f"\{name\}: [a-z ]+"\)$/, line);
  }
});