// Every place that lists the PKN settings is compared with the list the server
// program reads. Text is read only; no command runs.

import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';

const PROGRAM = '../pokoin-rust/crates/commerce/src/config.rs';
const OVERFLOW = '../infra/k3s/pokoin-overflow.yaml';
const LISTING_SYNC = '../infra/k3s/pokoin-listing-sync.yaml';
const SCRIPT = './nezopt-k3s.sh';

// One row per list: the label a difference is reported under, the file the text
// comes from and how to pick the names out of it. A new list is one more row.
const LISTS = [
  {
    label: 'the server program',
    source: PROGRAM,
    reference: true,
    names: (text) => switchCalls(fromEnv(text)),
  },
  {
    label: 'the api container of infra/k3s/pokoin-overflow.yaml',
    source: OVERFLOW,
    names: apiEnvNames,
  },
  {
    label: 'the api container of infra/k3s/pokoin-listing-sync.yaml',
    source: LISTING_SYNC,
    names: apiEnvNames,
  },
  {
    label: 'the skip set of scripts/nezopt-k3s.sh',
    source: SCRIPT,
    names: (text) => quoted(skipSet(text)),
  },
  {
    label: 'the names tuple of pkn_setting_notices in scripts/nezopt-k3s.sh',
    source: SCRIPT,
    names: (text) => quoted(noticesTuple(text)),
  },
  {
    // The script holds no such array on this branch: `null` names means the list
    // is not there, and the test says so instead of failing.
    label: 'the ENV_COMPARE_PAUSE array of scripts/nezopt-k3s.sh',
    source: SCRIPT,
    optional: true,
    names: (text) => {
      const body = pauseArray(text);
      return body === null ? null : quoted(body);
    },
  },
];

function switchCalls(text) {
  return [...text.matchAll(/pkn_switch\("(PKN_[A-Z0-9_]+)"\)/g)].map((match) => match[1]);
}

function quoted(text) {
  return [...text.matchAll(/"(PKN_[A-Z0-9_]+)"/g)].map((match) => match[1]);
}

// The body of `CommerceConfig::from_env`: the settings the program reads at start.
function fromEnv(text) {
  const start = text.indexOf('pub fn from_env');
  assert.ok(start >= 0, `${PROGRAM} reads its settings in from_env`);
  const offset = text.slice(start).search(/^ {4}\}/m);
  assert.ok(offset > 0, 'from_env has a closing line');
  return text.slice(start, start + offset);
}

// The env entries of the container named api: from its `env:` line to the
// `name: api` line that closes the container.
function apiEnvNames(text) {
  const declared = text.search(/^ {8}name: api$/m);
  assert.ok(declared >= 0, 'the manifest names an api container');
  const envAt = text.lastIndexOf('\n        env:', declared);
  assert.ok(envAt >= 0, 'the api container declares an env list');
  const block = text.slice(envAt, declared);
  assert.ok(!/^ {6}- /m.test(block), 'one container holds that env list');
  return [...block.matchAll(/^ {8}- name: (PKN_[A-Z0-9_]+)\s*$/gm)].map((match) => match[1]);
}

function skipSet(text) {
  const start = text.indexOf('skip = {');
  assert.ok(start >= 0, 'the script holds a skip set');
  const end = text.indexOf('\n}', start);
  assert.ok(end > start, 'the skip set has a closing line');
  return text.slice(start, end);
}

function noticesTuple(text) {
  const tuple = text.match(/^names = \((.*)\)$/m);
  assert.ok(tuple, 'pkn_setting_notices names the settings it compares');
  return tuple[1];
}

function pauseArray(text) {
  const array = text.match(/^ENV_COMPARE_PAUSE=\(([\s\S]*?)\)\s*$/m);
  return array === null ? array : array[1];
}

function listsFrom(sources) {
  return LISTS.map((row) => ({
    label: row.label,
    optional: row.optional === true,
    reference: row.reference === true,
    names: row.names(sources[row.source]),
  }));
}

function readSources() {
  const sources = {};
  for (const row of LISTS) {
    if (sources[row.source] === undefined) {
      sources[row.source] = readFileSync(new URL(row.source, import.meta.url), 'utf8');
    }
  }
  return sources;
}

// Every list that differs from the reference, with the names it lacks and the
// names it holds besides them.
function mismatches(reference, lists) {
  const found = [];
  for (const list of lists) {
    if (list.names === null) continue;
    const missing = reference.filter((name) => !list.names.includes(name));
    const extra = list.names.filter((name) => !reference.includes(name));
    if (missing.length > 0 || extra.length > 0) found.push({ label: list.label, missing, extra });
  }
  return found;
}

test('every list of the PKN settings holds the same names', (t) => {
  const lists = listsFrom(readSources());
  const reference = lists.find((list) => list.reference);
  assert.ok(reference.names.length > 0, 'the server program lists at least one setting');
  for (const list of lists) {
    if (list.names === null) {
      assert.ok(list.optional, `${list.label} is missing and is not an optional list`);
      t.diagnostic(`${list.label}: the script does not define it`);
      continue;
    }
    assert.ok(list.names.length > 0, `${list.label} holds names`);
  }
  const others = lists.filter((list) => !list.reference);
  const report = mismatches(reference.names, others);
  assert.deepEqual(report, [], JSON.stringify(report));
});

test('the test fails when a list lacks a name', () => {
  const sources = {
    [PROGRAM]: 'pub fn from_env() -> Self {\n'
      + '    a: pkn_switch("PKN_ALPHA"),\n    b: pkn_switch("PKN_BETA"),\n    }\n',
    [OVERFLOW]: '      containers:\n        env:\n        - name: PKN_ALPHA\n'
      + '          value: paused\n        name: api\n',
    [LISTING_SYNC]: '      containers:\n        env:\n        - name: PKN_ALPHA\n'
      + '          value: paused\n        - name: PKN_BETA\n          value: open\n        name: api\n',
    [SCRIPT]: 'skip = {\n    "PKN_ALPHA", "PKN_BETA",\n}\n'
      + 'names = ("PKN_ALPHA", "PKN_BETA")\n',
  };
  const lists = listsFrom(sources);
  const reference = lists.find((list) => list.reference);
  assert.deepEqual(reference.names, ['PKN_ALPHA', 'PKN_BETA']);
  const found = mismatches(reference.names, lists.filter((list) => !list.reference));
  assert.equal(found.length, 1, JSON.stringify(found));
  assert.equal(found[0].label, 'the api container of infra/k3s/pokoin-overflow.yaml');
  assert.deepEqual(found[0].missing, ['PKN_BETA']);
});
