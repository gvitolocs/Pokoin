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
    # count) and a 7d-vs-prior-7d sold trend. The trend math and the stamp are
    # pure; the SQL fields are asserted as text so no database is needed.

    # TREND_MIN_DAYS distinct positive sale days, flat at `value`.
    @staticmethod
    def days(value, n=None):
        n = rails.TREND_MIN_DAYS if n is None else n
        return [value] * n

    def test_trend_min_days_is_five_in_each_window(self):
        # The approved rule: 5 distinct positive days in EACH 7-day window.
        self.assertEqual(rails.TREND_MIN_DAYS, 5)
        self.assertEqual(rails.TREND_WINDOW_DAYS, 7)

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
        self.assertIsNone(rails.sold_trend_pct([0, "x", 20, 21, 22], self.days(10)))

    def test_sold_trend_pct_no_positive_baseline_is_none(self):
        self.assertIsNone(rails.sold_trend_pct(self.days(20), [0, 0, 0, 0, 0]))

    def test_sold_trend_carries_its_own_day_counts(self):
        # The evidence travels with the percentage, so a consumer can re-check the
        # rule instead of trusting whoever stamped the payload.
        trend = rails.sold_trend(self.days(20, 6), self.days(10, 5))
        self.assertEqual(trend, {"pct": 100.0, "recentDays": 6, "baselineDays": 5})
        self.assertIsNone(rails.sold_trend(self.days(20, 4), self.days(10, 9)))

    def test_sold_trend_map_buckets_by_window(self):
        # today = 20 Jan: the recent window is 14-20 Jan, the baseline 7-13 Jan.
        today = datetime(2026, 1, 20, tzinfo=timezone.utc).date()
        rows = (
            [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 20} for d in range(16, 21)]
            + [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 10} for d in range(8, 13)]
            + [
                # B: 4 recent days and no baseline days at all -> too thin, no entry.
                {"card_id": "B", "day": f"2026-01-{d:02d}", "median_pkn": 30}
                for d in range(17, 21)
            ]
        )
        self.assertEqual(
            rails.sold_trend_map(rows, today=today),
            {"A": {"pct": 100.0, "recentDays": rails.TREND_MIN_DAYS, "baselineDays": rails.TREND_MIN_DAYS}},
        )
        self.assertNotIn("B", rails.sold_trend_map(rows, today=today))

    def test_sold_trend_map_counts_distinct_days_not_rows(self):
        # A duplicated row for one day is one sale day, so it cannot fake the minimum.
        today = datetime(2026, 1, 20, tzinfo=timezone.utc).date()
        rows = (
            [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 20} for d in (16, 17, 18, 18, 19, 19)]
            + [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 10} for d in range(8, 13)]
        )
        self.assertEqual(rails.sold_trend_map(rows, today=today), {})

    def test_sold_trend_map_anchors_on_latest_day_when_today_absent(self):
        # No explicit today: the latest observed sale day anchors the windows.
        rows = (
            [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 20} for d in range(9, 16)]
            + [{"card_id": "A", "day": f"2026-01-{d:02d}", "median_pkn": 10} for d in range(2, 8)]
        )
        self.assertEqual(
            rails.sold_trend_map(rows),
            {"A": {"pct": 100.0, "recentDays": 7, "baselineDays": 6}},
        )

    def test_sold_trend_map_empty_is_empty(self):
        self.assertEqual(rails.sold_trend_map([]), {})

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
        # "9" is already queried (no quote) so this stays hermetic — no psql subprocess.
        rails._QUOTE_CACHE["done"] = {"42", "9"}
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
            rails._QUOTE_CACHE.clear()

    def _seed_cache(self, mapping):
        rails._TREND_CACHE.clear()
        rails._TREND_CACHE["map"] = {
            cid: {"pct": pct, "recentDays": rails.TREND_MIN_DAYS, "baselineDays": rails.TREND_MIN_DAYS}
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
        # The percentage never travels without the evidence that earned it.
        self._seed_cache({"42": -8.5})
        try:
            cards = [{"card_id": "42", "id": "42"}]
            rails.stamp_trend(cards)
            self.assertEqual(cards[0]["trendRecentDays"], rails.TREND_MIN_DAYS)
            self.assertEqual(cards[0]["trendBaselineDays"], rails.TREND_MIN_DAYS)
        finally:
            rails._TREND_CACHE.clear()

    def test_stamp_trend_clears_an_obsolete_figure(self):
        # A card stamped by an older, looser rule loses that figure on republish:
        # the tile must show nothing rather than last release's percentage.
        self._seed_cache({})
        try:
            cards = [{"card_id": "9", "id": "9", "trendPct": 12.5, "trendRecentDays": 2,
                      "trend_baseline_days": 3}]
            rails.stamp_trend(cards)
            for key in ("trendPct", "trendRecentDays", "trendBaselineDays", "trend_baseline_days"):
                self.assertNotIn(key, cards[0])
        finally:
            rails._TREND_CACHE.clear()

    def test_tiles_from_cards_and_rail_carry_the_trend(self):
        self._seed_cache({"7": -3.0})
        try:
            tiles = rails.tiles_from_cards([{"card_id": "7", "id": "7", "name": "Pikachu"}])
            self.assertEqual(tiles[0]["payload"]["trendPct"], -3.0)
            one_rail = rails.rail("spotlight", [{"card_id": "7", "id": "7"}])
            self.assertEqual(one_rail["cards"][0]["trendPct"], -3.0)
        finally:
            rails._TREND_CACHE.clear()


if __name__ == "__main__":
    unittest.main()
