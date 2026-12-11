#!/usr/bin/env python3
import io
import json
import unittest
from contextlib import redirect_stderr
from datetime import datetime, timedelta, timezone
from importlib.machinery import SourceFileLoader
from pathlib import Path

rails = SourceFileLoader(
    "sync_marketplace_rails",
    str(Path(__file__).with_name("sync-marketplace-rails.py")),
).load_module()


def _refuse_database(sql="", *_args, **_kwargs):
    raise AssertionError(
        "a test reached the database: replace rails.psql_json_lines in this test "
        f"(sql starts: {str(sql)[:60]})"
    )


# Fail-closed guard: psql_json_lines is the only place sync-marketplace-rails.py
# starts a subprocess. No test may reach it without installing its own stand-in.
rails.psql_json_lines = _refuse_database


FIXTURE_SET_ALIASES = (
    "storm emeralda",
    "storm emeralda (japanese)",
    "m6",
    "japanese storm emeralda",
)
FIXTURE_SET_NEEDLES = ("storm emeralda",)
FIXTURE_CURATED = (
    {"name": "Mega Rayquaza ex", "number": "113/076", "note": "MUR / Gold"},
    {"name": "Mega Rayquaza ex", "number": "110/076", "note": "SAR"},
    {"name": "Raikou ex", "number": "108/076", "note": "SAR"},
    {"name": "Mega Rayquaza ex", "number": "095/076", "note": "SR"},
    {"name": "Zinnia's Trust", "number": "112/076", "note": "SAR"},
    {"name": "Kyogre", "number": "080/076", "note": "AR"},
    {"name": "Mega Golisopod ex", "number": "107/076", "note": "SAR"},
    {"name": "Kecleon", "number": "088/076", "note": "AR"},
    {"name": "Mega Golurk ex", "number": "109/076", "note": "SAR"},
    {"name": "Groudon", "number": "084/076", "note": "AR"},
    {"name": "Aarune", "number": "111/076", "note": "SAR"},
    {"name": "Growlithe", "number": "078/076", "note": "AR"},
    {"name": "Zinnia's Trust", "number": "102/076", "note": "SR"},
    {"name": "Talonflame ex", "number": "096/076", "note": "SR"},
    {"name": "Raikou ex", "number": "092/076", "note": "SR"},
    {"name": "Emcee's Hype", "number": "100/076", "note": "SR"},
    {"name": "Aarune", "number": "101/076", "note": "SR"},
    {"name": "Mega Malamar ex", "number": "094/076", "note": "SR"},
    {"name": "Altaria", "number": "087/076", "note": "AR"},
    {"name": "Azurill", "number": "086/076", "note": "AR"},
)


def card(card_id, name, number, set_name="Storm Emeralda"):
    return {
        "id": str(card_id),
        "card_id": str(card_id),
        "name": name,
        "number": number,
        "card_number": number,
        "set": set_name,
        "set_name": set_name,
    }


class CuratedNewCardsTests(unittest.TestCase):
    def test_curated_list_is_twenty_and_keeps_duplicate_names(self):
        names = [spec["name"] for spec in FIXTURE_CURATED]
        self.assertEqual(len(FIXTURE_CURATED), 20)
        self.assertEqual(len(FIXTURE_CURATED), rails.NEW_CARDS_LIMIT)
        self.assertGreater(names.count("Mega Rayquaza ex"), 1)
        self.assertGreater(names.count("Raikou ex"), 1)
        self.assertGreater(names.count("Zinnia's Trust"), 1)
        self.assertGreater(names.count("Aarune"), 1)

    def test_order_survives_database_sort_and_keeps_name_variants(self):
        pool = [
            card(20, "Azurill", "Illustration Rare | 086/076"),
            card(1, "Mega Rayquaza ex", "Gold Secret Rare | 113/076"),
            card(4, "Mega Rayquaza ex", "Full-Art | 095/076"),
            card(2, "Mega Rayquaza ex", "Special Illustration Rare | 110/076"),
            card(3, "Raikou ex", "Special Illustration Rare | 108/076"),
            card(99, "Combee", "006/076"),
            card(5, "Zinnia's Trust", "Special Illustration Rare | 112/076"),
        ]
        matched, missing = rails.pick_curated_cards(
            pool,
            FIXTURE_CURATED[:5],
            set_aliases=FIXTURE_SET_ALIASES,
            set_needles=FIXTURE_SET_NEEDLES,
        )
        self.assertEqual(
            [item["id"] for item in matched],
            ["1", "2", "3", "4", "5"],
        )
        self.assertEqual([item["name"] for item in matched[:4]], [
            "Mega Rayquaza ex",
            "Mega Rayquaza ex",
            "Raikou ex",
            "Mega Rayquaza ex",
        ])
        self.assertFalse(any(item["name"] == "Combee" for item in matched))
        self.assertEqual(missing, [])

    def test_set_aliases_and_padded_collector_numbers(self):
        pool = [
            card(8, "Growlithe", "78/76", "M6"),
            card(1, "Mega Rayquaza ex", "113 / 076", "Japanese Storm Emeralda"),
        ]
        matched, missing = rails.pick_curated_cards(
            pool,
            (
                {"name": "Mega Rayquaza ex", "number": "113/076"},
                {"name": "Growlithe", "number": "078/076"},
            ),
            set_aliases=FIXTURE_SET_ALIASES,
            set_needles=FIXTURE_SET_NEEDLES,
        )
        self.assertEqual([item["id"] for item in matched], ["1", "8"])
        self.assertEqual(missing, [])

    def test_missing_spec_is_reported_and_not_substituted(self):
        pool = [
            card(2, "Mega Rayquaza ex", "Special Illustration Rare | 110/076"),
            card(110, "Wrong Name", "Gold Secret Rare | 113/076"),
        ]
        buf = io.StringIO()
        with redirect_stderr(buf):
            matched, missing = rails.pick_curated_cards(
                pool,
                FIXTURE_CURATED[:2],
                set_aliases=FIXTURE_SET_ALIASES,
                set_needles=FIXTURE_SET_NEEDLES,
            )
        self.assertEqual([item["id"] for item in matched], ["2"])
        self.assertEqual(missing[0]["number"], "113/076")
        log = buf.getvalue()
        self.assertIn("Mega Rayquaza ex — 113/076", log)
        self.assertIn("not substituted", log)
        self.assertNotIn("110", [item["id"] for item in matched if item["name"] == "Wrong Name"])


class FeaturedThirtiethTests(unittest.TestCase):
    def test_limit_is_thirty(self):
        self.assertEqual(rails.FEATURED_LIMIT, 30)

    def test_daily_seed_is_utc_calendar_day(self):
        self.assertEqual(
            rails.featured_day_seed(datetime(2026, 9, 13, 23, 0, tzinfo=timezone.utc)),
            "2026-09-13",
        )

    def test_same_seed_keeps_order_and_duplicate_names(self):
        pool = [
            card(1, "Pikachu", "001/103", "30th Celebration JP"),
            card(2, "Pikachu", "041/103", "30th Celebration JP"),
            card(3, "Umbreon", "091/128", "30th Celebration"),
            card(4, "Mudkip", "009/30th-P", "30th Anniversary Celebration: First Partner Illustration Collection"),
            card(5, "Basic Fire Energy", "412506", "30th Celebration JP"),
            card(6, "30th Celebration JP Display Frame", "", "30th Celebration JP"),
            card(7, "Combee", "006/076", "Storm Emeralda"),
            card(8, "Magnetic Display frame", "First Partner Special Illustration Card Set Vol. 1", "30th Anniversary Celebration: First Partner Illustration Collection"),
        ]
        first = rails.pick_featured_cards(pool, 30, seed="2026-09-13")
        second = rails.pick_featured_cards(pool, 30, seed="2026-09-13")
        self.assertEqual([item["id"] for item in first], [item["id"] for item in second])
        self.assertEqual(len(first), 4)
        self.assertEqual({item["id"] for item in first}, {"1", "2", "3", "4"})
        self.assertEqual([item["name"] for item in first].count("Pikachu"), 2)

    def test_tile_sql_copies_candidate_artist(self):
        self.assertIn("coalesce(c.artist, '') AS artist", rails.TILE_SQL)
        self.assertIn("coalesce(c.illustrator, '') AS illustrator", rails.TILE_SQL)
        self.assertNotIn("marketplace_blueprint_artists", rails.TILE_SQL)

    def test_different_days_can_reshuffle(self):
        pool = [card(i, f"Card {i}", f"{i:03d}/103", "30th Celebration JP") for i in range(1, 21)]
        a = [item["id"] for item in rails.pick_featured_cards(pool, 30, seed="2026-09-13")]
        b = [item["id"] for item in rails.pick_featured_cards(pool, 30, seed="2026-09-14")]
        self.assertNotEqual(a, b)


class ConfiguredNewSetTests(unittest.TestCase):
    def test_override_and_collector_order(self):
        self.assertEqual(rails.NEW_CARDS_SET, 'Delta Reign')
        rows = [card(3, 'Raikou', '121', 'Delta Reign'), card(1, 'Meowscarada', '014', 'Delta Reign'), card(2, 'Raikou', '033', 'Delta Reign')]
        # The daily shuffle picks the order; the rail still takes `limit` rows and
        # keeps two printings of one Pokémon name side by side.
        picked = rails.pick_new_set_cards(rows, 2, seed='2026-11-18:new_cards')
        self.assertEqual([c['id'] for c in picked], ['3', '1'])
        self.assertEqual([c['name'] for c in picked], ['Raikou', 'Meowscarada'])


def set_pool(count, above_common_every=0, set_name="Delta Reign", start=1):
    """Printings numbered from `start`; every `above_common_every`-th of the
    group is a Rare, `above_common_every=1` makes the whole group a Rare."""
    rows = []
    for offset in range(count):
        at = start + offset
        number = f"{at:03d}/103"
        if above_common_every and (offset + 1) % above_common_every == 0:
            number = f"Rare | {at:03d}/103"
        rows.append(card(at, f"Card {at}", number, set_name))
    return rows


def rares(count, start=100):
    return set_pool(count, 1, start=start)


class NewCardsDailyShuffleTests(unittest.TestCase):
    DAY = "2026-11-18"

    def rail(self, pool, limit=20, day=None, rail_id=None):
        seed = rails.rail_day_seed(rail_id or rails.NEW_CARDS_RAIL_ID, day or self.DAY)
        return [c["id"] for c in rails.pick_new_set_cards(pool, limit, seed=seed)]

    def test_seed_is_the_utc_calendar_day_and_the_rail(self):
        self.assertEqual(rails.NEW_CARDS_RAIL_ID, "new_cards")
        self.assertEqual(
            rails.utc_day(datetime(2026, 11, 18, 23, 59, tzinfo=timezone.utc)),
            "2026-11-18",
        )
        self.assertEqual(
            rails.utc_day(datetime(2026, 11, 18, 1, 30, tzinfo=timezone(timedelta(hours=2)))),
            "2026-11-17",
        )
        self.assertEqual(
            rails.rail_day_seed(rails.NEW_CARDS_RAIL_ID, self.DAY),
            "2026-11-18:new_cards",
        )

    def test_same_day_repeats_next_day_reshuffles(self):
        pool = set_pool(30, 3)
        today = self.rail(pool)
        self.assertEqual(len(today), 20)
        self.assertEqual(today, self.rail(pool))
        self.assertNotEqual(today, self.rail(pool, day="2026-11-19"))

    def test_the_rail_id_keeps_rails_apart(self):
        pool = set_pool(30, 3)
        self.assertNotEqual(self.rail(pool), self.rail(pool, rail_id="featured"))

    def test_shuffle_is_a_permutation(self):
        pool = set_pool(40, 4)
        self.assertEqual(sorted(self.rail(pool, 1_000)), sorted(c["id"] for c in pool))
        head = self.rail(pool)
        self.assertEqual(len(head), 20)
        self.assertEqual(len(set(head)), 20)

    def test_empty_and_single_card_pools(self):
        self.assertEqual(self.rail([]), [])
        self.assertEqual(self.rail(None), [])
        self.assertEqual(self.rail(set_pool(1)), ["1"])

    def test_pool_row_order_does_not_move_the_rail(self):
        # The pool query caps the set without an order of its own; the rail must
        # not shift when Postgres hands the same printings back in another order.
        pool = set_pool(30, 3)
        self.assertEqual(self.rail(pool), self.rail(list(reversed(pool))))

    def test_rail_is_not_the_first_numbers_of_the_set(self):
        numbers = {int(c["number"].split("/")[0]) for c in rails.pick_new_set_cards(
            set_pool(100), 20, seed=rails.rail_day_seed(rails.NEW_CARDS_RAIL_ID, self.DAY)
        )}
        self.assertNotEqual(numbers, set(range(1, 21)))

    def test_name_variants_stay_separate(self):
        pool = [
            card(1, "Pikachu", "025/103", "Delta Reign"),
            card(2, "Pikachu", "091/103", "Delta Reign"),
            card(3, "Raichu", "026/103", "Delta Reign"),
        ]
        picked = rails.pick_new_set_cards(pool, 20, seed=rails.rail_day_seed(
            rails.NEW_CARDS_RAIL_ID, self.DAY
        ))
        self.assertEqual([c["name"] for c in picked].count("Pikachu"), 2)


class NewCardsRaritySpacingTests(unittest.TestCase):
    @staticmethod
    def labels(cards):
        return [rails.rarity_key(item) for item in cards]

    def test_rarity_label_reads_the_number_prefix(self):
        prefixed = card(1, "Mega Rayquaza ex", "Gold Secret Rare | 113/076")
        self.assertEqual(rails.rarity_label(prefixed), "Gold Secret Rare")
        self.assertTrue(rails.is_above_common(prefixed))
        self.assertFalse(rails.is_above_common(card(2, "Heracross", "Common | 001/103")))
        self.assertFalse(rails.is_above_common(card(3, "Heracross", "001/103")))
        self.assertTrue(rails.is_above_common({**card(4, "Haunter", "055/103"), "rarity": "Uncommon"}))

    def test_two_of_one_rarity_max_while_another_is_left(self):
        out = self.labels(rails.space_rarities(set_pool(12) + rares(5)))
        self.assertEqual(len(out), 17)
        for index in range(len(out) - 2):
            self.assertFalse(
                out[index] == out[index + 1] == out[index + 2],
                f"three {out[index]!r} side by side at {index}: {out}",
            )

    def test_one_in_three_of_the_first_twelve_above_common(self):
        pool = set_pool(60) + rares(6)
        out = rails.space_rarities(pool)
        above = sum(1 for item in out[:12] if rails.is_above_common(item))
        self.assertGreaterEqual(above, 4)
        rail = rails.pick_new_set_cards(
            pool, 20, seed=rails.rail_day_seed(rails.NEW_CARDS_RAIL_ID, "2026-11-18")
        )
        self.assertGreaterEqual(sum(1 for item in rail[:12] if rails.is_above_common(item)), 4)

    def test_quota_stops_at_what_the_pool_has(self):
        out = rails.space_rarities(set_pool(20) + rares(2))
        above = [item for item in out[:12] if rails.is_above_common(item)]
        self.assertEqual(len(above), 2)

    def test_single_rarity_pool_keeps_the_shuffle(self):
        pool = set_pool(25)
        self.assertEqual(rails.space_rarities(pool), pool)
        self.assertEqual(rails.space_rarities([]), [])

    def test_generic_rarity_spellings_are_one_group(self):
        # "" from a bare collector number, "Common |" prefixed by CardTrader and
        # the generic "Card" column are the same shelf for spacing.
        for row in (
            card(1, "Heracross", "001/103"),
            {**card(2, "Surskit", "002/103"), "rarity": "Common"},
            {**card(3, "Masquerain", "003/103"), "rarity": "Card"},
            card(4, "Cacnea", "Common | 004/103"),
        ):
            self.assertEqual(rails.rarity_key(row), rails.COMMON_RARITY_KEY)
        self.assertEqual(rails.rarity_key(card(5, "Garchomp", "Rare | 005/103")), "rare")

    def test_a_run_of_commons_breaks_on_the_group_not_the_spelling(self):
        commons = [
            card(1, "Heracross", "001/103"),
            card(2, "Surskit", "002/103"),
            {**card(3, "Masquerain", "003/103"), "rarity": "Common"},
            {**card(4, "Cacnea", "004/103"), "rarity": "Common"},
            {**card(5, "Cacturne", "005/103"), "rarity": "Card"},
            {**card(6, "Combee", "006/103"), "rarity": "Card"},
        ]
        out = self.labels(rails.space_rarities(commons + rares(3)))
        self.assertEqual(len(out), 9)
        for index in range(len(out) - 2):
            self.assertFalse(
                out[index] == out[index + 1] == out[index + 2],
                f"three commons side by side at {index}: {out}",
            )

    def test_spacing_is_a_permutation(self):
        pool = set_pool(30, 3)
        out = rails.space_rarities(pool)
        self.assertEqual(
            sorted(c["id"] for c in out),
            sorted(c["id"] for c in pool),
        )


class StockQuoteTilePayloadTests(unittest.TestCase):
    # PH-C051: the tile payload carries ask count, bid (highest open buy offer +
    # count) and a 30d-vs-prior-30d sold trend measured per language near mint, or
    # over every condition and language when no near-mint month qualifies.
    # The trend math and the stamp are pure; the SQL fields are asserted as text so
    # no database is needed.

    # TREND_MIN_DAYS distinct positive sale days, flat at `value`.
    @staticmethod
    def days(value, n=None):
        n = rails.TREND_MIN_DAYS if n is None else n
        return [value] * n

    def test_trend_rule_constants_are_monthly_near_mint(self):
        # The approved rule: TREND_MIN_DAYS distinct positive near-mint sale days in
        # EACH 30-day window, measured per EN / JP / ZH printing.
        self.assertEqual(rails.TREND_MIN_DAYS, 2)
        self.assertEqual(rails.TREND_WINDOW_DAYS, 30)
        self.assertEqual(rails.TREND_CONDITION, "NM")
        self.assertEqual(rails.TREND_LANGUAGES, ("EN", "JP", "ZH"))
        # A card with no such market falls back to every condition and language, and
        # the facet says so — the fallback is never labelled near mint.
        self.assertEqual(rails.TREND_FALLBACK_FACET, "ALL")

    def test_sold_trend_pct_up(self):
        self.assertEqual(rails.sold_trend_pct([20, 20, 21, 22, 22], [16, 16, 17, 18, 18]), 23.53)

    def test_sold_trend_pct_down(self):
        self.assertEqual(rails.sold_trend_pct(self.days(10), self.days(20)), -50.0)

    def test_sold_trend_pct_flat_is_zero(self):
        self.assertEqual(rails.sold_trend_pct(self.days(15), self.days(15)), 0.0)

    def test_sold_trend_pct_at_the_minimum_is_enough(self):
        # Boundary: exactly TREND_MIN_DAYS positive days on both sides → a figure.
        n = rails.TREND_MIN_DAYS
        self.assertEqual(rails.sold_trend_pct(self.days(20, n), self.days(10, n)), 100.0)

    def test_sold_trend_pct_thin_window_is_none(self):
        # One day short in EITHER window is too thin: no chip, not a small chip.
        n = rails.TREND_MIN_DAYS
        self.assertIsNone(rails.sold_trend_pct(self.days(20, n - 1), self.days(10, n)))
        self.assertIsNone(rails.sold_trend_pct(self.days(20, n), self.days(10, n - 1)))
        self.assertIsNone(rails.sold_trend_pct([20], [10, 10]))
        self.assertIsNone(rails.sold_trend_pct([], []))

    def test_sold_trend_pct_filters_nonpositive_and_junk(self):
        # 0, negatives and non-numerics drop out before the window is counted, and a
        # dropped value is a day that never happened — so it cannot reach the minimum.
        self.assertEqual(
            rails.sold_trend_pct([0, "x", 20, 20, 21, 22, 22], [-5, 16, 16, 17, 18, 18]), 23.53
        )
        self.assertIsNone(rails.sold_trend_pct([0, "x", 20], self.days(10)))

    def test_sold_trend_pct_no_positive_baseline_is_none(self):
        self.assertIsNone(rails.sold_trend_pct(self.days(20), [0, 0, 0, 0, 0]))

    def test_sold_trend_carries_its_own_day_counts(self):
        # The evidence travels with the percentage, so a consumer can re-check the
        # rule instead of trusting whoever stamped the payload.
        trend = rails.sold_trend(self.days(20, 6), self.days(10, 5))
        self.assertEqual(trend, {"pct": 100.0, "recentDays": 6, "baselineDays": 5})
        self.assertIsNone(rails.sold_trend(self.days(20, 1), self.days(10, 9)))

    ANCHOR = datetime(2026, 1, 31, tzinfo=timezone.utc).date()

    # One sold row: card, language, `offset` days before the anchor, median `value`.
    # `scope` is omitted so a row built here is the shape the pre-fallback read had.
    @staticmethod
    def sold_row(cid, offset, value, language="EN", *, anchor=None, scope=None):
        anchor = StockQuoteTilePayloadTests.ANCHOR if anchor is None else anchor
        row = {
            "card_id": cid,
            "language": language,
            "day": (anchor - timedelta(days=offset)).isoformat(),
            "median_pkn": value,
        }
        if scope is not None:
            row["scope"] = scope
        return row

    # `offsets` sale days in one language, flat at `value`.
    def sale_rows(self, cid, offsets, value, language="EN", *, anchor=None, scope=None):
        return [
            self.sold_row(cid, offset, value, language=language, anchor=anchor, scope=scope)
            for offset in offsets
        ]

    # The fallback scope: every condition and language pooled under the literal 'ALL'.
    def all_rows(self, cid, offsets, value):
        return self.sale_rows(cid, offsets, value, language="ALL", scope=rails.TREND_FALLBACK_FACET)

    # The recent month is offsets 0..29, the baseline month offsets 30..59.
    RECENT = (0, 1, 2, 3, 4)
    BASELINE = (30, 31, 32, 33, 34)

    def test_sold_trend_map_buckets_by_window(self):
        # A: 5 recent days against 5 baseline days; B: recent days and no baseline
        # at all, so it is too thin and gets no entry.
        rows = (
            self.sale_rows("A", self.RECENT, 20)
            + self.sale_rows("A", self.BASELINE, 10)
            + self.sale_rows("B", (0, 1, 2, 3), 30)
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 5,
                    "baselineDays": 5,
                    "language": "EN",
                    "facet": "30d:NM:EN",
                }
            },
        )

    def test_sold_trend_map_counts_distinct_days_not_rows(self):
        # Six rows on one day are ONE sale day: they cannot reach the minimum alone.
        thin = self.sale_rows("A", (0, 0, 0, 0, 0, 0), 20) + self.sale_rows("A", self.BASELINE, 10)
        self.assertEqual(rails.sold_trend_map(thin, today=self.ANCHOR), {})
        # Duplicates inside a qualifying window collapse, so the evidence stays honest.
        rows = self.sale_rows("A", (0, 0, 1, 2, 2), 20) + self.sale_rows("A", (30, 31), 10)
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR)["A"],
            {"pct": 100.0, "recentDays": 3, "baselineDays": 2, "language": "EN", "facet": "30d:NM:EN"},
        )

    def test_sold_trend_map_anchors_on_latest_day_when_today_absent(self):
        # No explicit today: the latest observed sale day anchors the windows.
        rows = self.sale_rows("A", (1, 2, 3, 4, 5, 6, 7), 20) + self.sale_rows("A", (31, 32, 33, 34, 35, 36), 10)
        self.assertEqual(
            rails.sold_trend_map(rows),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 7,
                    "baselineDays": 6,
                    "language": "EN",
                    "facet": "30d:NM:EN",
                }
            },
        )

    def test_sold_trend_map_keeps_the_language_with_more_sale_days(self):
        # JP is measured on 7 sale days, EN on 5: the chip carries JP.
        rows = (
            self.sale_rows("A", (0, 1, 2), 20)
            + self.sale_rows("A", (30, 31), 10, language="EN")
            + self.sale_rows("A", (0, 1, 2, 3), 30, language="JP")
            + self.sale_rows("A", (30, 31, 32), 15, language="JP")
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 4,
                    "baselineDays": 3,
                    "language": "JP",
                    "facet": "30d:NM:JP",
                }
            },
        )

    def test_sold_trend_map_breaks_a_language_tie_on_en(self):
        # Equal evidence: EN wins even when the JP rows arrive first, so the chip
        # does not flip between runs on row order.
        rows = (
            self.sale_rows("A", (0, 1), 30, language="JP")
            + self.sale_rows("A", (30, 31), 15, language="JP")
            + self.sale_rows("A", (0, 1), 20)
            + self.sale_rows("A", (30, 31), 10)
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR)["A"],
            {"pct": 100.0, "recentDays": 2, "baselineDays": 2, "language": "EN", "facet": "30d:NM:EN"},
        )

    def test_sold_trend_map_ignores_other_languages_and_missing_language(self):
        # An IT market, however active, is not one of the three printings the tile
        # measures; a row without a language is not either. ZH is.
        ignored = self.sale_rows("A", self.RECENT, 20, language="IT") + self.sale_rows(
            "A", self.BASELINE, 10, language="IT"
        )
        self.assertEqual(rails.sold_trend_map(ignored, today=self.ANCHOR), {})
        no_language = [
            {k: v for k, v in row.items() if k != "language"}
            for row in self.sale_rows("B", self.RECENT, 20) + self.sale_rows("B", self.BASELINE, 10)
        ]
        self.assertEqual(rails.sold_trend_map(no_language, today=self.ANCHOR), {})
        zh = self.sale_rows("C", self.RECENT, 20, language="ZH") + self.sale_rows("C", self.BASELINE, 10, language="zh")
        self.assertEqual(
            rails.sold_trend_map(zh, today=self.ANCHOR),
            {
                "C": {
                    "pct": 100.0,
                    "recentDays": 5,
                    "baselineDays": 5,
                    "language": "ZH",
                    "facet": "30d:NM:ZH",
                }
            },
        )

    def test_sold_trend_map_window_bounds(self):
        # 31 to 60 days before the anchor is the baseline month; 61 is outside.
        inside = self.sale_rows("A", (0, 1), 20) + self.sale_rows("A", (30, 59), 10)
        self.assertEqual(
            rails.sold_trend_map(inside, today=self.ANCHOR)["A"],
            {"pct": 100.0, "recentDays": 2, "baselineDays": 2, "language": "EN", "facet": "30d:NM:EN"},
        )
        # Only the 61-day row remains once the in-window baseline day is dropped:
        # a single baseline day is too thin, so no chip.
        outside = self.sale_rows("B", (0, 1), 20) + self.sale_rows("B", (60,), 10)
        self.assertEqual(rails.sold_trend_map(outside, today=self.ANCHOR), {})

    def test_sold_trend_map_empty_is_empty(self):
        self.assertEqual(rails.sold_trend_map([]), {})

    def test_sold_trend_map_falls_back_to_all_conditions(self):
        # A card that only ever traded in played conditions, in languages the chip
        # does not measure: the pooled scope carries the month instead of no chip.
        rows = self.all_rows("A", self.RECENT, 20) + self.all_rows("A", self.BASELINE, 10)
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 5,
                    "baselineDays": 5,
                    "language": None,
                    "facet": "30d:ALL",
                }
            },
        )

    def test_sold_trend_map_near_mint_beats_the_fallback(self):
        # Both scopes qualify. The near-mint figure wins whatever the day counts say,
        # so a chip that can name the printing never claims the pooled one.
        rows = (
            self.all_rows("A", range(0, 9), 5)
            + self.all_rows("A", range(30, 39), 5)
            + self.sale_rows("A", (0, 1), 20)
            + self.sale_rows("A", (30, 31), 10)
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR)["A"],
            {"pct": 100.0, "recentDays": 2, "baselineDays": 2, "language": "EN", "facet": "30d:NM:EN"},
        )

    def test_sold_trend_map_falls_back_when_near_mint_is_too_thin(self):
        # One near-mint day in the baseline month is not a measurement; the pooled
        # scope is, so the tile still carries a chip.
        rows = (
            self.sale_rows("A", (0, 1), 20)
            + self.sale_rows("A", (30,), 10)
            + self.all_rows("A", (0, 1, 2), 20)
            + self.all_rows("A", (30, 31, 32), 10)
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=self.ANCHOR),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 3,
                    "baselineDays": 3,
                    "language": None,
                    "facet": "30d:ALL",
                }
            },
        )

    def test_sold_trend_map_too_thin_in_both_scopes_gets_no_entry(self):
        rows = (
            self.sale_rows("A", (0, 1), 20)
            + self.sale_rows("A", (30,), 10)
            + self.all_rows("A", (0,), 20)
            + self.all_rows("A", (30, 31), 10)
        )
        self.assertEqual(rails.sold_trend_map(rows, today=self.ANCHOR), {})

    def test_sold_trend_map_scopes_are_not_pooled_with_near_mint(self):
        # Two days near mint and two days pooled are two measurements of two
        # different things: neither reaches TREND_MIN_DAYS by borrowing the other.
        rows = (
            self.sale_rows("A", (0, 1), 20, language="JP")
            + self.sale_rows("A", (30, 31), 10, language="JP")
            + self.all_rows("A", (0, 1), 20)
            + self.all_rows("A", (30, 31), 10)
        )
        measured = rails.sold_trend_map(rows, today=self.ANCHOR)
        self.assertEqual(measured["A"]["facet"], "30d:NM:JP")
        self.assertEqual(measured["A"]["recentDays"], 2)
        self.assertEqual(measured["A"]["baselineDays"], 2)

    def test_sold_trend_map_row_without_scope_is_near_mint(self):
        # The pre-fallback read sent no scope key at all: it keeps its old meaning,
        # and an unknown scope still measures nothing.
        unscoped = self.sale_rows("A", self.RECENT, 20) + self.sale_rows("A", self.BASELINE, 10)
        stamped = self.sale_rows("A", self.RECENT, 20, scope="NM") + self.sale_rows(
            "A", self.BASELINE, 10, scope="NM"
        )
        self.assertEqual(
            rails.sold_trend_map(unscoped, today=self.ANCHOR),
            rails.sold_trend_map(stamped, today=self.ANCHOR),
        )
        other = [
            {**row, "scope": "LP"}
            for row in self.sale_rows("B", self.RECENT, 20) + self.sale_rows("B", self.BASELINE, 10)
        ]
        self.assertEqual(rails.sold_trend_map(other, today=self.ANCHOR), {})

    def test_sold_trend_map_anchor_spans_both_scopes(self):
        # The newest row of EITHER scope anchors the windows: here only the pooled
        # sale happened on the anchor day, and the near-mint months are measured
        # against it. Anchoring on the near-mint rows alone drops a day above it and
        # leaves the chip unproven.
        rows = (
            self.all_rows("A", (0,), 15)
            + self.sale_rows("A", (2, 3), 20)
            + self.sale_rows("A", (32, 33), 10)
        )
        self.assertEqual(
            rails.sold_trend_map(rows),
            {
                "A": {
                    "pct": 100.0,
                    "recentDays": 2,
                    "baselineDays": 2,
                    "language": "EN",
                    "facet": "30d:NM:EN",
                }
            },
        )

    def test_sold_median_windows_sql_carries_both_scopes(self):
        # One statement, two scopes: the near-mint facet rows UNION the pooled
        # fallback rows, each labelled so sold_trend_map can tell them apart.
        sql = rails.sold_median_windows_sql(60)
        near_mint, _, pooled = sql.partition("UNION ALL")
        self.assertIn("UNION ALL", sql)
        self.assertIn("'NM' AS scope", near_mint)
        self.assertIn("'ALL' AS scope", pooled)
        self.assertIn("'ALL' AS language", pooled)
        # The fallback is every condition and every language, so it filters neither;
        # a graded / reverse / first-edition sale is still not a comparable sale.
        self.assertNotIn("d.condition", pooled)
        self.assertNotIn("d.language", pooled)
        self.assertIn("NOT coalesce(d.graded, false)", pooled)
        self.assertIn("NOT coalesce(d.reverse, false)", pooled)
        self.assertIn("NOT coalesce(d.first_edition, false)", pooled)
        self.assertIn("GROUP BY c.card_id, d.observed_day", pooled)
        # ...and the near-mint half keeps measuring one printing.
        self.assertIn("upper(btrim(d.condition)) = 'NM'", near_mint)
        self.assertIn("upper(btrim(d.language)) IN ('EN','JP','ZH')", near_mint)
        self.assertEqual(sql.count("percentile_cont(0.5)"), 2)
        self.assertEqual(sql.count("c.product_type = 'card'"), 2)

    def test_sold_median_windows_sql_carries_the_facet_filters(self):
        sql = rails.sold_median_windows_sql(60)
        self.assertIn("upper(btrim(d.condition)) = 'NM'", sql)
        self.assertIn("upper(btrim(d.language)) IN ('EN','JP','ZH')", sql)
        self.assertIn("NOT coalesce(d.graded, false)", sql)
        self.assertIn("NOT coalesce(d.reverse, false)", sql)
        self.assertIn("NOT coalesce(d.first_edition, false)", sql)
        self.assertIn("upper(btrim(d.language)) AS language", sql)
        self.assertIn("GROUP BY c.card_id, upper(btrim(d.language)), d.observed_day", sql)
        self.assertIn("SET statement_timeout = '40s'", sql)
        self.assertIn("- (60 - 1)", sql)
        self.assertIn("c.item_kind = 'single'", sql)
        self.assertIn("c.product_type = 'card'", sql)
        self.assertIn("d.median_pkn > 0", sql)

    def test_sold_median_windows_read_defaults_to_two_months(self):
        # The read covers both 30-day windows and keeps its own statement budget.
        seen = []
        rails.psql_json_lines = lambda sql, timeout=45, required=False: (seen.append((sql, timeout)), [])[1]
        try:
            self.assertEqual(rails.psql_sold_median_windows(), [])
        finally:
            rails.psql_json_lines = _refuse_database
        sql, timeout = seen[0]
        self.assertEqual(timeout, 60)
        self.assertIn("- (60 - 1)", sql)
        self.assertEqual(sql, rails.sold_median_windows_sql(60))

    def test_tile_sql_carries_the_offer_count_and_median(self):
        # The concrete ask/bid listing now comes from the shared view, not inline
        # TILE_SQL subqueries; the tile query still carries the count + median.
        sql = rails.TILE_SQL
        self.assertIn('AS "cardtraderEligibleListingCount"', sql)
        self.assertIn('w.median_sold_eur AS "medianSoldEur"', sql)
        self.assertNotIn('AS "bidPkn"', sql)
        self.assertNotIn("marketplace_buy_orders", sql)

    def test_tile_quote_function_sql_defines_the_shared_ask_bid(self):
        sql = Path("scripts/sql/151_marketplace_tile_quote.sql").read_text(encoding="utf-8")
        # PH-C051 N2a/N2: a card-id-filtered FUNCTION, not a view. The filter is a BARE
        # `card_id = any (p_card_ids)` (no `is null` disjunction — that is not an index
        # condition in a non-inlined function and would seq-scan), applied inside the
        # scan before any ranking/count, so it pushes into the partial index.
        self.assertIn("create or replace function public.marketplace_tile_quote", sql)
        self.assertNotIn("create or replace view", sql)
        self.assertIn("p_card_ids text[]", sql)
        self.assertNotIn("p_card_ids is null or", sql)
        self.assertIn("where l.card_id = any (p_card_ids)", sql)
        self.assertIn("where b.card_id = any (p_card_ids)", sql)
        self.assertIn("card_id = any (p_card_ids)", sql)
        # The cheapest available listing over ALL facets (the D1 rule), with its facet,
        # matching GET /api/marketplace-listings for a buyer exactly.
        self.assertIn("status = 'active'", sql)
        self.assertIn("not l.graded", sql)
        self.assertIn("l.quantity_available > 0", sql)
        self.assertIn("l.price_pkn > 0", sql)
        # PH-C051 N3: the SQL mirrors the client cartAddable exclusion exactly.
        self.assertIn("not l.reserve_available", sql)
        self.assertIn("l.source not in ('cardtrader_live', 'cardtrader')", sql)
        # Cross-game: a card-scoped buyer read already spans every game
        # (read_sql's game clause only applies with neither id nor cardId), so
        # the function must NOT restrict to pokemon — a non-Pokémon tile gets a quote.
        self.assertNotIn("marketplace_game = 'pokemon'", sql)
        self.assertNotIn("'pokemon') = 'pokemon'", sql)
        self.assertIn("order by l.price_pkn asc, l.updated_at desc nulls last", sql)
        self.assertIn("ask_listing_id", sql)
        self.assertIn("ask_condition", sql)
        # best open buy offer + its facet + count.
        self.assertIn("marketplace_buy_orders", sql)
        self.assertIn("marketplace_buy_order_fills", sql)
        self.assertIn("('active', 'sold_out')", sql)
        self.assertIn("bid_condition", sql)
        self.assertIn("as bids", sql)
        self.assertIn("as offers", sql)
        # PH-C051 N2a: the count is a window over one scan, not a second-read CTE.
        self.assertNotIn("group by card_id", sql)
        self.assertNotIn("from available", sql)
        # The ask scan reuses the existing partial index; only the buy index is new.
        self.assertIn("marketplace_user_listings_card_active_idx", sql)
        self.assertIn("create index if not exists marketplace_tile_quote_buys_idx", sql)
        # scripts/check-migrations.sh rule (c): the header a new migration needs.
        head = "\n".join(sql.splitlines()[:10])
        self.assertIn("-- db: writer", head)
        self.assertIn("-- phase: expand", head)
        # Rule (g): a new numbered migration is undoable — the revert drops the function.
        revert_path = Path("scripts/sql-reverts/151_marketplace_tile_quote.revert.sql")
        self.assertTrue(revert_path.exists())
        revert = revert_path.read_text(encoding="utf-8")
        self.assertIn("drop function if exists public.marketplace_tile_quote(text[])", revert)
        self.assertNotIn("drop view", revert)

    def test_rails_stamp_passes_ids_never_null(self):
        # PH-C051 N2: the whole-catalogue NULL call is gone — the nightly stamp passes
        # the ids it is stamping, so the read is a bounded index scan on each side.
        src = Path("scripts/sync-marketplace-rails.py").read_text(encoding="utf-8")
        self.assertNotIn("marketplace_tile_quote(NULL::text[])", src)
        self.assertIn("public.marketplace_tile_quote({sql_text_array(ids)})", src)
        # The array literal is built only from ids in the public-card-id alphabet.
        self.assertIn("def sql_text_array", src)
        self.assertIn("_SAFE_CARD_ID", src)
        self.assertIn("'{}'::text[]", src)
        # stamp_quote threads the cards' own ids into the (now id-taking) map.
        self.assertIn("ids = [str(card.get(\"card_id\") or card.get(\"id\")", src)
        self.assertIn("tile_quote_map(ids)", src)
        # sql_text_array keeps a safe id and drops one carrying SQL punctuation.
        self.assertEqual(rails.sql_text_array(["42", "mtg:9a_b"]), "ARRAY['42','mtg:9a_b']::text[]")
        self.assertEqual(rails.sql_text_array(["42", "x'); DROP TABLE t;--"]), "ARRAY['42']::text[]")
        self.assertEqual(rails.sql_text_array([]), "'{}'::text[]")

    def test_quote_row_to_payload_maps_snake_to_camel(self):
        row = {
            "card_id": "42",
            "ask_listing_id": "L1",
            "ask_price_pkn": "6.5000",
            "ask_condition": "ex",
            "ask_language": "de",
            "offers": 12,
            "bid_pkn": "9",
            "bid_condition": "NM",
            "bid_language": "EN",
            "bids": 3,
        }
        payload = rails.quote_row_to_payload(row)
        self.assertEqual(payload["askListingId"], "L1")
        self.assertEqual(payload["askPricePkn"], 6.5)
        self.assertEqual(payload["askCondition"], "ex")
        self.assertEqual(payload["offers"], 12)
        self.assertEqual(payload["bidPkn"], 9.0)
        self.assertEqual(payload["bids"], 3)

    def test_quote_number_drops_zero_negative_and_junk(self):
        self.assertIsNone(rails._quote_number(0))
        self.assertIsNone(rails._quote_number(-3))
        self.assertIsNone(rails._quote_number(None))
        self.assertIsNone(rails._quote_number("x"))
        self.assertEqual(rails._quote_number("4.006"), 4.01)

    def test_apply_quote_writes_every_key_or_leaves_card_alone(self):
        card = {"card_id": "7"}
        rails.apply_quote(card, {"askListingId": "a", "askPricePkn": 4, "offers": 2,
                                 "bidPkn": 9, "bids": 1, "askCondition": "NM",
                                 "askLanguage": "EN", "bidCondition": "", "bidLanguage": ""})
        self.assertEqual(card["askListingId"], "a")
        self.assertEqual(card["askPricePkn"], 4)
        self.assertEqual(card["bids"], 1)
        untouched = {"card_id": "8"}
        self.assertEqual(rails.apply_quote(untouched, None), {"card_id": "8"})

    def test_stamp_quote_keys_on_card_id_and_tiles_carry_it(self):
        rails._QUOTE_CACHE.clear()
        rails._QUOTE_CACHE["map"] = {"42": {
            "askListingId": "L1", "askPricePkn": 6.5, "askCondition": "EX",
            "askLanguage": "DE", "offers": 12, "bidPkn": 9.0,
            "bidCondition": "NM", "bidLanguage": "EN", "bids": 3,
        }}
        # "9" is already queried (no quote) so the quote read stays off the database.
        rails._QUOTE_CACHE["done"] = {"42", "9"}
        # tiles_from_cards/rail still stamp the trend, whose read this test wants empty.
        rails.psql_json_lines = lambda sql, timeout=45, required=False: []
        try:
            cards = [{"card_id": "42", "id": "42"}, {"card_id": "9", "id": "9"}]
            rails.stamp_quote(cards)
            self.assertEqual(cards[0]["askListingId"], "L1")
            self.assertEqual(cards[0]["askCondition"], "EX")
            self.assertNotIn("askListingId", cards[1])
            tiles = rails.tiles_from_cards([{"card_id": "42", "id": "42", "name": "Pikachu"}])
            self.assertEqual(tiles[0]["payload"]["askPricePkn"], 6.5)
            one_rail = rails.rail("spotlight", [{"card_id": "42", "id": "42"}])
            self.assertEqual(one_rail["cards"][0]["bidPkn"], 9.0)
        finally:
            rails.psql_json_lines = _refuse_database
            rails._QUOTE_CACHE.clear()

    def _seed_cache(self, mapping):
        rails._TREND_CACHE.clear()
        rails._TREND_CACHE["map"] = {
            cid: {
                "pct": pct,
                "recentDays": rails.TREND_MIN_DAYS,
                "baselineDays": rails.TREND_MIN_DAYS,
                "language": "EN",
                "facet": "30d:NM:EN",
            }
            for cid, pct in mapping.items()
        }

    def test_stamp_trend_keys_on_card_id(self):
        self._seed_cache({"42": 5.0})
        try:
            cards = [{"card_id": "42", "id": "42"}, {"card_id": "9", "id": "9"}]
            rails.stamp_trend(cards)
            self.assertEqual(cards[0]["trendPct"], 5.0)
            self.assertNotIn("trendPct", cards[1])
        finally:
            rails._TREND_CACHE.clear()

    def test_stamp_trend_carries_the_day_counts(self):
        # The percentage never travels without the evidence that earned it, and the
        # evidence names the facet it was measured on.
        self._seed_cache({"42": -8.5})
        try:
            cards = [{"card_id": "42", "id": "42"}]
            rails.stamp_trend(cards)
            self.assertEqual(cards[0]["trendRecentDays"], rails.TREND_MIN_DAYS)
            self.assertEqual(cards[0]["trendBaselineDays"], rails.TREND_MIN_DAYS)
            self.assertEqual(cards[0]["trendFacet"], "30d:NM:EN")
        finally:
            rails._TREND_CACHE.clear()

    def test_stamp_trend_writes_the_fallback_facet(self):
        # The stamp is the same shape for the fallback: it carries the scope the
        # figure was measured on, so the tile can say "All" instead of "NM EN".
        rails._TREND_CACHE.clear()
        rails._TREND_CACHE["map"] = {
            "42": {
                "pct": 12.5,
                "recentDays": 6,
                "baselineDays": 5,
                "language": None,
                "facet": "30d:ALL",
            }
        }
        try:
            cards = [{"card_id": "42", "id": "42"}]
            rails.stamp_trend(cards)
            self.assertEqual(cards[0]["trendFacet"], "30d:ALL")
            self.assertEqual(cards[0]["trendPct"], 12.5)
            self.assertEqual(cards[0]["trendRecentDays"], 6)
            self.assertEqual(cards[0]["trendBaselineDays"], 5)
        finally:
            rails._TREND_CACHE.clear()

    def test_stamp_trend_clears_an_obsolete_figure(self):
        # A card stamped by an older, looser rule loses that figure on republish:
        # the tile must show nothing rather than last release's percentage.
        self._seed_cache({})
        try:
            cards = [{"card_id": "9", "id": "9", "trendPct": 12.5, "trendRecentDays": 2,
                      "trendFacet": "blend", "trend_facet": "facet", "trend_baseline_days": 3}]
            rails.stamp_trend(cards)
            for key in ("trendPct", "trendRecentDays", "trendBaselineDays", "trendFacet",
                        "trend_facet", "trend_baseline_days"):
                self.assertNotIn(key, cards[0])
        finally:
            rails._TREND_CACHE.clear()

    def test_tiles_from_cards_and_rail_carry_the_trend(self):
        self._seed_cache({"7": -3.0})
        # tiles_from_cards/rail also stamp the quote, whose read this test wants empty.
        rails.psql_json_lines = lambda sql, timeout=45, required=False: []
        try:
            tiles = rails.tiles_from_cards([{"card_id": "7", "id": "7", "name": "Pikachu"}])
            self.assertEqual(tiles[0]["payload"]["trendPct"], -3.0)
            one_rail = rails.rail("spotlight", [{"card_id": "7", "id": "7"}])
            self.assertEqual(one_rail["cards"][0]["trendPct"], -3.0)
        finally:
            rails.psql_json_lines = _refuse_database
            rails._TREND_CACHE.clear()


class DatabaseGuardTests(unittest.TestCase):
    def test_psql_json_lines_outside_a_stand_in_raises(self):
        # The module installs a fail-closed guard over rails.psql_json_lines, so a
        # test that forgets its own stand-in cannot start a docker/psql subprocess.
        with self.assertRaises(AssertionError) as ctx:
            rails.psql_json_lines("select 1")
        self.assertIn("reached the database", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
