// Read-only check of a CardTrader catalogue import: what CardTrader corrected since
// we last read the same book, and whether a set that only arrived recently has what
// its tiles need. Every function here is pure or SELECT-only; requiring this file
// connects to nothing.

// The tile indicator rule of change PH-C069: a card paints a week or a month price
// figure once its own-language near-mint sales carry INDICATOR_MIN_SALES samples in
// EACH of the two windows of that length, the recent one ending at the newest
// observed day and the earlier one immediately before it.
const INDICATOR_MIN_SALES = 3;
const WEEK_WINDOW_DAYS = 7;
const MONTH_WINDOW_DAYS = 30;
const NEW_SET_WINDOW_DAYS = 60;
const NEW_SET_MIN_CARDS = 10;
const THIN_WINDOW_DAYS = 14;
const THIN_SHARE = 4;
const EXAMPLE_LIMIT = 10;
const DAY_MS = 86400000;
const DRIFT_KINDS = ['missing', 'gone', 'set', 'name', 'number', 'identity'];
const EXPORT_PREFIX = '/blueprints/export';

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

// The one place that decides what CardTrader changed on a card we hold; `drift` counts
// and names it, `driftRows` writes it out in full. `compared` holds both sides of every
// id the export and our rows share, with the two values of each field and whether they
// differ, so a difference can never be judged one way here and another way there.
function driftCards(exportRows, rawRows) {
  const held = new Map();
  for (const row of rawRows || []) {
    const key = rowKey(row);
    if (key) held.set(key, row);
  }
  const missing = [];
  const compared = [];
  for (const row of exportRows || []) {
    const key = rowKey(row);
    if (!key) continue;
    const ours = held.get(key);
    if (!ours) {
      missing.push({ id: exampleId(key), name: text(row.name), set: expansionOf(row) });
      continue;
    }
    held.delete(key);
    const exportedSet = expansionOf(row);
    const ourSet = expansionOf(ours);
    const exportedName = text(row.name);
    const ourName = text(ours.name);
    const exportedNumber = collectorNumber(row);
    const ourNumber = collectorNumber(ours);
    compared.push({
      id: exampleId(key), name: exportedName, exportedSet, ourSet, exportedName, ourName, exportedNumber, ourNumber,
      setChanged: !!(exportedSet && ourSet && exportedSet !== ourSet),
      nameChanged: nameDiffers(exportedName, ourName),
      numberChanged: !!exportedNumber && !!ourNumber && numberKey(exportedNumber) !== numberKey(ourNumber),
    });
  }
  const gone = [];
  for (const [key, row] of held) gone.push({ id: exampleId(key), name: text(row.name), set: expansionOf(row) });
  return { compared, missing, gone };
}

function drift(exportRows, rawRows, expansionNames) {
  const { compared, missing, gone } = driftCards(exportRows, rawRows);
  const kinds = {};
  for (const kind of DRIFT_KINDS) kinds[kind] = { count: 0, examples: [] };
  const note = (kind, example) => {
    kinds[kind].count += 1;
    if (kinds[kind].examples.length < EXAMPLE_LIMIT) kinds[kind].examples.push(example);
  };
  for (const card of missing) note('missing', card);
  for (const card of compared) {
    const { id, name, exportedSet, ourSet, exportedName, ourName, exportedNumber, ourNumber } = card;
    if (card.setChanged) {
      note('set', { id, name, exportedSet, ourSet,
        exportedSetName: setName(expansionNames, exportedSet), ourSetName: setName(expansionNames, ourSet) });
    }
    if (card.nameChanged) note('name', { id, name, exportedName, ourName });
    if (card.numberChanged) note('number', { id, name, exportedNumber, ourNumber });
    if (card.nameChanged && card.numberChanged) {
      note('identity', { id, name, exportedName, ourName, exportedNumber, ourNumber });
    }
  }
  for (const card of gone) note('gone', card);
  return kinds;
}

// A set is named by its id plus the title this run read, or by the id alone when the
// run never saw a name for it.
function setLabel(expansionNames, id) {
  const name = setName(expansionNames, id);
  return name ? id + ' ' + name : id;
}

const byFieldThenId = (left, right) => {
  if (left.field !== right.field) return left.field < right.field ? -1 : 1;
  const distance = Number(left.id) - Number(right.id);
  return Number.isNaN(distance) ? 0 : distance;
};

// Every set, name and number difference of the same two lists, one entry per card and
// field, with what we hold and what CardTrader has: the count of `drift` says how much
// drifted, this says which cards. Not capped at ten examples.
function driftRows(exportRows, rawRows, expansionNames) {
  const rows = [];
  for (const card of driftCards(exportRows, rawRows).compared) {
    if (card.setChanged) {
      rows.push({ id: card.id, field: 'set', ours: setLabel(expansionNames, card.ourSet),
        theirs: setLabel(expansionNames, card.exportedSet), card: card.name, setId: card.exportedSet });
    }
    if (card.nameChanged) {
      rows.push({ id: card.id, field: 'name', ours: card.ourName, theirs: card.exportedName,
        card: card.name, setId: card.exportedSet });
    }
    if (card.numberChanged) {
      rows.push({ id: card.id, field: 'number', ours: card.ourNumber, theirs: card.exportedNumber,
        card: card.name, setId: card.exportedSet });
    }
  }
  return rows.sort(byFieldThenId);
}

const DRIFT_TSV_COLUMNS = ['id', 'field', 'ours', 'theirs', 'card', 'setId'];

// The entries as one tab-separated file: a header line, then a line per entry, ended by a
// line feed. The three separators of that format become a space inside a value, so a
// long CardTrader name cannot move the columns of the row it sits in.
function driftTsv(rows) {
  const cell = value => text(value).replace(/[\t\r\n]/g, ' ');
  const lines = [DRIFT_TSV_COLUMNS.join('\t')];
  for (const row of rows || []) lines.push(DRIFT_TSV_COLUMNS.map(column => cell(row[column])).join('\t'));
  return lines.join('\n') + '\n';
}

// The export rows the cache entries of THIS game hold, and no other game's: `cache`
// in refresh-all-cardtrader-catalogues.cjs is shared by the whole run, so from the
// second game on every earlier game's cards would otherwise be read as missing. The
// cached row objects belong to the importer, so a row that carries no expansion_id
// is copied before one is added to it and the object in the cache is left alone.
function gameExports(cacheEntries, expansionIds) {
  const wanted = new Set((expansionIds || []).map(id => text(id).trim()).filter(Boolean));
  const rows = [];
  for (const entry of cacheEntries || []) {
    const key = text(entry && entry[0]);
    if (!key.startsWith(EXPORT_PREFIX)) continue;
    let params;
    try {
      params = JSON.parse(key.slice(EXPORT_PREFIX.length));
    } catch {
      continue;
    }
    const expansion = params && params.expansion_id !== null && params.expansion_id !== undefined
      ? text(params.expansion_id).trim() : '';
    if (!expansion || !wanted.has(expansion)) continue;
    for (const row of entry[1] || []) {
      rows.push(expansionOf(row) === null ? Object.assign({}, row, { expansion_id: expansion }) : row);
    }
  }
  return rows;
}

const dayOf = value => {
  const day = value instanceof Date ? value.toISOString().slice(0, 10) : text(value).slice(0, 10);
  return /^\d{4}-\d{2}-\d{2}$/.test(day) ? day : null;
};

const shiftDay = (day, delta) => new Date(Date.parse(day + 'T00:00:00Z') + delta * DAY_MS).toISOString().slice(0, 10);

// A day is thin when the whole table holds fewer than a quarter of the median number
// of distinct cards over those 14 days; a night the sold job never ran is one.
function thinDays(anchor, dayRows) {
  const days = [];
  for (let offset = THIN_WINDOW_DAYS - 1; offset >= 0; offset -= 1) days.push(shiftDay(anchor, -offset));
  const seen = new Map();
  for (const row of dayRows || []) {
    const day = dayOf(row && row.day);
    if (day) seen.set(day, (seen.get(day) || 0) + (Number(row && row.cards) || 0));
  }
  const counts = days.map(day => seen.get(day) || 0);
  const sorted = [...counts].sort((left, right) => left - right);
  const middle = sorted.length >> 1;
  const median = sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
  if (!(median > 0)) return [];
  const floor = median / THIN_SHARE;
  return days.filter((day, index) => counts[index] < floor);
}

// The card's own language, from the nationality of the expansion it belongs to,
// matched by that expansion's id and never by its name: a Japanese or Chinese print
// is sold in JP or ZH, and everything else — including a nationality nobody has
// classified yet — in EN.
function languageFor(nationality) {
  const value = text(nationality).trim().toLowerCase();
  if (value === 'japanese') return 'JP';
  if (value === 'chinese') return 'ZH';
  return 'EN';
}

// Near-mint in whichever spelling the row holds, and none of the graded, reverse or
// first edition facets; `coalesce` keeps a null flag from dropping the row.
const saleFacets = `upper(btrim(d.condition)) = 'NM' and d.median_pkn > 0
    and not coalesce(d.graded, false)
    and not coalesce(d.reverse, false) and not coalesce(d.first_edition, false)`;

function setRowsCte(raw) {
  return `with set_rows as (
  select b.expansion_id,
         max(nullif(b.expansion ->> 'name', '')) as set_name,
         min(c.imported_at) as first_imported,
         count(*) as cards,
         count(c.ct_id) as with_ct_id
  from public.marketplace_search_candidates c
  join ${raw} b on b.id = c.ct_id
  where b.expansion_id is not null
    and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
    and coalesce(nullif(c.product_type, ''), 'card') = 'card'
  group by b.expansion_id
)`;
}

// A new set is one whose EARLIEST single card arrived inside the window, over every
// card of the set and not only the ones imported recently: a set first imported a
// year ago with twenty cards added yesterday is still an old set.
function isNewSet(row, sinceDay, minCards) {
  const day = dayOf(row && row.first_day);
  return day !== null && day >= sinceDay && (Number(row && row.cards) || 0) >= minCards;
}

function setCardsCte(raw) {
  return `with set_cards as (
  select b.expansion_id, b.id as ct_id
  from ${raw} b
  where b.expansion_id = any($1::bigint[])
    and exists (
      select 1 from public.marketplace_search_candidates c
      where c.ct_id = b.id
        and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
        and coalesce(nullif(c.product_type, ''), 'card') = 'card'
    )
)`;
}

async function coverage(pool, options = {}) {
  const raw = quoted(options.schema || 'public') + '.' + quoted(options.table || 'pokoin_pokemon_blueprints');
  const windowDays = options.windowDays || NEW_SET_WINDOW_DAYS;
  const minCards = options.minCards || NEW_SET_MIN_CARDS;
  const today = options.today instanceof Date ? options.today : new Date(options.today || Date.now());
  const sinceDay = new Date(today.getTime() - windowDays * DAY_MS).toISOString().slice(0, 10);
  const probed = await pool.query(
    "select to_regclass('public.cardtrader_sold_daily') is not null as has_sales, "
    + "to_regclass('public.pokoin_pokemon_expansions') is not null as has_expansions");
  const probedRow = probed.rows && probed.rows[0];
  const hasSales = Boolean(probedRow && probedRow.has_sales);
  const hasExpansions = Boolean(probedRow && probedRow.has_expansions);
  let anchor = null;
  if (hasSales) {
    const newest = await pool.query(
      "select to_char(max(observed_day), 'YYYY-MM-DD') as day from public.cardtrader_sold_daily");
    anchor = dayOf(newest.rows[0] && newest.rows[0].day);
  }
  const sets = await pool.query(`${setRowsCte(raw)}
select expansion_id, set_name, first_imported::text as first_imported,
       to_char(first_imported, 'YYYY-MM-DD') as first_day, cards, with_ct_id
from set_rows
order by first_imported desc`);
  const rows = (sets.rows || []).filter(row => isNewSet(row, sinceDay, minCards));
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
  let nationalities = new Map();
  if (hasExpansions) {
    const found = await pool.query(`select expansion_id, lower(coalesce(nationality, '')) as nationality
from public.pokoin_pokemon_expansions
where expansion_id = any($1::bigint[])`, [ids]);
    nationalities = new Map(found.rows.map(row => [String(row.expansion_id), text(row.nationality)]));
  }
  let sold = [];
  let thin = [];
  if (anchor) {
    // Only the upper bound: the earlier month window and the running sums both start
    // at the first sale of a set that is new, so a lower bound of the last thirty days
    // would leave every older sale unread and withMonth always zero.
    const sales = await pool.query(`${setCardsCte(raw)}
select s.expansion_id, s.ct_id, d.observed_day::text as day,
       upper(btrim(d.language)) as language,
       sum(d.sample_count) as samples
from set_cards s
join public.cardtrader_sold_daily d on d.blueprint_id = s.ct_id
where ${saleFacets}
  and d.observed_day <= $2::date
group by s.expansion_id, s.ct_id, d.observed_day, upper(btrim(d.language))`,
      [ids, anchor]);
    sold = sales.rows || [];
    const days = await pool.query(`select observed_day::text as day,
       count(distinct blueprint_id) as cards
from public.cardtrader_sold_daily
where observed_day >= $1::date and observed_day <= $2::date
group by observed_day`, [shiftDay(anchor, -(THIN_WINDOW_DAYS - 1)), anchor]);
    thin = thinDays(anchor, days.rows);
  }
  const perSet = new Map();
  for (const row of sold) {
    const day = dayOf(row.day);
    if (!day) continue;
    const set = String(row.expansion_id);
    const own = languageFor(nationalities.get(set));
    if (text(row.language).trim().toUpperCase() !== own) continue;
    const cards = perSet.get(set) || new Map();
    const samples = cards.get(String(row.ct_id)) || new Map();
    samples.set(day, (samples.get(day) || 0) + (Number(row.samples) || 0));
    cards.set(String(row.ct_id), samples);
    perSet.set(set, cards);
  }
  // The two windows of each figure, ending and starting at the newest observed day.
  const windows = anchor === null ? null : {
    recentWeek: shiftDay(anchor, -(WEEK_WINDOW_DAYS - 1)),
    weekBefore: shiftDay(anchor, -(2 * WEEK_WINDOW_DAYS - 1)),
    weekBeforeTo: shiftDay(anchor, -WEEK_WINDOW_DAYS),
    recentMonth: shiftDay(anchor, -(MONTH_WINDOW_DAYS - 1)),
    monthBefore: shiftDay(anchor, -(2 * MONTH_WINDOW_DAYS - 1)),
    monthBeforeTo: shiftDay(anchor, -MONTH_WINDOW_DAYS),
  };
  return rows.map(row => {
    const key = String(row.expansion_id);
    const cards = Number(row.cards) || 0;
    const cardRows = perSet.get(key) || new Map();
    let withSale = anchor === null ? null : cardRows.size;
    let withWeek = anchor === null ? null : 0;
    let withMonth = anchor === null ? null : 0;
    const monthDays = [];
    let firstWeekDay = null;
    let firstMonthDay = null;
    if (windows) {
      const sum = (samples, from, to) => {
        let total = 0;
        for (const day of samples.keys()) if (day >= from && day <= to) total += samples.get(day);
        return total;
      };
      for (const samples of cardRows.values()) {
        const days = [...samples.keys()].sort();
        let running = 0;
        let reached = null;
        for (const day of days) {
          running += samples.get(day);
          if (reached === null && running >= INDICATOR_MIN_SALES) reached = day;
        }
        // A card whose samples never reach the minimum cannot fill a window either.
        if (reached === null) continue;
        const week = shiftDay(reached, WEEK_WINDOW_DAYS);
        const month = shiftDay(reached, MONTH_WINDOW_DAYS);
        monthDays.push(month);
        if (sum(samples, windows.recentWeek, anchor) >= INDICATOR_MIN_SALES
          && sum(samples, windows.weekBefore, windows.weekBeforeTo) >= INDICATOR_MIN_SALES) withWeek += 1;
        if (sum(samples, windows.recentMonth, anchor) >= INDICATOR_MIN_SALES
          && sum(samples, windows.monthBefore, windows.monthBeforeTo) >= INDICATOR_MIN_SALES) withMonth += 1;
        if (firstWeekDay === null || week < firstWeekDay) firstWeekDay = week;
        if (firstMonthDay === null || month < firstMonthDay) firstMonthDay = month;
      }
    }
    monthDays.sort();
    const needed = Math.ceil(cards / 2);
    return {
      set: text(row.set_name) || key,
      firstImported: text(row.first_imported),
      cards,
      withCtId: Number(row.with_ct_id) || 0,
      withoutPicture: withoutPicture.get(key) || 0,
      withSale,
      withWeek,
      withMonth,
      firstWeekDay,
      firstMonthDay,
      halfMonthDay: anchor !== null && monthDays.length >= needed ? monthDays[needed - 1] : null,
      salesThrough: anchor,
      thinDays: thin,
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

module.exports = { drift, driftRows, driftTsv, gameExports, coverage, readRawRows };