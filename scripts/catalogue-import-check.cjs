// Read-only check of a CardTrader catalogue import: what CardTrader corrected since
// we last read the same book, and whether a set that only arrived recently has what
// its tiles need. Every function here is pure or SELECT-only; requiring this file
// connects to nothing.

// Mirrors TREND_WINDOW_DAYS and TREND_MIN_DAYS of scripts/sync-marketplace-rails.py:
// a price-change chip needs that many distinct positive sale days in EACH of two
// TREND_WINDOW_DAYS-day windows, the recent one ending at the newest observed day.
const TREND_WINDOW_DAYS = 30;
const TREND_MIN_DAYS = 2;
const NEW_SET_WINDOW_DAYS = 60;
const NEW_SET_MIN_CARDS = 10;
const EXAMPLE_LIMIT = 10;
const DAY_MS = 86400000;
const DRIFT_KINDS = ['missing', 'gone', 'set', 'name', 'number', 'identity'];

const text = value => (value === null || value === undefined ? '' : String(value));
const quoted = name => '"' + text(name).replaceAll('"', '""') + '"';

function rowKey(row) {
  const key = text(row && row.id).trim();
  return key === '' ? null : key;
}

function exampleId(key) {
  const value = Number(key);
  return Number.isSafeInteger(value) ? value : key;
}

function decodeEntities(value) {
  return text(value).replaceAll('&#39;', "'").replaceAll('&quot;', '"').replaceAll('&amp;', '&');
}

// Lower case, letters and digits of any script only: "Pikachu ex" and "PIKACHU-EX"
// are one name, an apostrophe entity is punctuation, and a Japanese name keeps its
// letters instead of collapsing to nothing.
function nameKey(value) {
  return decodeEntities(value).toLowerCase().replace(/[^\p{L}\p{N}]/gu, '');
}

function nameDiffers(left, right) {
  const one = nameKey(left);
  const two = nameKey(right);
  if (!one || !two) return false;
  return !one.includes(two) && !two.includes(one);
}

// "030/165" and "BT2-030" are two different numbers; "12/095" and "012" are one.
function numberKey(value) {
  const head = decodeEntities(value).split('/')[0].toLowerCase()
    .replace(/[^\p{L}\p{N}]/gu, '').replace(/^0+/, '');
  return head;
}

function collectorNumber(row) {
  const fixed = row && row.fixed_properties;
  const value = fixed && fixed.collector_number !== null && fixed.collector_number !== undefined
    ? fixed.collector_number
    : (row.collector_number !== null && row.collector_number !== undefined ? row.collector_number : (row && row.number));
  const key = numberKey(value);
  return key === '' ? '' : text(value).trim();
}

function expansionOf(row) {
  const value = row && row.expansion_id !== null && row.expansion_id !== undefined
    ? row.expansion_id
    : (row && row.expansion && row.expansion.id);
  const key = text(value).trim();
  return key === '' ? null : key;
}

function setName(names, id) {
  if (!id || !(names instanceof Object)) return null;
  const value = names instanceof Map ? names.get(id) : names[id];
  return value === null || value === undefined ? null : text(value);
}

function drift(exportRows, rawRows, expansionNames) {
  const held = new Map();
  for (const row of rawRows || []) {
    const key = rowKey(row);
    if (key) held.set(key, row);
  }
  const kinds = {};
  for (const kind of DRIFT_KINDS) kinds[kind] = { count: 0, examples: [] };
  const note = (kind, example) => {
    kinds[kind].count += 1;
    if (kinds[kind].examples.length < EXAMPLE_LIMIT) kinds[kind].examples.push(example);
  };
  for (const row of exportRows || []) {
    const key = rowKey(row);
    if (!key) continue;
    const ours = held.get(key);
    if (!ours) {
      note('missing', { id: exampleId(key), name: text(row.name), set: expansionOf(row) });
      continue;
    }
    held.delete(key);
    const exportedSet = expansionOf(row);
    const ourSet = expansionOf(ours);
    if (exportedSet && ourSet && exportedSet !== ourSet) {
      note('set', { id: exampleId(key), name: text(row.name),
        exportedSet, ourSet, exportedSetName: setName(expansionNames, exportedSet), ourSetName: setName(expansionNames, ourSet) });
    }
    const exportedName = text(row.name);
    const ourName = text(ours.name);
    const nameChanged = nameDiffers(exportedName, ourName);
    const exportedNumber = collectorNumber(row);
    const ourNumber = collectorNumber(ours);
    const numberChanged = !!exportedNumber && !!ourNumber && numberKey(exportedNumber) !== numberKey(ourNumber);
    if (nameChanged) note('name', { id: exampleId(key), name: exportedName, exportedName, ourName });
    if (numberChanged) note('number', { id: exampleId(key), name: exportedName, exportedNumber, ourNumber });
    if (nameChanged && numberChanged) {
      note('identity', { id: exampleId(key), name: exportedName, exportedName, ourName, exportedNumber, ourNumber });
    }
  }
  for (const [key, row] of held) note('gone', { id: exampleId(key), name: text(row.name), set: expansionOf(row) });
  return kinds;
}

const dayOf = value => {
  const day = value instanceof Date ? value.toISOString().slice(0, 10) : text(value).slice(0, 10);
  return /^\d{4}-\d{2}-\d{2}$/.test(day) ? day : null;
};

const shiftDay = (day, delta) => new Date(Date.parse(day + 'T00:00:00Z') + delta * DAY_MS).toISOString().slice(0, 10);

function newRowsCte() {
  return `with new_rows as (
  select c.ct_id, c.imported_at
  from public.marketplace_search_candidates c
  where coalesce(nullif(c.item_kind, ''), 'single') = 'single'
    and coalesce(nullif(c.product_type, ''), 'card') = 'card'
    and c.ct_id is not null
    and c.imported_at >= $1::timestamptz
)`;
}

const saleFacets = `d.median_pkn > 0 and not d.graded and not d.reverse and not d.first_edition`;

async function coverage(pool, options = {}) {
  const raw = quoted(options.schema || 'public') + '.' + quoted(options.table || 'pokoin_pokemon_blueprints');
  const windowDays = options.windowDays || NEW_SET_WINDOW_DAYS;
  const minCards = options.minCards || NEW_SET_MIN_CARDS;
  const today = options.today instanceof Date ? options.today : new Date(options.today || Date.now());
  const since = new Date(today.getTime() - windowDays * DAY_MS).toISOString();
  const sold = await pool.query("select to_regclass('public.cardtrader_sold_daily') is not null as has_sales");
  let anchor = null;
  if (sold.rows[0] && sold.rows[0].has_sales) {
    const newest = await pool.query(
      "select to_char(max(observed_day), 'YYYY-MM-DD') as day from public.cardtrader_sold_daily");
    anchor = dayOf(newest.rows[0] && newest.rows[0].day);
  }
  const sets = await pool.query(`${newRowsCte()}
select b.expansion_id,
       max(nullif(b.expansion ->> 'name', '')) as set_name,
       min(n.imported_at)::text as first_imported,
       count(*) as cards
from new_rows n
join ${raw} b on b.id = n.ct_id
where b.expansion_id is not null
group by b.expansion_id
having count(*) >= $2
order by min(n.imported_at) desc`, [since, minCards]);
  const rows = sets.rows || [];
  if (!rows.length) return [];
  const ids = rows.map(row => Number(row.expansion_id)).filter(Number.isSafeInteger);
  const pictures = await pool.query(`select b.expansion_id, count(*) as without_picture
from ${raw} b
where b.expansion_id = any($1::bigint[])
  and not exists (
    select 1 from public.marketplace_search_candidates c where c.ct_id = b.id
  )
group by b.expansion_id`, [ids]);
  const withoutPicture = new Map(pictures.rows.map(row => [String(row.expansion_id), Number(row.without_picture) || 0]));
  let sales = new Map();
  let chipDays = new Map();
  if (anchor) {
    const soldSales = await pool.query(`${newRowsCte()},
set_sales as (
  select b.expansion_id, b.id as ct_id
  from new_rows n
  join ${raw} b on b.id = n.ct_id
  where b.expansion_id = any($2::bigint[])
)
select s.expansion_id, count(distinct s.ct_id) as with_sale
from set_sales s
join public.cardtrader_sold_daily d on d.blueprint_id = s.ct_id
where ${saleFacets}
group by s.expansion_id`, [since, ids]);
    sales = new Map(soldSales.rows.map(row => [String(row.expansion_id), Number(row.with_sale) || 0]));
    const days = await pool.query(`${newRowsCte()},
set_cards as (
  select b.expansion_id, b.id as ct_id
  from new_rows n
  join ${raw} b on b.id = n.ct_id
  where b.expansion_id = any($2::bigint[])
)
select s.expansion_id, s.ct_id, d.observed_day::text as day
from set_cards s
join public.cardtrader_sold_daily d on d.blueprint_id = s.ct_id
where ${saleFacets}
  and d.observed_day >= $3::date and d.observed_day <= $4::date
group by s.expansion_id, s.ct_id, d.observed_day`,
      [since, ids, shiftDay(anchor, -(2 * TREND_WINDOW_DAYS - 1)), anchor]);
    chipDays = new Map();
    for (const row of days.rows || []) {
      const key = String(row.expansion_id);
      const cards = chipDays.get(key) || new Map();
      const cardDays = cards.get(String(row.ct_id)) || [];
      cardDays.push(dayOf(row.day));
      cards.set(String(row.ct_id), cardDays);
      chipDays.set(key, cards);
    }
  }
  return rows.map(row => {
    const key = String(row.expansion_id);
    const cards = Number(row.cards) || 0;
    const chip = chipDays.get(key);
    let withChip = anchor ? 0 : null;
    let firstChipDay = null;
    let halfChipDay = null;
    const chipCandidates = [];
    if (chip) {
      const recentFrom = shiftDay(anchor, -(TREND_WINDOW_DAYS - 1));
      const baselineTo = shiftDay(anchor, -TREND_WINDOW_DAYS);
      const baselineFrom = shiftDay(anchor, -(2 * TREND_WINDOW_DAYS - 1));
      for (const days of chip.values()) {
        const ordered = days.filter(Boolean).sort();
        if (ordered.length < 2) continue;
        chipCandidates.push(shiftDay(ordered[1], TREND_WINDOW_DAYS));
        const recent = ordered.filter(day => day >= recentFrom).length;
        const baseline = ordered.filter(day => day >= baselineFrom && day <= baselineTo).length;
        if (recent >= TREND_MIN_DAYS && baseline >= TREND_MIN_DAYS) withChip += 1;
      }
      if (chipCandidates.length) firstChipDay = chipCandidates.sort()[0];
      const needed = Math.ceil(cards / 2);
      if (chipCandidates.length >= needed) halfChipDay = chipCandidates[needed - 1];
    }
    return {
      set: text(row.set_name) || key,
      firstImported: text(row.first_imported),
      cards,
      withoutPicture: withoutPicture.get(key) || 0,
      withSale: anchor ? (sales.get(key) || 0) : null,
      withChip,
      firstChipDay,
      halfChipDay,
      salesThrough: anchor,
    };
  });
}

const rawColumns = `id, name, expansion_id,
       blueprint -> 'fixed_properties' ->> 'collector_number' as collector_number,
       blueprint ->> 'number' as number`;

function readRawRows(pool, schema, table) {
  return pool.query(`select ${rawColumns} from ${quoted(schema || 'public')}.${quoted(table || 'pokoin_pokemon_blueprints')}`)
    .then(result => result.rows || []);
}

module.exports = { drift, coverage, readRawRows, TREND_WINDOW_DAYS, TREND_MIN_DAYS, NEW_SET_WINDOW_DAYS, NEW_SET_MIN_CARDS };