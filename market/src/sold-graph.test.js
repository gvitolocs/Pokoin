import assert from 'node:assert/strict';
import test from 'node:test';
import {
  activeSoldIndex,
  formatSoldAxisTick,
  formatSoldDay,
  formatSoldDayWithYear,
  nearestSoldIndex,
  isSoldGraphClick,
  soldGraphAxisExtent,
  soldGraphDateWindow,
  soldGraphDayMs,
  soldGraphDayOnOrBefore,
  soldGraphGapSegments,
  soldGraphHoverRows,
  soldGraphNearDay,
  soldGraphOffScale,
  soldGraphRangeBounds,
  soldGraphRangeDays,
  soldGraphRowPrice,
  soldGraphScale,
  soldGraphSpansYears,
  soldGraphTipBox,
  soldGraphTipMods,
  soldGraphY,
  soldConditionLabel,
  soldGraphTone,
  soldLanguageLabel,
  soldFlagLabel,
  soldFlagQueryValue,
  soldFilterValue,
  soldFilterShowsAll,
  soldUnitCount,
  formatSoldSampleCount,
  SOLD_GRAPH_PAD,
  SOLD_GRAPH_TIP_GAP,
  SOLD_GRAPH_TIP_ROWS,
  SOLD_SERIES_PALETTES,
  soldSeriesColor,
} from './sold-graph.js';
import { buyerPriceParts } from './seller-currency.js';

test('compared sold series never share a colour across the first three languages', () => {
  const grades = ['NM', 'SP', 'MP', 'PL', 'Poor'];
  const colours = [0, 1, 2].flatMap((language) => grades.map((grade) => soldSeriesColor(grade, language)));
  assert.equal(new Set(colours).size, 15);
  // The first language keeps the grade colours of the single graph.
  assert.equal(soldSeriesColor('NM', 0), '#147a3f');
  assert.equal(soldSeriesColor('MP', 0), '#ffd33d');
  // Another language is not a grade of the first: light blue and magenta, not green and yellow.
  assert.equal(soldSeriesColor('NM', 1), '#5fb8e8');
  assert.equal(soldSeriesColor('MP', 1), '#e45fd0');
  // Past the third language the palettes repeat, never the first one.
  assert.equal(soldSeriesColor('NM', 3), SOLD_SERIES_PALETTES[1].NM);
  assert.equal(soldSeriesColor('NM', 4), SOLD_SERIES_PALETTES[2].NM);
  assert.equal(soldSeriesColor('', 0), '#f3f4f7');
  assert.equal(soldSeriesColor('NM', -3), '#147a3f');
});

test('nearest day prefers the last x when the pointer is on the right edge', () => {
  assert.equal(nearestSoldIndex([10, 160, 310], 318), 2);
  assert.equal(nearestSoldIndex([10, 160, 310], 0), 0);
});

test('graph click ignores pointer travel that looks like a scrub', () => {
  assert.equal(isSoldGraphClick({ x: 40, y: 80 }, { clientX: 44, clientY: 82 }), true);
  assert.equal(isSoldGraphClick({ x: 40, y: 80 }, { clientX: 80, clientY: 80 }), false);
  assert.equal(isSoldGraphClick(null, { clientX: 40, clientY: 80 }), false);
});

test('with no hover the price popup stays off', () => {
  assert.equal(activeSoldIndex(null, 5), null);
  assert.equal(activeSoldIndex(1, 5), 1);
  assert.equal(activeSoldIndex(9, 5), null);
  assert.equal(activeSoldIndex(0, 0), null);
});

test('last-day tip anchors inside the chart instead of overflowing right', () => {
  const pad = { l: 10, r: 10, t: 18, b: 28 };
  assert.deepEqual(soldGraphTipMods(310, 20, 320, pad), ['is-below', 'is-end']);
  assert.deepEqual(soldGraphTipMods(10, 80, 320, pad), ['is-start']);
  assert.deepEqual(soldGraphTipMods(160, 80, 320, pad), []);
});

test('the hover box keeps its content width at the guide and its place inside the plot', () => {
  const pad = SOLD_GRAPH_PAD;
  const phone = { width: 375, pad };
  const desk = { width: 1200, pad };
  // The panel's own axis padding is the bound: 44 px of left labels, 40 px of right,
  // and the rows box keeps SOLD_GRAPH_TIP_GAP clear of the guide it opens from.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 44, tipWidth: 160 }), {
    side: 'is-start', width: 160, left: 44 + SOLD_GRAPH_TIP_GAP,
  });
  // Mid-graph on a phone the guide is over the panel's half already, so the box opens
  // to the left of it and the plot's left edge is where it stands: 160 px of content,
  // the guide riding under it, never a narrower box.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 190, tipWidth: 160 }), { side: 'is-end', width: 160, left: 44 });
  // The right edge of the plot, the place the box used to collapse: 166 + 160 ends at
  // 326, so the right axis labels — they start at 340 — stay readable.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 335, tipWidth: 160 }), { side: 'is-end', width: 160, left: 166 });
  // Wider than half the panel, at the right edge: the old shrink-to-fit gave this one
  // ~210 px and broke every row in two.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 335, tipWidth: 260 }), { side: 'is-end', width: 260, left: 66 });
  // Wider than the plot itself is the one case that is narrowed, to the plot box, so
  // the label column is what ellipsizes and the box still never leaves the panel.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 335, tipWidth: 400 }), { side: 'is-end', width: 291, left: 44 });
  // Not laid out yet: it is placed as the widest box the plot holds, where this
  // saturates anyway, so the first paint is inside the panel too.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 300, tipWidth: 0 }), { side: 'is-end', width: 291, left: 44 });
  // A 1200 px panel has room for the same box beside the guide on either side.
  assert.deepEqual(soldGraphTipBox({ ...desk, x: 44, tipWidth: 320 }), {
    side: 'is-start', width: 320, left: 44 + SOLD_GRAPH_TIP_GAP,
  });
  assert.deepEqual(soldGraphTipBox({ ...desk, x: 601, tipWidth: 320 }), { side: 'is-end', width: 320, left: 272 });
  assert.deepEqual(soldGraphTipBox({ ...desk, x: 1160, tipWidth: 700 }), { side: 'is-end', width: 700, left: 451 });
  // On its start side a box that does not fit the space left of the right axis is
  // pushed back to it, over the guide, rather than cut off by it.
  assert.deepEqual(soldGraphTipBox({ ...phone, x: 100, tipWidth: 280 }), { side: 'is-start', width: 280, left: 55 });
  // Exactly at half the panel is still the start side, as tipSide has always decided.
  assert.equal(soldGraphTipBox({ ...desk, x: 600, tipWidth: 120 }).side, 'is-start');
  assert.equal(soldGraphTipBox({ ...desk, x: 600, tipWidth: 120, gap: 0 }).left, 600);

  for (const { width } of [phone, desk]) {
    const from = pad.l;
    const to = width - pad.r;
    const span = to - from;
    for (const x of [from, (from + to) / 2, to]) {
      for (const tipWidth of [120, span * 0.8, span, span * 2]) {
        const box = soldGraphTipBox({ x, width, tipWidth, pad });
        assert.equal(box.side, x > width / 2 ? 'is-end' : 'is-start', `side of ${x} in ${width}`);
        // Its width is its content up to what the plot can hold: never the space
        // between the guide and an edge, and never wider than what it has to show.
        assert.equal(box.width, Math.min(tipWidth, span), `width of ${tipWidth} in ${width}`);
        assert.ok(box.left >= from && box.left + box.width <= to, `${box.left}+${box.width} inside ${from}..${to}`);
      }
    }
  }

  assert.equal(soldGraphTipBox({ x: null, width: 375, tipWidth: 100, pad }), null);
  assert.equal(soldGraphTipBox(), null);
});

test('sold y-axis is five 1–2–2.5–5 steps sized to the data, never under tens', () => {
  assert.deepEqual(soldGraphScale(22).ticks, [0, 10, 20, 30, 40, 50]);
  assert.equal(soldGraphScale(50).max, 50);
  assert.deepEqual(soldGraphScale(51).ticks, [0, 20, 40, 60, 80, 100]);
  assert.deepEqual(soldGraphScale(220).ticks, [0, 50, 100, 150, 200, 250]);
  assert.deepEqual(soldGraphScale(633).ticks, [0, 200, 400, 600, 800, 1000]);
  assert.deepEqual(soldGraphScale(2500).ticks, [0, 500, 1000, 1500, 2000, 2500]);
  assert.deepEqual(soldGraphScale(2501).ticks, [0, 1000, 2000, 3000, 4000, 5000]);
  assert.equal(soldGraphScale(0).max, 50);
});

test('the axis follows the data: the highest value always sits in the upper half', () => {
  // 7,000 PKN used to land on a 0–50k axis and read as a flat line on the floor.
  assert.deepEqual(soldGraphScale(7000).ticks, [0, 2000, 4000, 6000, 8000, 10000]);
  // Above the 0–50 floor (the smallest axis, kept so a 22 PKN card is not drawn on a 0–25 one).
  for (const max of [51, 99, 101, 260, 999, 5001, 7000, 12000, 26000, 50001, 90000, 400000, 1234567]) {
    const scale = soldGraphScale(max);
    assert.ok(scale.max >= max, `${max} fits under ${scale.max}`);
    assert.ok(max / scale.max >= 0.5, `${max} uses at least half of a 0–${scale.max} axis`);
  }
});

test('large values keep round ticks: 0–100k by 20k, 0–125k by 25k', () => {
  assert.deepEqual(soldGraphScale(50000).ticks, [0, 10000, 20000, 30000, 40000, 50000]);
  assert.deepEqual(soldGraphScale(50001).ticks, [0, 20000, 40000, 60000, 80000, 100000]);
  assert.deepEqual(soldGraphScale(60794).ticks, [0, 20000, 40000, 60000, 80000, 100000]);
  assert.deepEqual(soldGraphScale(125000).ticks, [0, 25000, 50000, 75000, 100000, 125000]);
  assert.deepEqual(soldGraphScale(125001).ticks, [0, 50000, 100000, 150000, 200000, 250000]);
  assert.equal(formatSoldAxisTick(25000), '25k');
  assert.equal(formatSoldAxisTick(75000), '75k');
  assert.equal(formatSoldAxisTick(125000), '125k');
});

test('22 PKN sits mid-band on a 0–50 axis, not on the floor', () => {
  const y = soldGraphY(22, 50, 20, 120);
  assert.ok(y < 20 + 120 - 1);
  assert.equal(Math.round(y), 87);
  assert.equal(soldGraphY(0, 50, 20, 120), 140);
  assert.equal(soldGraphY(50, 50, 20, 120), 20);
  assert.equal(formatSoldAxisTick(5000), '5000');
  assert.equal(formatSoldAxisTick(100000), '100k');
});

test('a local-currency axis can step in cents, and its ticks are clean decimals', () => {
  // 45 PKN is 1.69 DKK: a 0–2.5 axis by 0.5, not the PKN floor of 0–50.
  assert.deepEqual(soldGraphScale(1.69, { minStep: 0.01 }).ticks, [0, 0.5, 1, 1.5, 2, 2.5]);
  assert.deepEqual(soldGraphScale(0.21, { minStep: 0.01 }).ticks, [0, 0.05, 0.1, 0.15, 0.2, 0.25]);
  assert.deepEqual(soldGraphScale(0.03, { minStep: 0.01 }).ticks, [0, 0.01, 0.02, 0.03, 0.04, 0.05]);
  assert.deepEqual(soldGraphScale(37.5, { minStep: 0.01 }).ticks, [0, 10, 20, 30, 40, 50]);
  for (const max of [0.06, 0.3, 0.74, 1.69, 9.99, 12.4, 180]) {
    const scale = soldGraphScale(max, { minStep: 0.01 });
    assert.ok(scale.max >= max && max / scale.max >= 0.5, `${max} on 0–${scale.max}`);
  }
  // The PKN axis is unchanged without the option.
  assert.deepEqual(soldGraphScale(22).ticks, [0, 10, 20, 30, 40, 50]);
  assert.equal(formatSoldAxisTick(0.5), '0.5');
  assert.equal(formatSoldAxisTick(0.05), '0.05');
  assert.equal(formatSoldAxisTick(1.2), '1.2');
  // A top under one unit is a real ceiling, not rounded up to 1.
  assert.equal(soldGraphY(0.25, 0.25, 20, 120), 20);
  assert.equal(Math.round(soldGraphY(0.125, 0.25, 20, 120)), 80);
});

test('sold-day labels follow the viewer locale, not MM/DD', () => {
  assert.equal(formatSoldDay('2026-09-03', 'en-US'), '09/03');
  assert.equal(formatSoldDay('2026-09-03', 'en-GB'), '03/09');
  assert.equal(formatSoldDay('2026-09-03', 'it-IT'), '03/09');
  assert.equal(formatSoldDay('2026-09-06', 'it-IT'), '06/09');
});

test('long or year-crossing windows put the two-digit year on the dates', () => {
  // A 90-day window inside one year stays day and month.
  assert.equal(soldGraphSpansYears(soldGraphDayMs('2026-06-01'), soldGraphDayMs('2026-08-30')), false);
  // 366 days: the year joins both axis labels and the tooltip date.
  assert.equal(soldGraphSpansYears(soldGraphDayMs('2025-11-16'), soldGraphDayMs('2026-11-17')), true);
  // 30 days across New Year: the first and last day are in different years.
  assert.equal(soldGraphSpansYears(soldGraphDayMs('2026-12-20'), soldGraphDayMs('2027-01-18')), true);
  // Exactly 300 days apart is still short; one day more is not.
  assert.equal(soldGraphSpansYears(soldGraphDayMs('2026-01-20'), soldGraphDayMs('2026-11-16')), false);
  assert.equal(soldGraphSpansYears(soldGraphDayMs('2026-01-19'), soldGraphDayMs('2026-11-16')), true);
  assert.equal(soldGraphSpansYears(NaN, soldGraphDayMs('2026-11-16')), false);
  // The locale keeps its own order and separators, with or without the year.
  assert.equal(formatSoldDayWithYear('2026-09-03', 'en-US', true), '09/03/26');
  assert.equal(formatSoldDayWithYear('2026-09-03', 'it-IT', true), '03/09/26');
  assert.equal(formatSoldDayWithYear('2026-09-03', 'en-GB', false), '03/09');
  assert.equal(formatSoldDayWithYear('2026-09-03', 'en-US', false), formatSoldDay('2026-09-03', 'en-US'));
  assert.equal(formatSoldDayWithYear('nonsense', 'en-US', true), '');
});

test('plot padding leaves room for unstretched axis labels', () => {
  assert.ok(SOLD_GRAPH_PAD.l >= 40);
  assert.ok(SOLD_GRAPH_PAD.r >= 36);
  assert.ok(SOLD_GRAPH_PAD.t >= 52);
  assert.ok(SOLD_GRAPH_PAD.b >= 20);
});

test('sold graph tone follows the selected condition', () => {
  assert.equal(soldGraphTone(''), 'all');
  assert.equal(soldGraphTone('NM'), 'nm');
  assert.equal(soldGraphTone('SP'), 'sp');
  assert.equal(soldGraphTone('MP'), 'mp');
  assert.equal(soldGraphTone('PL'), 'pl');
  assert.equal(soldGraphTone('Poor'), 'poor');
});

test('sold condition labels use full names in the graph dropdown', () => {
  assert.equal(soldConditionLabel(''), 'All');
  assert.equal(soldConditionLabel('NM'), 'Near Mint');
  assert.equal(soldConditionLabel('SP'), 'Slightly Played');
  assert.equal(soldConditionLabel('MP'), 'Moderately Played');
  assert.equal(soldConditionLabel('PL'), 'Played');
  assert.equal(soldLanguageLabel('IT'), 'Italiano');
  assert.equal(soldLanguageLabel('en'), 'English');
  assert.equal(soldLanguageLabel(''), 'All');
  assert.equal(soldFlagLabel('firstEdition', ''), 'All');
  assert.equal(soldFlagLabel('firstEdition', '1'), '1st');
  assert.equal(soldFlagLabel('firstEdition', '0'), 'Unl');
  assert.equal(soldFlagLabel('reverse', true), 'Rev');
  assert.equal(soldFlagLabel('graded', false), 'Raw');
});

test('a sold graph filter with one key shows that key, not All', () => {
  assert.equal(soldFilterShowsAll(['EN']), false);
  assert.equal(soldFilterShowsAll(['EN', 'IT']), true);
  assert.equal(soldFilterValue(['EN'], ''), 'EN');
  assert.equal(soldFilterValue(['EN', 'IT'], ''), '');
  assert.equal(soldFilterValue([false], '', soldFlagQueryValue), '0');
  assert.equal(soldFilterValue([false, true], '', soldFlagQueryValue), '');
  assert.equal(soldFilterValue(['MP', 'Poor'], 'NM'), '');
  assert.equal(soldFilterValue(['MP', 'Poor'], 'MP'), 'MP');
});

test('sold graph unit count sums copies sold, not listing events', () => {
  assert.equal(
    soldUnitCount([
      { soldQty: 8, sampleCount: 2 },
      { soldQty: 4, sampleCount: 3 },
    ]),
    12,
  );
  assert.equal(soldUnitCount([{ listings: 3 }, { sampleCount: 2 }]), 5);
  assert.equal(formatSoldSampleCount(1), '1 unit');
  assert.equal(formatSoldSampleCount(128), '128 units');
});

test('a range window clips the days it covers, and no range clips nothing', () => {
  const bounds = soldGraphRangeBounds({ key: '1m', from: '2026-10-17', to: '2026-11-16' });
  assert.deepEqual(bounds, { key: '1m', from: '2026-10-17', to: '2026-11-16' });
  const days = [
    { day: '2026-11-16', medianPkn: 300 },
    { day: '2026-10-17', medianPkn: 320 },
    { day: '2026-10-16', medianPkn: 330 },
    { day: '2026-11-17', medianPkn: 290 },
  ];
  // Outside the window is not drawn; inside it is oldest first.
  assert.deepEqual(soldGraphRangeDays(days, bounds).map((row) => row.day), ['2026-10-17', '2026-11-16']);
  assert.equal(soldGraphRangeBounds(undefined), null);
  assert.equal(soldGraphRangeBounds({ key: '3m' }), null);
  assert.equal(soldGraphRangeBounds({ from: '2026-10-17', to: 'not a day' }), null);
  // Without a range the series is passed through untouched, as today's graph.
  assert.deepEqual(soldGraphRangeDays(days, null), days);
  assert.deepEqual(soldGraphRangeDays([{ day: 'nope' }, null], null), []);
});

test('the drawn window is the range clipped to the visible days', () => {
  const bounds = { from: '2026-10-17', to: '2026-11-16' };
  const days = [{ day: '2026-10-17' }, { day: '2026-11-01' }];
  assert.deepEqual(
    soldGraphDateWindow(days, bounds),
    { start: soldGraphDayMs('2026-10-17'), end: soldGraphDayMs('2026-11-01') },
  );
  // A range that covers everything still starts and ends where the data does.
  const wide = soldGraphDateWindow([{ day: '2024-03-01' }, { day: '2026-11-10' }], { from: '2024-02-08', to: '2026-11-16' });
  assert.deepEqual(wide, { start: soldGraphDayMs('2024-03-01'), end: soldGraphDayMs('2026-11-10') });
  // One day, or no range at all: the window is the series itself.
  assert.deepEqual(soldGraphDateWindow([{ day: '2026-01-05' }], null), { start: soldGraphDayMs('2026-01-05'), end: soldGraphDayMs('2026-01-05') });
  assert.equal(soldGraphDateWindow([], null), null);
});

test('a source line breaks where its own days are further apart than its gap', () => {
  const days = [
    { day: '2026-11-01', pkn: 100 },
    { day: '2026-11-02', pkn: 110 },
    { day: '2026-11-12', pkn: 120 },
    { day: '2026-11-13', pkn: 130 },
  ];
  // Exactly the gap is still one price move; one day more is a hole.
  assert.deepEqual(soldGraphGapSegments(days, 10).segments.map((run) => run.length), [4]);
  assert.deepEqual(soldGraphGapSegments(days, 10).bridges, []);
  const nine = soldGraphGapSegments(days, 9);
  assert.deepEqual(nine.segments.map((run) => run.map((row) => row.day)), [['2026-11-01', '2026-11-02'], ['2026-11-12', '2026-11-13']]);
  assert.deepEqual(nine.bridges, [[days[1], days[2]]]);
  // A line that starts and ends at its own first and last day: no edge carry.
  assert.equal(nine.segments[0][0].day, '2026-11-01');
  assert.equal(nine.segments[1][1].day, '2026-11-13');
  assert.deepEqual(soldGraphGapSegments([], 3), { segments: [], bridges: [] });
  assert.deepEqual(soldGraphGapSegments([{ day: 'oops' }], 3), { segments: [], bridges: [] });
});

test('a source reads its nearest day inside the gap, its weekly one backwards', () => {
  const days = [
    { day: '2026-11-01', value: 100 },
    { day: '2026-11-05', value: 120 },
    { day: '2026-11-20', value: 90 },
  ];
  assert.equal(soldGraphNearDay(days, '2026-11-07', 3)?.value, 120);
  assert.equal(soldGraphNearDay(days, '2026-11-07', 1), null);
  assert.equal(soldGraphNearDay(days, '2026-11-12', 10)?.value, 120);
  assert.equal(soldGraphNearDay(days, '2026-11-14', 10)?.value, 90);
  assert.equal(soldGraphNearDay(days, 'nonsense', 99), null);
  assert.equal(soldGraphDayOnOrBefore(days, '2026-11-19')?.value, 120);
  assert.equal(soldGraphDayOnOrBefore(days, '2026-11-20')?.value, 90);
  assert.equal(soldGraphDayOnOrBefore(days, '2026-10-31'), null);
});

test('the hover names every visible series, capped at six rows', () => {
  const sold = { key: 'picked', label: 'NM · EN', kind: 'sold', picked: true, days: [{ day: '2026-11-10', value: 300 }] };
  const tp = {
    key: 'tcgplayer', label: 'TCGplayer', kind: 'source', gapDays: 10,
    days: [{ day: '2026-11-08', value: 280 }, { day: '2026-11-12', value: 290 }],
  };
  const cm = { key: 'cardmarket', label: 'Cardmarket', kind: 'source', carry: 'onOrBefore', gapDays: 99, days: [{ day: '2026-11-09', value: 260 }] };
  const now = { key: 'pokoin_now', label: 'Pokoin now', kind: 'now', value: 275 };
  const options = { formatValue: (value) => `${value} PKN`, formatDay: (iso) => iso.slice(5), endDay: '2026-11-11' };
  const today = soldGraphHoverRows([sold, tp, cm, now], '2026-11-11', options);
  assert.deepEqual(today.rows.map((row) => [row.label, row.text, row.value]), [
    ['NM · EN', 'no sale', null],
    ['TCGplayer', '290 PKN', 290],
    ['Cardmarket', '260 PKN', 260],
    ['Pokoin now', '275 PKN', 275],
  ]);
  assert.equal(today.more, 0);
  // Before Cardmarket has any trend: say where it starts. Pokoin now is today only.
  const early = soldGraphHoverRows([sold, tp, cm, now], '2026-11-05', options);
  assert.deepEqual(early.rows.map((row) => row.text), ['no sale', '280 PKN', 'from 11-09', 'no data']);
  const eight = soldGraphHoverRows([
    sold, tp, cm, now,
    { key: 'x1', label: 'SP', kind: 'sold', days: [] },
    { key: 'x2', label: 'PL', kind: 'sold', days: [] },
    { key: 'x3', label: 'Poor', kind: 'sold', days: [] },
    { key: 'x4', label: 'IT', kind: 'sold', days: [] },
  ], '2026-11-10', options);
  assert.equal(eight.rows.length, SOLD_GRAPH_TIP_ROWS);
  assert.equal(eight.more, 2);
  assert.deepEqual(eight.rows.map((row) => row.label), ['NM · EN', 'TCGplayer', 'Cardmarket', 'Pokoin now', 'SP', 'PL']);
  assert.equal(soldGraphHoverRows([], '2026-11-10').rows.length, 0);
});

test('every tooltip row is the visitor currency, a small amount included', () => {
  // The buyer rule the desk prices with answers what a visitor would pay: with a
  // PKN balance that covers the price it has no local part at all. A graph row is
  // a quote, so it reads in the visitor's currency either way, and a sub-cent one
  // keeps the desk's small-amount format (1 PKN is 0.0375 DKK, not 0.00).
  const covered = (pricePkn, currency) => buyerPriceParts({
    pricePkn, currency, balancePkn: 500, sellerAcceptsPkn: true, pinned: '',
  });
  const signedOut = (pricePkn, currency) => buyerPriceParts({
    pricePkn, currency, balancePkn: null, sellerAcceptsPkn: true, pinned: '',
  });
  const rows = [];
  for (const [pkn, dkk, eur, whole] of [
    [4, '0.15 DKK', '€0.02', '4 PKN'],
    [1, '0.0375 DKK', '€0.005', '1 PKN'],
    [20, '0.75 DKK', '€0.1', '20 PKN'],
    [114.41, '4.28 DKK', '€0.57', '114 PKN'],
  ]) {
    for (const [currency, label] of [['DKK', dkk], ['EUR', eur]]) {
      const row = soldGraphRowPrice(pkn, covered(pkn, currency), currency);
      assert.equal(row, label, `${pkn} PKN covered, ${currency}`);
      // The PKN amount joins in brackets only where that rule already shows both.
      assert.equal(soldGraphRowPrice(pkn, signedOut(pkn, currency), currency), `${label} (${whole})`, `${pkn} PKN signed out, ${currency}`);
      rows.push(row);
    }
  }
  for (const row of rows) {
    assert.doesNotMatch(row, /^0(\.0+)?\s*(DKK|USD)$|€0\.00$/, `a positive price never prints zero: ${row}`);
    assert.doesNotMatch(row, /^[0-9.]+ PKN$/, `a row is never bare PKN: ${row}`);
  }
  // A PKN visitor and an amount with no rate do read bare PKN, whole as the rows
  // always round it; the pending currency stays the empty the desk holds with.
  assert.equal(soldGraphRowPrice(114.41, covered(114.41, 'PKN'), 'PKN'), '114 PKN');
  assert.equal(soldGraphRowPrice(4, { local: '', pkn: '' }, ''), '4 PKN');
  assert.equal(soldGraphRowPrice(1000, { local: '', pkn: '' }, 'GBP'), '1000 PKN');
  assert.equal(soldGraphRowPrice(4, { local: '', pkn: '', pending: true }, ''), '');
});

test('a day with one sale never sets the sold axis on its own', () => {
  // Victini 030/162 IT: the facet sells at 22-48 PKN and one pulled 3.10 EUR
  // listing lands as a 620 PKN single-sample day, 30x the rest of the line.
  const line = [
    { value: 22, sampleCount: 3 },
    { value: 24, sampleCount: 2 },
    { value: 40, sampleCount: 4 },
    { value: 48, sampleCount: 2 },
    { value: 620, sampleCount: 1 },
  ].map((point) => ({ ...point, line: 'sold' }));
  assert.equal(soldGraphAxisExtent(line), 48);
  assert.equal(soldGraphScale(soldGraphAxisExtent(line)).max, 50);
  // The same day with two sales is a market day like any other.
  const counted = line.map((point) => (point.sampleCount === 1 ? { ...point, sampleCount: 2 } : point));
  assert.equal(soldGraphAxisExtent(counted), 620);
  // A single sample within three times the median of its line holds the axis too.
  assert.equal(soldGraphAxisExtent([
    { value: 100, sampleCount: 2, line: 'a' },
    { value: 200, sampleCount: 1, line: 'a' },
  ]), 200);
  // A line with nothing to compare against keeps its point.
  assert.equal(soldGraphAxisExtent([{ value: 620, sampleCount: 1, line: 'alone' }]), 620);
  // A live-source day quotes no sample count and always sets the ceiling.
  assert.equal(soldGraphAxisExtent([
    { value: 900, line: 'tcgplayer' },
    { value: 20, sampleCount: 5, line: 'sold' },
  ]), 900);
  // Series share one axis: an ignored day of one line cannot stretch it for the
  // other, and neither can the one cardmarket day this range has of it.
  assert.equal(soldGraphAxisExtent([...line, { value: 300, sampleCount: 6, line: 'cardmarket' }]), 48);
});

test('a line the range plots once is measured against the rest of the plot', () => {
  // What the live API said on 2026-12-02 for one card's 3-month window: Pokoin had
  // a single listing on a single day (2026-09-05) at 489,235 PKN while the sources
  // priced all the time sat between 30,238 and 81,172. The axis ran to 100,000 and
  // every real line lay flat along its bottom.
  const tcgplayer = [30_238, 32_500, 38_100, 45_851].map((value) => ({ value, line: 'tcgplayer' }));
  const cardtrader = [33_980, 41_200, 50_128].map((value) => ({ value, line: 'cardtrader' }));
  const cardmarket = [42_476, 63_900, 81_172].map((value) => ({ value, line: 'cardmarket' }));
  const pokoin = [{ value: 489_235, line: 'pokoin' }];
  const list = [...tcgplayer, ...cardtrader, ...cardmarket, ...pokoin];
  // One day is too short for the line to judge itself with, so the plot judges it.
  assert.equal(soldGraphAxisExtent(list), 81_172);
  const scale = soldGraphScale(soldGraphAxisExtent(list), { minStep: 10 });
  assert.equal(scale.max, 100_000);
  // It is drawn against that axis and says so, and the tooltip quotes its own price.
  const flags = soldGraphOffScale(list.map((point) => point.value), scale.max);
  assert.deepEqual(flags.filter((flag) => flag.offScale), [{ value: 489_235, offScale: true }]);
});

test('a short line is not judged by one or two days of the rest', () => {
  // One day against one day only says which lone day is higher, not which of them
  // is a listing that left the market: the Pokoin day keeps the axis it sized
  // before the plot could judge a short line at all.
  assert.equal(soldGraphAxisExtent([
    { value: 489_235, line: 'pokoin' },
    { value: 30_000, line: 'tcgplayer' },
  ]), 489_235);
  // Two days to judge by are still not a market: their median would cut the
  // Pokoin day out of the extent, and nothing here says which side is the outlier.
  const two = [28_000, 32_000].map((value) => ({ value, line: 'tcgplayer' }));
  assert.equal(soldGraphAxisExtent([{ value: 489_235, line: 'pokoin' }, ...two]), 489_235);
});

test('three days of the rest of the plot are enough to judge a short line', () => {
  // The same Pokoin day over a source that answered on three days: now the plot
  // holds a median, and a lone 489,235 against 28,000-45,000 is the listing that
  // does not size the axis.
  const three = [28_000, 32_000, 45_000].map((value) => ({ value, line: 'tcgplayer' }));
  const list = [{ value: 489_235, line: 'pokoin' }, ...three];
  assert.equal(soldGraphAxisExtent(list), 45_000);
  assert.deepEqual(soldGraphOffScale(list.map((point) => point.value), 50_000)
    .filter((flag) => flag.offScale), [{ value: 489_235, offScale: true }]);
});

test('two plotted days are still not a market of their own', () => {
  // The same Pokoin listings answering on two days: 44,000 PKN, which the sold
  // series agrees with, and the 489,235 one. Two days carry no median, so the plot
  // measures both and only the day it cannot back leaves the extent.
  const sold = [31_000, 39_000, 47_000].map((value) => ({ value, sampleCount: 3, line: 'sold' }));
  const pokoin = [
    { value: 489_235, line: 'pokoin' },
    { value: 44_000, line: 'pokoin' },
  ];
  const list = [...sold, ...pokoin];
  assert.equal(soldGraphAxisExtent(list), 47_000);
  const scale = soldGraphScale(soldGraphAxisExtent(list), { minStep: 10 });
  assert.equal(scale.max, 50_000);
  assert.deepEqual(soldGraphOffScale(list.map((point) => point.value), scale.max)
    .filter((flag) => flag.offScale), [{ value: 489_235, offScale: true }]);
});

test('a short day the rest of the plot agrees with still sizes the axis', () => {
  // Pokoin priced this card on two days, at 1,000 and 4,000 PKN, over a sold series
  // at 2,800-3,400. Against its own single other day 4,000 read as a listing 4x
  // over the line and came off the axis, while every other line backs it: 3x the
  // plot's median is 9,600, so the short line keeps the point and the height.
  const sold = [2_800, 3_200, 3_400].map((value) => ({ value, sampleCount: 4, line: 'sold' }));
  const pokoin = [
    { value: 1_000, sampleCount: 1, line: 'pokoin' },
    { value: 4_000, sampleCount: 1, line: 'pokoin' },
  ];
  assert.equal(soldGraphAxisExtent([...pokoin, ...sold]), 4_000);
  // The other direction is not this rule's business: a short day *under* the plot
  // is no outlier, and the axis still starts at zero with that line along it.
  const low = [
    { value: 100, sampleCount: 1, line: 'pokoin' },
    ...[30_000, 40_000, 50_000].map((value) => ({ value, line: 'cardtrader' })),
  ];
  assert.equal(soldGraphAxisExtent(low), 50_000);
});

test('a short line with nothing else on the plot keeps its points', () => {
  // One day in the range and no other source answered at all: that day is the whole
  // picture, so it sizes the axis instead of being ignored for having no witness.
  assert.equal(soldGraphAxisExtent([{ value: 489_235, line: 'pokoin' }]), 489_235);
  // Two days of it and the comparison is the one this line always had: a lone
  // single-sample day over three times its own other day stays out of the extent.
  assert.equal(soldGraphAxisExtent([
    { value: 489_235, sampleCount: 1, line: 'pokoin' },
    { value: 30_000, sampleCount: 2, line: 'pokoin' },
  ]), 30_000);
});

test('a line that reached the plot with no days leaves nothing to judge by', () => {
  // The Pokoin source answered on no day inside this range — the graph builds its
  // points from what survives the range and the client-side drop — so the line
  // contributes nothing to compare with, and the one TCGplayer day stands alone.
  // Today's offer is a point with no line of its own: one against one.
  assert.equal(soldGraphAxisExtent([
    { value: 900, line: 'tcgplayer' },
    { value: 20 },
  ]), 900);
  assert.equal(soldGraphAxisExtent([{ value: 900, line: 'tcgplayer' }]), 900);
});

test('a line with three points keeps the comparison it has', () => {
  // Once a line has a median of its own the other lines do not enter it: this sold
  // series sells at 100-140 with one 12,000 single-sample day, and the source
  // sitting at 8,900-9,600 would back that day if the line were shorter.
  const sold = [
    { value: 100, sampleCount: 3, line: 'sold' },
    { value: 120, sampleCount: 2, line: 'sold' },
    { value: 140, sampleCount: 2, line: 'sold' },
    { value: 12_000, sampleCount: 1, line: 'sold' },
  ];
  const tcgplayer = [8_900, 9_200, 9_600].map((value) => ({ value, line: 'tcgplayer' }));
  const list = [...sold, ...tcgplayer];
  assert.equal(soldGraphAxisExtent(list), 9_600);
  assert.equal(soldGraphScale(soldGraphAxisExtent(list), { minStep: 10 }).max, 10_000);
});

test('a line the visitor turned off takes no part in that median', () => {
  // The graph builds the axis from the lines it draws — a key turned off in the
  // legend is not in them — so a hidden line neither sizes the axis nor stands
  // behind one. Here it would have: counted, its 300,000s lift the plot's median
  // until the lone 489,235 Pokoin day is inside three times it and owns the axis.
  const cardtrader = [38_000, 41_000, 44_000].map((value) => ({ value, line: 'cardtrader' }));
  const pokoin = [{ value: 489_235, line: 'pokoin' }];
  const visible = [...cardtrader, ...pokoin];
  assert.equal(soldGraphAxisExtent(visible), 44_000);
  const hidden = [290_000, 300_000, 310_000].map((value) => ({ value, line: 'cardmarket' }));
  assert.equal(soldGraphAxisExtent([...visible, ...hidden]), 489_235);
});

test('a point over the sold axis is reported off scale, not pinned to its top', () => {
  // The axis stops at 48 PKN and ignores the 620 PKN single-sample day, so that day
  // is drawn against an axis whose top is 50. `soldGraphY` clamps it to the top edge,
  // which is a lie unless the point says it is off scale and is drawn as such.
  const line = [
    { value: 40, sampleCount: 5 },
    { value: 44, sampleCount: 2 },
    { value: 48, sampleCount: 2 },
    { value: 620, sampleCount: 1 },
  ].map((point) => ({ ...point, line: 'sold' }));
  const scale = soldGraphScale(soldGraphAxisExtent(line), { minStep: 10 });
  assert.equal(scale.max, 50);
  assert.deepEqual(soldGraphOffScale(line, scale.max), [
    { value: 40, offScale: false },
    { value: 44, offScale: false },
    { value: 48, offScale: false },
    { value: 620, offScale: true },
  ]);
  // Both points really do land on the same pixel: the flag is the only thing that
  // tells them apart, and the tooltip goes on quoting 620 PKN.
  assert.equal(soldGraphY(620, scale.max, 68, 300), 68);
  assert.equal(soldGraphY(50, scale.max, 68, 300), 68);
  // Bare numbers are points too, a point exactly at the top is on scale, and an
  // empty or missing list is nothing to draw.
  assert.deepEqual(soldGraphOffScale([10, 80], 50), [
    { value: 10, offScale: false },
    { value: 80, offScale: true },
  ]);
  assert.equal(soldGraphOffScale([{ value: 50 }], 50)[0].offScale, false);
  assert.deepEqual(soldGraphOffScale([], 50), []);
  assert.deepEqual(soldGraphOffScale(undefined, 50), []);
});
