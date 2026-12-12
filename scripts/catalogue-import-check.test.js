import assert from 'node:assert/strict';
import test from 'node:test';
import { coverage, drift, driftRows, driftTsv, gameExports } from './catalogue-import-check.cjs';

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

test('a card that differs in set, name and number is three rows', () => {
  const rows = driftRows([exported(5, 'Mewtwo ex', { expansion_id: 200, number: 'BT2-030' })],
    [held(5, 'Mewtwo GX', { number: '030' })], NAMES);
  assert.deepEqual(rows, [
    { id: 5, field: 'name', ours: 'Mewtwo GX', theirs: 'Mewtwo ex', card: 'Mewtwo ex', setId: '200' },
    { id: 5, field: 'number', ours: '030', theirs: 'BT2-030', card: 'Mewtwo ex', setId: '200' },
    { id: 5, field: 'set', ours: '100 Delta Reign', theirs: '200 Prismatic Evolutions',
      card: 'Mewtwo ex', setId: '200' },
  ]);
});

test('a set this run never named is written as its id alone', () => {
  const rows = driftRows([exported(5, 'Pikachu', { expansion_id: 300 })], [held(5)], NAMES);
  assert.deepEqual(rows, [{ id: 5, field: 'set', ours: '100 Delta Reign', theirs: '300',
    card: 'Pikachu', setId: '300' }]);
});

test('a card only one side lists is no difference at all', () => {
  assert.deepEqual(driftRows([exported(7)], [held(8)], NAMES), []);
});

test('every difference comes back, not ten per field', () => {
  const exports = Array.from({ length: 15 }, (_, index) => exported(1000 + index, 'Mewtwo ex', { number: 'BT2-030' }));
  const rows = driftRows(exports,
    Array.from({ length: 15 }, (_, index) => held(1000 + index, 'Mewtwo GX', { number: '030' })), NAMES);
  assert.equal(rows.length, 30);
  assert.equal(rows.filter(row => row.field === 'name').length, 15);
  assert.equal(rows.filter(row => row.field === 'number').length, 15);
});

test('an empty number on either side is no difference', () => {
  const blank = driftRows([exported(5, 'Pikachu', { number: '' })], [held(5, 'Pikachu', { number: '012' })], NAMES);
  assert.deepEqual(blank, []);
  const ours = driftRows([exported(5, 'Pikachu', { number: '012' })], [held(5, 'Pikachu')], NAMES);
  assert.deepEqual(ours, []);
});

test('rows are ordered by field and then by id as a number', () => {
  const exports = [exported(10, 'Mewtwo ex', { expansion_id: 200 }), exported(2, 'Gardevoir ex'),
    exported(9, 'Mr Rime')];
  const ours = [held(2, 'Gardevoir GX'), held(9, 'Mr Mime'), held(10, 'Mewtwo GX')];
  const rows = driftRows(exports, ours, NAMES);
  assert.deepEqual(rows.map(row => row.field + ' ' + row.id), ['name 2', 'name 9', 'name 10', 'set 10']);
});

test('the counts of drift and the rows of driftRows are the same comparison', () => {
  const exports = [exported(1, 'Mewtwo ex', { expansion_id: 200, number: 'BT2-030' }), exported(2, 'Gardevoir ex'),
    exported(3, 'Pikachu', { number: '001/095' }), exported(4, 'Pikachu', { expansion_id: 200 }),
    exported(9, 'Lost Card')];
  const ours = [held(1, 'Mewtwo GX', { number: '030' }), held(2, 'Gardevoir GX'),
    held(3, 'Pikachu', { number: '7' }), held(4, 'Pikachu'), held(8, 'Old Scan')];
  const kinds = drift(exports, ours, NAMES);
  const rows = driftRows(exports, ours, NAMES);
  for (const field of ['set', 'name', 'number']) {
    assert.equal(kinds[field].count, rows.filter(row => row.field === field).length, field);
  }
  assert.equal(rows.length, kinds.set.count + kinds.name.count + kinds.number.count);
});

test('a number example holds the id, the name and the two numbers, and nothing else', () => {
  const result = drift([exported(5, 'Pikachu', { number: 'BT2-030' })], [held(5, 'Pikachu', { number: '030' })], NAMES);
  assert.deepEqual(result.number.examples, [{ id: 5, name: 'Pikachu', exportedNumber: 'BT2-030', ourNumber: '030' }]);
});

test('the differences file is the header alone when nothing differs', () => {
  assert.equal(driftTsv([]), 'id\tfield\tours\ttheirs\tcard\tsetId\n');
  assert.equal(driftTsv(driftRows([exported(5)], [held(5)], NAMES)), 'id\tfield\tours\ttheirs\tcard\tsetId\n');
});

test('a tab, a carriage return or a line feed inside a value becomes one space', () => {
  const row = { id: 7, field: 'set', ours: '100 Delta\tReign', theirs: '200\rPrismatic\nEvolutions',
    card: 'Pikachu\tex', setId: '200' };
  assert.equal(driftTsv([row]), 'id\tfield\tours\ttheirs\tcard\tsetId\n'
    + '7\tset\t100 Delta Reign\t200 Prismatic Evolutions\tPikachu ex\t200\n');
});

// One cache, two games: the check of the second game must not read the first game's
// exports, or every card of the first game counts as missing.
test('only this game\'s expansions are read out of a shared cache', () => {
  const pokemon = { id: 7, name: 'Pikachu', expansion_id: 100 };
  const digimon = { id: 8, name: 'Gabumon', expansion_id: 200 };
  const entries = [
    ['/games', [{ id: 5, name: 'Pokemon' }]],
    ['/blueprints/export{"expansion_id":100}', [pokemon]],
    ['/blueprints/export{"expansion_id":200}', [digimon]],
  ];
  assert.deepEqual(gameExports(entries, [200]), [digimon]);
  assert.deepEqual(gameExports(entries, [100]), [pokemon]);
  assert.deepEqual(gameExports(entries, [100, 200]), [pokemon, digimon]);
  assert.deepEqual(gameExports(entries, []), []);
});

test('a cached row is copied before the expansion id from the cache key is added', () => {
  const row = Object.freeze({ id: 7, name: 'Pikachu' });
  const rows = gameExports([['/blueprints/export{"expansion_id":100}', [row]]], [100]);
  assert.equal(rows.length, 1);
  assert.notEqual(rows[0], row);
  assert.equal(rows[0].expansion_id, '100');
  assert.equal(rows[0].name, 'Pikachu');
  assert.equal(row.expansion_id, undefined);
});

test('a row that already names its expansion is passed through as it is', () => {
  const row = { id: 7, name: 'Pikachu', expansion_id: 300 };
  const rows = gameExports([['/blueprints/export{"expansion_id":100}', [row]]], [100]);
  assert.equal(rows[0], row);
  assert.equal(rows[0].expansion_id, 300);
});

test('a cache key that is not an export, or names no expansion, is skipped', () => {
  const rows = gameExports([
    ['/categories', [{ id: 1 }]],
    ['/blueprints/export', [{ id: 7 }]],
    ['/blueprints/export{"expansion_id":null}', [{ id: 8 }]],
    ['/blueprints/export{not json', [{ id: 9 }]],
  ], [100]);
  assert.deepEqual(rows, []);
});

// The day bounds the query itself names, read back out of its placeholders: a bound
// the SQL does not ask for is not a bound, so a query that stops reading early cannot
// be answered with rows it never asked for.
function withinBounds(sql, params, rows) {
  const slot = pattern => {
    const match = sql.match(pattern);
    const value = match && params ? params[Number(match[1]) - 1] : null;
    return value === null || value === undefined ? null : String(value).slice(0, 10);
  };
  const from = slot(/>=\s*\$(\d+)::date/);
  const to = slot(/<=\s*\$(\d+)::date/);
  return rows.filter(row => (!from || row.day >= from) && (!to || row.day <= to));
}

function poolFor(handlers) {
  const sqls = [];
  return {
    sqls,
    async query(sql, params) {
      sqls.push(sql);
      for (const [marker, rows, bounded] of handlers) {
        if (!sql.includes(marker)) continue;
        return { rows: bounded ? withinBounds(sql, params, rows) : rows };
      }
      throw Error('unexpected query: ' + sql.slice(0, 60));
    },
  };
}

const TODAY = new Date('2026-12-12T00:00:00Z');
const ANCHOR = '2026-12-10';
// The 14 days the thin-day figure covers, ending at the anchor.
const LAST_14 = ['2026-11-27', '2026-11-28', '2026-11-29', '2026-11-30', '2026-12-01',
  '2026-12-02', '2026-12-03', '2026-12-04', '2026-12-05', '2026-12-06', '2026-12-07',
  '2026-12-08', '2026-12-09', '2026-12-10'];

const SETS = [
  { expansion_id: 1001, set_name: 'Delta Reign', first_imported: '2026-12-01 04:00:00+00',
    first_day: '2026-12-01', cards: '12', with_ct_id: '12' },
  { expansion_id: 1002, set_name: 'Second Set', first_imported: '2026-12-05 04:00:00+00',
    first_day: '2026-12-05', cards: '10', with_ct_id: '10' },
];

const sale = (expansion_id, ct_id, day, language, samples) =>
  ({ expansion_id, ct_id, day, language, samples: String(samples) });

// Delta Reign is an unclassified (western) set, so its own language is EN: three
// near-mint samples in both week windows fill the week figure, two do not, and an
// Italian sale is another language and never counts.
const EN_SALES = [
  sale(1001, 11, '2026-11-30', 'EN', 3), sale(1001, 11, '2026-12-05', 'EN', 3),
  sale(1001, 12, '2026-11-30', 'EN', 2), sale(1001, 12, '2026-12-05', 'EN', 2),
  sale(1001, 13, '2026-12-05', 'EN', 3),
  sale(1001, 14, '2026-11-30', 'IT', 9), sale(1001, 14, '2026-12-05', 'IT', 9),
];
// Second Set is japanese, so its own language is JP: the EN and ZH rows of the same
// two days are not its sales.
const JP_SALES = [
  sale(1002, 21, '2026-12-01', 'JP', 3), sale(1002, 21, '2026-12-06', 'JP', 3),
  sale(1002, 22, '2026-12-01', 'EN', 3), sale(1002, 22, '2026-12-06', 'EN', 3),
  sale(1002, 23, '2026-10-20', 'JP', 3), sale(1002, 23, '2026-12-06', 'JP', 3),
  sale(1002, 23, '2026-12-08', 'JP', 3),
  sale(1002, 24, '2026-12-01', 'ZH', 3), sale(1002, 24, '2026-12-06', 'ZH', 3),
];

const fullTable = cards => LAST_14.map(day => ({ day, cards: String(cards) }));

function soldPool(overrides = []) {
  return poolFor([
    // An override of the sales rows is read the same way the database reads them: the
    // fake keeps only what the query's own day bounds allow.
    ...overrides.map(([marker, rows, bounded]) =>
      [marker, rows, bounded ?? marker === 'sum(d.sample_count) as samples']),
    ['to_regclass', [{ has_sales: true, has_expansions: true }]],
    ['to_char(max(observed_day)', [{ day: ANCHOR }]],
    ['from set_rows', SETS],
    ['without_picture', [{ expansion_id: 1001, without_picture: '3' }, { expansion_id: 1002, without_picture: '0' }]],
    ['from public.pokoin_pokemon_expansions',
      [{ expansion_id: 1001, nationality: 'unknown' }, { expansion_id: 1002, nationality: 'japanese' }]],
    ['sum(d.sample_count) as samples', EN_SALES.concat(JP_SALES)],
    ['count(distinct blueprint_id) as cards', fullTable(1000)],
  ]);
}

// A set of its own, so the bounds tests do not move the fixtures the others read.
const THIRD_SET = { expansion_id: 1003, set_name: 'Third Set',
  first_imported: '2026-12-01 04:00:00+00', first_day: '2026-12-01', cards: '10', with_ct_id: '10' };

function boundedPool(sales) {
  return soldPool([
    ['from set_rows', [THIRD_SET]],
    ['from public.pokoin_pokemon_expansions', [{ expansion_id: 1003, nationality: 'unknown' }]],
    ['without_picture', [{ expansion_id: 1003, without_picture: '0' }]],
    ['sum(d.sample_count) as samples', sales],
  ]);
}

test('a new set reports its cards, pictures, sales and both figures', async () => {
  const rows = await coverage(soldPool(), { today: TODAY });
  assert.equal(rows.length, 2);
  assert.deepEqual(rows[0], {
    set: 'Delta Reign', firstImported: '2026-12-01 04:00:00+00', cards: 12, withCtId: 12,
    withoutPicture: 3, withSale: 3, withWeek: 1, withMonth: 0,
    firstWeekDay: '2026-12-07', firstMonthDay: '2026-12-30', halfMonthDay: null,
    salesThrough: ANCHOR, thinDays: [],
  });
  assert.deepEqual(rows[1], {
    set: 'Second Set', firstImported: '2026-12-05 04:00:00+00', cards: 10, withCtId: 10,
    withoutPicture: 0, withSale: 2, withWeek: 1, withMonth: 1,
    firstWeekDay: '2026-10-27', firstMonthDay: '2026-11-19', halfMonthDay: null,
    salesThrough: ANCHOR, thinDays: [],
  });
});

test('a set with a week figure and no month figure says when one is first possible', async () => {
  const rows = await coverage(soldPool(), { today: TODAY });
  const [delta] = rows;
  assert.equal(delta.withWeek, 1);
  assert.equal(delta.withMonth, 0);
  assert.equal(delta.firstMonthDay, '2026-12-30');
  assert.equal(delta.salesThrough, ANCHOR);
});

test('a Japanese expansion counts its own JP sales and not the EN ones', async () => {
  const rows = await coverage(soldPool([['sum(d.sample_count) as samples', JP_SALES]]), { today: TODAY });
  const [second] = rows.filter(row => row.set === 'Second Set');
  assert.equal(second.withSale, 2);
  assert.equal(second.withWeek, 1);
  assert.equal(second.withMonth, 1);
});

test('a Chinese expansion counts ZH and not JP or EN', async () => {
  const rows = await coverage(soldPool([
    ['from public.pokoin_pokemon_expansions', [{ expansion_id: 1001, nationality: 'chinese' }]],
    ['sum(d.sample_count) as samples',
      [sale(1001, 11, '2026-12-01', 'ZH', 3), sale(1001, 11, '2026-12-06', 'ZH', 3),
        sale(1001, 12, '2026-12-01', 'JP', 3), sale(1001, 12, '2026-12-06', 'JP', 3),
        sale(1001, 13, '2026-12-01', 'EN', 3), sale(1001, 13, '2026-12-06', 'EN', 3)]],
  ]), { today: TODAY });
  assert.equal(rows[0].withSale, 1);
  assert.equal(rows[0].withWeek, 1);
});

test('a month figure counts the sale that lies outside the last thirty days', async () => {
  // 45 days before the newest observed day, and again inside the last week: the older
  // sale fills the earlier month window, which a query bounded at thirty days never reads.
  const rows = await coverage(boundedPool([
    sale(1003, 31, '2026-10-26', 'EN', 3), sale(1003, 31, '2026-12-08', 'EN', 3),
  ]), { today: TODAY });
  assert.equal(rows.length, 1);
  assert.equal(rows[0].withSale, 1);
  assert.equal(rows[0].withMonth, 1);
});

test('the month figure day is thirty days after the first samples arrived', async () => {
  // 40 days before the newest observed day, so the running sum reaches three there.
  const rows = await coverage(boundedPool([sale(1003, 32, '2026-10-31', 'EN', 3)]), { today: TODAY });
  assert.equal(rows.length, 1);
  assert.equal(rows[0].withSale, 1);
  assert.equal(rows[0].firstMonthDay, '2026-11-30');
});

test('half of a set has passed the month figure day when half its cards reached it', async () => {
  const half = [21, 22, 23, 24, 25].flatMap(ct_id =>
    [sale(1002, ct_id, '2026-10-20', 'JP', 3), sale(1002, ct_id, '2026-12-06', 'JP', 3)]);
  const rows = await coverage(soldPool([['sum(d.sample_count) as samples', half],
    ['from set_rows', [SETS[1]]]]), { today: TODAY });
  assert.equal(rows.length, 1);
  assert.equal(rows[0].withSale, 5);
  assert.equal(rows[0].withWeek, 0);
  assert.equal(rows[0].withMonth, 5);
  assert.equal(rows[0].firstMonthDay, '2026-11-19');
  assert.equal(rows[0].halfMonthDay, '2026-11-19');
});

test('a set with fewer than half its cards at the minimum has no half day', async () => {
  const few = [21, 22].flatMap(ct_id =>
    [sale(1002, ct_id, '2026-10-20', 'JP', 3), sale(1002, ct_id, '2026-12-06', 'JP', 3)]);
  const rows = await coverage(soldPool([['sum(d.sample_count) as samples', few]]), { today: TODAY });
  const [second] = rows.filter(row => row.set === 'Second Set');
  assert.equal(second.withMonth, 2);
  assert.equal(second.halfMonthDay, null);
});

test('a day the sold table holds a quarter of the median of is thin, and a full table has none', async () => {
  const thin = await coverage(soldPool([['count(distinct blueprint_id) as cards',
    fullTable(1000).map(row => (row.day === '2026-12-03' ? { day: row.day, cards: '100' } : row))]]),
    { today: TODAY });
  assert.deepEqual(thin[0].thinDays, ['2026-12-03']);
  assert.deepEqual(thin[1].thinDays, ['2026-12-03']);
  const full = await coverage(soldPool(), { today: TODAY });
  assert.deepEqual(full[0].thinDays, []);
});

test('a night the sold job never ran is a thin day too', async () => {
  const rows = await coverage(soldPool([['count(distinct blueprint_id) as cards',
    fullTable(1000).filter(row => row.day !== '2026-12-03')]]), { today: TODAY });
  assert.deepEqual(rows[0].thinDays, ['2026-12-03']);
});

test('a set first imported a year ago is not a new set when cards were added yesterday', async () => {
  const pool = soldPool([['from set_rows', [
    { expansion_id: 1003, set_name: 'Old Set', first_imported: '2025-12-01 04:00:00+00',
      first_day: '2025-12-01', cards: '20', with_ct_id: '20' },
    { expansion_id: 1004, set_name: 'Small Set', first_imported: '2026-12-01 04:00:00+00',
      first_day: '2026-12-01', cards: '9', with_ct_id: '9' },
  ]]]);
  assert.deepEqual(await coverage(pool, { today: TODAY }), []);
});

test('no new set means no queries against the sold table', async () => {
  const pool = soldPool([['from set_rows', []]]);
  assert.deepEqual(await coverage(pool, { today: TODAY }), []);
  assert.equal(pool.sqls.length, 3);
});

test('a database without the sold table still returns the set with null sale fields', async () => {
  const pool = soldPool([['to_regclass', [{ has_sales: false, has_expansions: true }]]]);
  const rows = await coverage(pool, { today: TODAY });
  assert.equal(rows.length, 2);
  for (const row of rows) {
    assert.equal(row.withSale, null);
    assert.equal(row.withWeek, null);
    assert.equal(row.withMonth, null);
    assert.equal(row.firstWeekDay, null);
    assert.equal(row.firstMonthDay, null);
    assert.equal(row.halfMonthDay, null);
    assert.equal(row.salesThrough, null);
    assert.deepEqual(row.thinDays, []);
  }
  assert.equal(rows[0].cards, 12);
  assert.equal(rows[0].withoutPicture, 3);
  assert.ok(!pool.sqls.some(sql => sql.includes('from public.cardtrader_sold_daily')));
});

test('an empty sold table is no sale history rather than a missing table', async () => {
  const rows = await coverage(soldPool([['to_char(max(observed_day)', [{ day: null }]]]),
    { today: TODAY });
  assert.equal(rows[0].salesThrough, null);
  assert.equal(rows[0].withSale, null);
  assert.equal(rows[0].withWeek, null);
});

test('every query of the check is a plain select', async () => {
  const pool = soldPool();
  await coverage(pool, { today: TODAY });
  assert.ok(pool.sqls.length >= 5);
  for (const sql of pool.sqls) {
    assert.match(sql.trimStart(), /^(select|with)\b/i, sql.slice(0, 60));
    assert.ok(!/\b(insert|update|delete|create|drop|alter|truncate)\b/i.test(sql), sql.slice(0, 60));
  }
});

test('the sale query asks for near-mint rows and coalesces the null flags', async () => {
  const pool = soldPool();
  await coverage(pool, { today: TODAY });
  const sales = pool.sqls.find(sql => sql.includes('sum(d.sample_count) as samples'));
  assert.ok(sales.includes("upper(btrim(d.condition)) = 'NM'"), sales);
  assert.ok(sales.includes('upper(btrim(d.language)) as language'), sales);
  assert.ok(sales.includes('group by s.expansion_id, s.ct_id, d.observed_day, upper(btrim(d.language))'), sales);
  assert.ok(sales.includes('d.median_pkn > 0'), sales);
  for (const flag of ['graded', 'reverse', 'first_edition']) {
    assert.ok(sales.includes(`not coalesce(d.${flag}, false)`), `${flag}: ${sales}`);
  }
  assert.ok(!/not d\.(graded|reverse|first_edition)\b/.test(sales), sales);
});

test('the expansion is matched by its id and never by its name', async () => {
  const pool = soldPool();
  await coverage(pool, { today: TODAY });
  const sets = pool.sqls.find(sql => sql.includes('from set_rows'));
  assert.match(sets, /min\(c\.imported_at\) as first_imported/, sets);
  assert.ok(!sets.includes('c.set_name'), sets);
  const nationalities = pool.sqls.find(sql => sql.includes('from public.pokoin_pokemon_expansions'));
  assert.ok(nationalities.includes('where expansion_id = any($1::bigint[])'), nationalities);
  assert.ok(!nationalities.includes('name'), nationalities);
});