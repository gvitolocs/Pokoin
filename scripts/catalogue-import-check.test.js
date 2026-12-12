import assert from 'node:assert/strict';
import test from 'node:test';
import { coverage, drift } from './catalogue-import-check.cjs';

const NAMES = { 100: 'Delta Reign', 200: 'Prismatic Evolutions' };

function exported(id, name = 'Pikachu', extra = {}) {
  return { id, name, expansion_id: extra.expansion_id ?? 100,
    fixed_properties: extra.number === undefined ? {} : { collector_number: extra.number } };
}

function held(id, name = 'Pikachu', extra = {}) {
  return { id, name, expansion_id: extra.expansion_id ?? 100,
    collector_number: extra.number ?? null, number: extra.legacy ?? null };
}

test('missing ids are the export rows we do not hold', () => {
  const result = drift([exported(7), exported(8, 'Mew', { number: '004' })], [held(8)], NAMES);
  assert.equal(result.missing.count, 1);
  assert.deepEqual(result.missing.examples, [{ id: 7, name: 'Pikachu', set: '100' }]);
  assert.equal(result.gone.count, 0);
});

test('gone ids are rows we hold that the export no longer has', () => {
  const result = drift([exported(8)], [held(8), held(9, 'Old Scan')], NAMES);
  assert.equal(result.gone.count, 1);
  assert.equal(result.gone.examples[0].id, 9);
  assert.equal(result.missing.count, 0);
});

test('a moved expansion id is a set change', () => {
  const result = drift([exported(5, 'Pikachu', { expansion_id: 200 })], [held(5)], NAMES);
  assert.equal(result.set.count, 1);
  assert.equal(result.set.examples[0].exportedSetName, 'Prismatic Evolutions');
  assert.equal(result.set.examples[0].ourSetName, 'Delta Reign');
  assert.equal(result.name.count, 0);
});

test('a name that neither contains the other changed', () => {
  const result = drift([exported(5, 'Mewtwo ex')], [held(5, 'Mewtwo GX')], NAMES);
  assert.equal(result.name.count, 1);
  assert.deepEqual(result.name.examples[0], { id: 5, name: 'Mewtwo ex', exportedName: 'Mewtwo ex', ourName: 'Mewtwo GX' });
  const same = drift([exported(5, 'Charizard ex')], [held(5, 'charizard EX')], NAMES);
  assert.equal(same.name.count, 0);
  const shorter = drift([exported(5, 'Pikachu')], [held(5, 'Pikachu ex')], NAMES);
  assert.equal(shorter.name.count, 0);
});

test('an apostrophe entity is punctuation, not a name change', () => {
  const result = drift([exported(5, "Pikachu&#39;s Picture")], [held(5, "Pikachu's Picture")], NAMES);
  assert.equal(result.name.count, 0);
  const ampersand = drift([exported(6, 'Gardevoir &amp; Sylveon GX')], [held(6, 'Gardevoir & Sylveon GX')], NAMES);
  assert.equal(ampersand.name.count, 0);
});

test('a Japanese name keeps its letters instead of collapsing to nothing', () => {
  const result = drift([exported(5, 'リザードン')], [held(5, 'リザードン')], NAMES);
  assert.equal(result.name.count, 0);
  const changed = drift([exported(5, 'リザードン')], [held(5, 'Lizardon')], NAMES);
  assert.equal(changed.name.count, 1);
});

test('a collector number differs once leading zeros and the set size are dropped', () => {
  const changed = drift([exported(5, 'Pikachu', { number: 'BT2-030' })], [held(5, 'Pikachu', { number: '030' })], NAMES);
  assert.equal(changed.number.count, 1);
  assert.equal(changed.number.examples[0].exportedNumber, 'BT2-030');
  const equal = drift([exported(5, 'Pikachu', { number: '12/095' })], [held(5, 'Pikachu', { number: '012' })], NAMES);
  assert.equal(equal.number.count, 0);
  const blank = drift([exported(5, 'Pikachu', { number: '' })], [held(5, 'Pikachu', { number: '012' })], NAMES);
  assert.equal(blank.number.count, 0);
});

test('name and number both differing is a card that may now be a different card', () => {
  const result = drift([exported(5, 'Mewtwo ex', { number: 'BT2-030' })],
    [held(5, 'Mewtwo GX', { number: '030' })], NAMES);
  assert.equal(result.identity.count, 1);
  assert.equal(result.name.count, 1);
  assert.equal(result.number.count, 1);
  assert.equal(result.identity.examples[0].ourNumber, '030');
});

test('example lists stop at ten but keep every count', () => {
  const rows = Array.from({ length: 15 }, (_, index) => exported(1000 + index));
  const result = drift(rows, [], NAMES);
  assert.equal(result.missing.count, 15);
  assert.equal(result.missing.examples.length, 10);
  assert.equal(result.missing.examples[9].id, 1009);
});

function poolFor(handlers) {
  const sqls = [];
  return {
    sqls,
    async query(sql, params) {
      sqls.push(sql);
      for (const [marker, rows] of handlers) if (sql.includes(marker)) return { rows };
      throw Error('unexpected query: ' + sql.slice(0, 60));
    },
  };
}

const ANCHOR = '2026-12-10';
const SETS = [
  { expansion_id: 1001, set_name: 'Delta Reign', first_imported: '2026-12-01 04:00:00+00', cards: '12' },
  { expansion_id: 1002, set_name: 'Second Set', first_imported: '2026-12-05 04:00:00+00', cards: '10' },
];

// Two sale days inside the recent window and none in the baseline window: sold, but no chip.
const NO_CHIP_DAYS = [{ expansion_id: 1001, ct_id: 11, day: '2026-12-01' }, { expansion_id: 1001, ct_id: 11, day: '2026-12-05' }];
// Five cards with two days in each window: the set has chips and half of it has passed.
const CHIP_DAYS = [21, 22, 23, 24, 25].flatMap(ct_id =>
  ['2026-10-15', '2026-10-20', '2026-12-01', '2026-12-03'].map(day => ({ expansion_id: 1002, ct_id, day })));

function soldPool(overrides = []) {
  return poolFor([
    ...overrides,
    ['to_regclass', [{ has_sales: true }]],
    ['to_char(max(observed_day)', [{ day: ANCHOR }]],
    ['having count(*)', SETS],
    ['without_picture', [{ expansion_id: 1001, without_picture: '3' }, { expansion_id: 1002, without_picture: '0' }]],
    ['with_sale', [{ expansion_id: 1001, with_sale: '3' }, { expansion_id: 1002, with_sale: '5' }]],
    ['observed_day::text as day', NO_CHIP_DAYS.concat(CHIP_DAYS)],
  ]);
}

test('a new set reports its cards, pictures, sales and chip days', async () => {
  const pool = soldPool();
  const rows = await coverage(pool, { schema: 'marketplace_digimon', table: 'cardtrader_blueprints', today: new Date('2026-12-12T00:00:00Z') });
  assert.equal(rows.length, 2);
  assert.deepEqual(rows[0], {
    set: 'Delta Reign', firstImported: '2026-12-01 04:00:00+00', cards: 12, withoutPicture: 3,
    withSale: 3, withChip: 0, firstChipDay: '2027-01-04', halfChipDay: null, salesThrough: ANCHOR,
  });
  assert.deepEqual(rows[1], {
    set: 'Second Set', firstImported: '2026-12-05 04:00:00+00', cards: 10, withoutPicture: 0,
    withSale: 5, withChip: 5, firstChipDay: '2026-11-19', halfChipDay: '2026-11-19', salesThrough: ANCHOR,
  });
});

test('a set with fewer than half its cards at two sale days has no half day', async () => {
  const rows = await coverage(soldPool([['having count(*)', [SETS[1]]],
    ['observed_day::text as day', CHIP_DAYS.filter(row => row.ct_id <= 22)]]),
    { today: new Date('2026-12-12T00:00:00Z') });
  assert.equal(rows.length, 1);
  assert.equal(rows[0].set, 'Second Set');
  assert.equal(rows[0].withChip, 2);
  assert.equal(rows[0].firstChipDay, '2026-11-19');
  assert.equal(rows[0].halfChipDay, null);
});

test('a database without the sold table still returns the set with null sale fields', async () => {
  const pool = soldPool([['to_regclass', [{ has_sales: false }]]]);
  const rows = await coverage(pool, { today: new Date('2026-12-12T00:00:00Z') });
  assert.equal(rows.length, 2);
  for (const row of rows) {
    assert.equal(row.withSale, null);
    assert.equal(row.withChip, null);
    assert.equal(row.firstChipDay, null);
    assert.equal(row.halfChipDay, null);
    assert.equal(row.salesThrough, null);
  }
  assert.equal(rows[0].cards, 12);
  assert.equal(rows[0].withoutPicture, 3);
  assert.ok(!pool.sqls.some(sql => sql.includes('from public.cardtrader_sold_daily')));
});

test('an empty sold table is no sale history rather than a missing table', async () => {
  const rows = await coverage(soldPool([['to_char(max(observed_day)', [{ day: null }]]]),
    { today: new Date('2026-12-12T00:00:00Z') });
  assert.equal(rows[0].salesThrough, null);
  assert.equal(rows[0].withSale, null);
  assert.equal(rows[0].withChip, null);
});

test('every query of the check is a plain select', async () => {
  const pool = soldPool();
  await coverage(pool, { today: new Date('2026-12-12T00:00:00Z') });
  assert.ok(pool.sqls.length >= 5);
  for (const sql of pool.sqls) {
    assert.match(sql.trimStart(), /^(select|with)\b/i, sql.slice(0, 60));
    assert.ok(!/\b(insert|update|delete|create|drop|alter|truncate)\b/i.test(sql), sql.slice(0, 60));
  }
});

test('no new set means no queries against the sold table', async () => {
  const pool = soldPool([['having count(*)', []]]);
  assert.deepEqual(await coverage(pool, { today: new Date('2026-12-12T00:00:00Z') }), []);
  assert.equal(pool.sqls.length, 3);
});