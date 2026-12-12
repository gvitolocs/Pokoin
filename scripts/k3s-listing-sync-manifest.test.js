import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';

const LISTING_SYNC = readFileSync(new URL('../infra/k3s/pokoin-listing-sync.yaml', import.meta.url), 'utf8');
const SELLER_RECONCILE = readFileSync(new URL('../infra/k3s/pokoin-seller-reconcile.yaml', import.meta.url), 'utf8');
const EUR_ORDERS_SWEEP = readFileSync(new URL('../infra/k3s/pokoin-eur-orders-sweep.yaml', import.meta.url), 'utf8');
const OVERFLOW = readFileSync(new URL('../infra/k3s/pokoin-overflow.yaml', import.meta.url), 'utf8');
const SECURITY = readFileSync(new URL('../infra/k3s/pokoin-security.yaml', import.meta.url), 'utf8');

const WORKER_FLAG = '- name: POKOIN_LISTING_SYNC_WORKER\\n\\s+value: (\\S+)';

function objects(text) {
  const documents = [];
  let current = [];
  for (const line of text.split('\n')) {
    if (line === '---') {
      documents.push(current.join('\n'));
      current = [];
      continue;
    }
    current.push(line);
  }
  documents.push(current.join('\n'));
  return documents.filter((document) => /^kind:/m.test(document));
}

function kinds(text) {
  return objects(text).map((document) => document.match(/^kind:\s*(\S+)/m)[1]);
}

function pick(text, kind) {
  const found = objects(text).filter((document) => new RegExp(`^kind: ${kind}$`, 'm').test(document));
  assert.equal(found.length, 1, `the file holds one ${kind}`);
  return found[0];
}

function named(text, kind, name) {
  const found = objects(text).filter((document) => new RegExp(`^kind: ${kind}$`, 'm').test(document)
    && new RegExp(`^  name: ${name}$`, 'm').test(document));
  assert.equal(found.length, 1, `the file holds one ${kind} named ${name}`);
  return found[0];
}

function onlyObject(text) {
  const found = objects(text);
  assert.equal(found.length, 1);
  return found[0];
}

function listingSyncDeployment() {
  return pick(LISTING_SYNC, 'Deployment');
}

function listingSyncNetworkPolicy() {
  return named(LISTING_SYNC, 'NetworkPolicy', 'pokoin-listing-sync');
}

function redisFromListingSyncPolicy() {
  return named(LISTING_SYNC, 'NetworkPolicy', 'redis-from-listing-sync');
}

function apiDeployment() {
  return named(OVERFLOW, 'Deployment', 'pokoin-api');
}

function apiNetworkPolicy() {
  return named(SECURITY, 'NetworkPolicy', 'pokoin-api');
}

function redisPolicy() {
  return named(SECURITY, 'NetworkPolicy', 'redis');
}

function withoutComments(document) {
  return document.split('\n').filter((line) => !line.trimStart().startsWith('#')).join('\n');
}

function envNames(document) {
  const lines = withoutComments(document).split('\n');
  const start = lines.findIndex((line) => line.trim() === 'env:');
  assert.ok(start >= 0, 'the object holds an env list');
  const indent = lines[start].length - lines[start].trimStart().length;
  const names = [];
  for (const line of lines.slice(start + 1)) {
    const entry = line.match(/^(\s*)-\s+name:\s*(\S+)\s*$/);
    if (entry) {
      names.push(entry[2]);
      continue;
    }
    const key = line.match(/^(\s*)([A-Za-z][\w.-]*):/);
    if (key && key[1].length <= indent) break;
  }
  return names;
}

function envValue(document, name) {
  const lines = withoutComments(document).split('\n');
  const pattern = new RegExp(`^\\s*-\\s+name:\\s*${name}\\s*$`);
  const start = lines.findIndex((line) => pattern.test(line));
  assert.ok(start >= 0, `the env list holds ${name}`);
  const entry = lines[start + 1].match(/^\s+value:\s*(.+?)\s*$/);
  assert.ok(entry, `${name} holds a value line`);
  const value = entry[1];
  if (/^'.*'$/.test(value) || /^".*"$/.test(value)) return value.slice(1, -1);
  return value;
}

function values(document, key) {
  const pattern = new RegExp(`^\\s*-?\\s*${key}:\\s*(\\S+)\\s*$`, 'gm');
  return [...withoutComments(document).matchAll(pattern)].map((match) => match[1]);
}

function listItems(document, key) {
  const lines = withoutComments(document).split('\n');
  const start = lines.findIndex((line) => line.trim() === `${key}:`);
  assert.ok(start >= 0, `the object holds a ${key} list`);
  const indent = lines[start].length - lines[start].trimStart().length;
  const items = [];
  for (const line of lines.slice(start + 1)) {
    if (!line.trim()) continue;
    const lineIndent = line.length - line.trimStart().length;
    if (lineIndent < indent) break;
    if (lineIndent > indent) {
      if (items.length) items[items.length - 1] += `\n${line}`;
      continue;
    }
    if (!line.trimStart().startsWith('- ')) break;
    items.push(line);
  }
  return items;
}

function exceptEntries(document) {
  const entries = [];
  let reading = false;
  for (const line of withoutComments(document).split('\n')) {
    if (/^\s*except:\s*$/.test(line)) {
      reading = true;
      continue;
    }
    const item = line.match(/^\s*-\s+(\S+)\s*$/);
    if (reading && item) {
      entries.push(item[1]);
      continue;
    }
    reading = false;
  }
  return entries;
}

test('each file holds its objects: the listing sync Deployment and its two network policies, the seller reconcile CronJob', () => {
  assert.deepEqual(kinds(LISTING_SYNC), ['Deployment', 'NetworkPolicy', 'NetworkPolicy']);
  const listingSync = listingSyncDeployment();
  assert.match(listingSync, /^  name: pokoin-listing-sync$/m);
  assert.match(listingSync, /^  namespace: pokoin-overflow$/m);
  assert.match(listingSync, /^  replicas: 0$/m);
  assert.match(listingSync, /^  strategy:\n    type: Recreate$/m);

  const sellerReconcile = onlyObject(SELLER_RECONCILE);
  assert.match(sellerReconcile, /^kind: CronJob$/m);
  assert.match(sellerReconcile, /^  name: cardtrader-seller-reconcile$/m);
  assert.match(sellerReconcile, /^  namespace: pokoin-overflow$/m);
});

test('the listing sync pod carries no pokoin-api label and neither file holds a Service or an autoscaler', () => {
  const deployment = withoutComments(listingSyncDeployment());
  assert.doesNotMatch(deployment, /app: pokoin-api/);
  assert.match(deployment, /^      app: pokoin-listing-sync$/m);
  assert.match(deployment, /^        app: pokoin-listing-sync$/m);
  for (const document of [...objects(LISTING_SYNC), ...objects(SELLER_RECONCILE)]) {
    assert.doesNotMatch(document, /^kind: Service$/m);
    assert.doesNotMatch(document, /^kind: HorizontalPodAutoscaler$/m);
  }
});

test('the worker flag is 1 in the new Deployment and 0 in every entry of the overflow manifest', () => {
  const flag = withoutComments(listingSyncDeployment()).match(new RegExp(WORKER_FLAG));
  assert.ok(flag, 'the new Deployment sets POKOIN_LISTING_SYNC_WORKER');
  assert.equal(flag[1], "'1'");

  const entries = [...withoutComments(OVERFLOW).matchAll(new RegExp(WORKER_FLAG, 'g'))];
  assert.ok(entries.length > 0, 'the overflow manifest sets POKOIN_LISTING_SYNC_WORKER');
  for (const entry of entries) assert.equal(entry[1], "'0'");
});

test('the seller reconcile CronJob is suspended and forbids two runs at once', () => {
  const sellerReconcile = onlyObject(SELLER_RECONCILE);
  assert.match(sellerReconcile, /^  suspend: true$/m);
  assert.match(sellerReconcile, /^  concurrencyPolicy: Forbid$/m);
});

test('the seller reconcile CronJob holds a 300 second start deadline', () => {
  assert.match(onlyObject(SELLER_RECONCILE), /^  startingDeadlineSeconds: 300$/m);
});

test('the EUR order sweep file holds one CronJob of that name', () => {
  assert.deepEqual(kinds(EUR_ORDERS_SWEEP), ['CronJob']);
  const sweep = onlyObject(EUR_ORDERS_SWEEP);
  assert.match(sweep, /^  name: eur-orders-sweep$/m);
  assert.match(sweep, /^  namespace: pokoin-overflow$/m);
});

test('the EUR order sweep CronJob is suspended and forbids two runs at once', () => {
  const sweep = onlyObject(EUR_ORDERS_SWEEP);
  assert.match(sweep, /^  suspend: true$/m);
  assert.match(sweep, /^  concurrencyPolicy: Forbid$/m);
});

test('the EUR order sweep CronJob runs every 5 minutes with a 120 second start deadline', () => {
  const sweep = onlyObject(EUR_ORDERS_SWEEP);
  assert.match(sweep, /^  schedule: '\*\/5 \* \* \* \*'$/m);
  assert.match(sweep, /^  startingDeadlineSeconds: 120$/m);
  assert.match(sweep, /^      activeDeadlineSeconds: 1200$/m);
  assert.match(sweep, /^      backoffLimit: 0$/m);
});

test('the EUR order sweep runs the job command of its own name', () => {
  assert.match(
    withoutComments(onlyObject(EUR_ORDERS_SWEEP)),
    /^          - command:\n            - \/app\/pokoin-api\n            - job\n            - eur-orders-sweep$/m
  );
});

test('both database addresses of the EUR order sweep come from the jobs secret', () => {
  const sweep = onlyObject(EUR_ORDERS_SWEEP);
  assert.deepEqual(envNames(sweep), [
    'MARKETPLACE_DATABASE_URL',
    'MARKETPLACE_WRITER_DATABASE_URL',
    'RUST_LOG',
  ]);
  assert.match(sweep, /^            envFrom:\n            - secretRef:\n                name: pokoin-jobs-env$/m);
  for (const name of ['MARKETPLACE_DATABASE_URL', 'MARKETPLACE_WRITER_DATABASE_URL']) {
    const entry = sweep.match(new RegExp(
      `- name: ${name}\\n\\s+valueFrom:\\n\\s+secretKeyRef:\\n\\s+key: MARKETPLACE_OVERFLOW_DATABASE_URL\\n\\s+name: pokoin-jobs-env`
    ));
    assert.ok(entry, `${name} reads MARKETPLACE_OVERFLOW_DATABASE_URL from pokoin-jobs-env`);
  }
});

test('the EUR order sweep runs the same image as the seller reconcile', () => {
  const sweep = onlyObject(EUR_ORDERS_SWEEP).match(/^            image: (\S+)$/m);
  const seller = onlyObject(SELLER_RECONCILE).match(/^            image: (\S+)$/m);
  assert.ok(sweep, 'the sweep CronJob names an image');
  assert.ok(seller, 'the seller CronJob names an image');
  assert.equal(sweep[1], seller[1]);
});

test('the new Deployment lists the api Deployment env names in the same order', () => {
  const expected = envNames(apiDeployment());
  assert.ok(expected.length > 0);
  assert.deepEqual(envNames(listingSyncDeployment()), expected);
});

test('both Deployments set the four PKN settings under env', () => {
  for (const name of ['PKN_PURCHASES', 'PKN_PAYOUTS', 'PKN_TOP_UPS', 'PKN_CARD_SALES']) {
    assert.notEqual(envValue(apiDeployment(), name), '', `the api Deployment sets ${name}`);
    assert.notEqual(envValue(listingSyncDeployment(), name), '', `the listing sync Deployment sets ${name}`);
  }
});

test('both Deployments carry the same value for each of the four PKN settings', () => {
  for (const name of ['PKN_PURCHASES', 'PKN_PAYOUTS', 'PKN_TOP_UPS', 'PKN_CARD_SALES']) {
    assert.equal(envValue(listingSyncDeployment(), name), envValue(apiDeployment(), name), name);
  }
});

test('the network policy selects the listing sync pods and lists both policy types', () => {
  const policy = listingSyncNetworkPolicy();
  assert.match(policy, /^  name: pokoin-listing-sync$/m);
  assert.match(policy, /^  namespace: pokoin-overflow$/m);
  assert.match(policy, /^  podSelector:\n    matchLabels:\n      app: pokoin-listing-sync$/m);
  assert.match(policy, /^  policyTypes:\n  - Ingress\n  - Egress$/m);
});

test('the network policy has no ingress rule', () => {
  assert.doesNotMatch(withoutComments(listingSyncNetworkPolicy()), /^\s*ingress:/m);
});

test('every port and address of the new policy also appears in the api policy', () => {
  const policy = listingSyncNetworkPolicy();
  const api = apiNetworkPolicy();

  const ports = values(policy, 'port');
  assert.ok(ports.length > 0, 'the new policy names ports');
  const apiPorts = values(api, 'port');
  for (const port of ports) assert.ok(apiPorts.includes(port), `the api policy names no port ${port}`);

  const cidrs = values(policy, 'cidr');
  assert.ok(cidrs.length > 0, 'the new policy names addresses');
  const apiCidrs = values(api, 'cidr');
  for (const cidr of cidrs) assert.ok(apiCidrs.includes(cidr), `the api policy names no address ${cidr}`);

  assert.deepEqual(exceptEntries(policy), exceptEntries(api));
});

test('the redis policy of the pod admits 6379 from the pod and lists Ingress only', () => {
  const policy = redisFromListingSyncPolicy();
  assert.match(policy, /^  name: redis-from-listing-sync$/m);
  assert.match(policy, /^  namespace: pokoin-overflow$/m);
  assert.match(policy, /^  podSelector:\n    matchLabels:\n      app: redis$/m);
  assert.match(policy, /^  policyTypes:\n  - Ingress$/m);

  const rules = listItems(policy, 'ingress');
  assert.equal(rules.length, 1, 'the policy holds one ingress rule');
  assert.match(rules[0], /app: pokoin-listing-sync/);
  assert.doesNotMatch(rules[0], /namespaceSelector|ipBlock|matchExpressions/);
  assert.deepEqual(values(rules[0], 'port'), ['6379']);
  assert.match(rules[0], /protocol: TCP/);

  assert.doesNotMatch(withoutComments(policy), /^\s*egress:/m);
});

test('the pod rule to Redis and the Redis-side rule name the port the redis policy admits', () => {
  const podRules = listItems(listingSyncNetworkPolicy(), 'egress').filter((item) => /app: redis\b/.test(item));
  assert.equal(podRules.length, 1, 'the pod policy holds one rule for redis');
  const podPorts = values(podRules[0], 'port');
  assert.equal(podPorts.length, 1, 'the pod rule for redis names one port');

  const redisSide = listItems(redisFromListingSyncPolicy(), 'ingress');
  assert.equal(redisSide.length, 1, 'the redis policy of the pod holds one ingress rule');
  assert.deepEqual(values(redisSide[0], 'port'), podPorts);

  const admitted = values(redisPolicy(), 'port');
  assert.ok(admitted.length > 0, 'the redis policy names ports');
  for (const port of podPorts) assert.ok(admitted.includes(port), `the redis policy names no port ${port}`);
});