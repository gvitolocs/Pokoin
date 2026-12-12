#!/usr/bin/env python3
"""Daily report/notification regressions; no network or real imports."""
import contextlib
import importlib.util
import io
import json
import os
import pathlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = pathlib.Path(__file__).parent
spec = importlib.util.spec_from_file_location("daily_notify", SCRIPTS / "cardtrader-daily-notify.py")
notify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notify)
START = "2026-10-01T23:00:10Z"
FRESH = {"state": "fresh", "dumpDay": "2026-10-01", "sourceTimestamp": "2026-10-02T02:27:50+00:00", "printings": 62125}
STAGES = dict.fromkeys(["preflight", "catalog", "pictures", "picture-sync", "artwork", "search", "dump"], 0)
# The 16 game databases the catalogue stage goes through; the run of 2026-12-03 was killed
# after the first 14, so pokoin_vanguard and pokoin_yugioh were never reached.
CATALOG_DATABASES = ["pokoin_marketplace", "pokoin_cyberpunk", "pokoin_digimon", "pokoin_dragon_ball_super",
                     "pokoin_flesh_and_blood", "pokoin_gundam", "pokoin_lorcana", "pokoin_magic",
                     "pokoin_one_piece", "pokoin_palworld", "pokoin_riftbound", "pokoin_sorcery",
                     "pokoin_star_wars", "pokoin_union_arena", "pokoin_vanguard", "pokoin_yugioh"]


class DailySummaryTest(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.root = pathlib.Path(self.folder.name) / "2026-10-01"
        self.root.mkdir()
        self.listing = {
            "startedAt": "2026-10-01T23:19:04Z", "finishedAt": "2026-10-02T04:04:48Z",
            "totalExpansions": 3383, "completed": 3383, "listings": 20325458, "errors": [],
        }
        self.write_reports()

    def write_reports(self, errors=None):
        (self.root / "listing-dump-status.json").write_text(json.dumps(self.listing))
        (self.root / "status.json").write_text(json.dumps({"errors": errors or []}))

    def summary(self, code=0, stages=None, analytics=None):
        return notify.build_summary(self.root, START, code, stages or STAGES, analytics or FRESH)

    def test_complete_dump_and_fresh_price_writer_are_reported_separately(self):
        result = self.summary()
        self.assertEqual(result["status"], "complete")
        self.assertTrue(result["rawDumpComplete"])
        self.assertIn("3383/3383 expansions, 20325458 listings", result["message"])
        self.assertIn("source refresh 2026-10-02T02:27:50+00:00, dump bucket 2026-10-01", result["message"])

    def test_other_game_catalogue_failure_does_not_hide_successful_price_dump(self):
        self.write_reports([{"database": "pokoin_dragon_ball_super", "error": "Unfetched expansions: 1"}])
        result = self.summary(1, {**STAGES, "catalog": 1})
        self.assertEqual(result["status"], "partial")
        self.assertIn("Raw listing dump complete", result["message"])
        self.assertIn("price analytics: fresh", result["message"])
        self.assertIn("Failed stages: catalog", result["message"])
        self.assertIn("Catalogue failures: pokoin_dragon_ball_super", result["message"])

    def test_preflight_failure_is_named_without_hiding_successful_dump(self):
        result = self.summary(1, {**STAGES, "preflight": 1})
        self.assertEqual(result["status"], "partial")
        self.assertTrue(result["rawDumpComplete"])
        self.assertIn("Failed stages: preflight.", result["message"])

    def test_dump_stopped_at_deadline_is_reported_as_failed(self):
        self.listing.update({"completed": 1200, "stoppedAtDeadline": True, "maxSeconds": 36000})
        self.write_reports()
        result = self.summary(1, {**STAGES, "dump": 75})
        self.assertEqual(result["status"], "failed")
        self.assertFalse(result["rawDumpComplete"])
        self.assertIn("stopped at its 10.0 h deadline after 1200/3383 expansions", result["message"])
        self.assertIn("Failed stages: dump", result["message"])

    def test_deferred_new_expansions_are_listed_without_failing_the_catalogue(self):
        (self.root / "status.json").write_text(json.dumps({"errors": [], "deferred": [
            {"database": "pokoin_flesh_and_blood",
             "expansions": [{"id": 4908, "name": "Outbreak", "error": "HTTPError: 404"}]}]}))
        result = self.summary()
        self.assertEqual(result["status"], "complete")
        self.assertIn("deferred to the next run (CardTrader export not ready): pokoin_flesh_and_blood 4908.",
                      result["message"])
        self.assertNotIn("Catalogue failures", result["message"])

    def write_catalog(self, **report):
        (self.root / "status.json").write_text(json.dumps(report))

    DRIFT_KINDS = ("missing", "gone", "set", "name", "number", "identity")

    def drift(self, examples=None, **counts):
        examples = examples or {}
        return {kind: {"count": counts.get(kind, 0), "examples": examples.get(kind, [])}
                for kind in self.DRIFT_KINDS}

    def game(self, database, **check):
        return {"database": database, "check": check}

    def summary_with(self, games, **report):
        self.write_catalog(games=games, **report)
        return self.summary()

    def check_line(self, message, prefix):
        """The whole line, so a doubled full stop cannot hide inside a substring."""
        lines = [line for line in message.splitlines() if line.startswith(prefix)]
        self.assertEqual(len(lines), 1, message)
        return lines[0]

    def test_import_check_names_the_cards_cardtrader_corrected(self):
        message = self.summary_with([self.game(
            "pokoin_marketplace",
            drift=self.drift(set=2, name=5, number=3, identity=1, examples={"identity": [{"id": 4908}]}))])["message"]
        self.assertEqual(self.check_line(message, "Changed at CardTrader"),
                         "Changed at CardTrader since we imported: 2 sets, 5 names, 3 numbers; "
                         "1 may now be a different card (4908).")

    def test_the_changed_line_is_summed_over_games_and_names_at_most_three_ids(self):
        message = self.summary_with([
            self.game("pokoin_digimon", drift=self.drift(name=2, identity=2,
                     examples={"identity": [{"id": 11}, {"id": 12}]})),
            self.game("pokoin_magic", drift=self.drift(set=1, identity=2,
                     examples={"identity": [{"id": 21}, {"id": 22}]}))])["message"]
        self.assertEqual(self.check_line(message, "Changed at CardTrader"),
                         "Changed at CardTrader since we imported: 1 sets, 2 names, 0 numbers; "
                         "4 may now be a different card (11, 12, 21).")

    def test_nothing_changed_adds_no_import_check_line(self):
        result = self.summary_with([self.game("pokoin_marketplace", drift=self.drift())])
        self.assertEqual(result["status"], "complete")
        for phrase in ["Changed at CardTrader", "New set ", "Import check failed", "Sales data looks incomplete"]:
            self.assertNotIn(phrase, result["message"])

    def test_the_full_list_line_follows_the_changed_line(self):
        message = self.summary_with([
            self.game("pokoin_magic", drift=self.drift(set=1), differences=1),
            self.game("pokoin_digimon", drift=self.drift(name=2), differences=4),
            self.game("pokoin_yugioh", drift=self.drift(number=3), differences=0)])["message"]
        self.assertEqual(self.check_line(message, "Full list:"),
                         "Full list: <database>-differences.tsv in the run folder, "
                         "for pokoin_digimon, pokoin_magic.")
        lines = message.splitlines()
        self.assertEqual(lines.index(self.check_line(message, "Full list:")),
                         lines.index(self.check_line(message, "Changed at CardTrader")) + 1)

    def test_the_full_list_names_at_most_six_databases(self):
        games = [self.game("pokoin_game_" + str(index), drift=self.drift(name=1), differences=index)
                 for index in range(1, 9)]
        message = self.summary_with(games)["message"]
        self.assertEqual(self.check_line(message, "Full list:"),
                         "Full list: <database>-differences.tsv in the run folder, for pokoin_game_1, "
                         "pokoin_game_2, pokoin_game_3, pokoin_game_4, pokoin_game_5, pokoin_game_6 and 2 more.")

    def test_a_missing_or_malformed_differences_count_adds_no_full_list_line(self):
        message = self.summary_with([self.game("pokoin_magic", drift=self.drift(name=3))])["message"]
        self.assertEqual(self.check_line(message, "Changed at CardTrader"),
                         "Changed at CardTrader since we imported: 0 sets, 3 names, 0 numbers.")
        self.assertNotIn("Full list:", message)
        for differences in [None, "4", True, -2, 0, {}]:
            with self.subTest(differences=differences):
                counted = self.summary_with([
                    self.game("pokoin_magic", drift=self.drift(name=3), differences=differences)])["message"]
                self.assertIn("Changed at CardTrader", counted)
                self.assertNotIn("Full list:", counted)

    def test_a_new_set_line_names_what_its_tiles_still_need(self):
        result = self.summary_with([self.game("pokoin_digimon", coverage=[
            {"set": "Delta Reign", "cards": 12, "withCtId": 12, "withoutPicture": 3, "withSale": 4,
             "withWeek": 3, "withMonth": 2, "firstMonthDay": "2026-11-19", "salesThrough": "2026-12-10"}])])
        self.assertEqual(result["status"], "complete")
        self.assertEqual(self.check_line(result["message"], "New set "),
                         "New set Delta Reign (pokoin_digimon): 12 cards, 3 without a picture, "
                         "4 with a near-mint sale, 3 with a week figure, 2 with a month figure.")
        self.assertNotIn("First month figure possible", result["message"])

    def test_a_set_without_a_month_figure_says_when_one_is_first_possible(self):
        row = {"set": "Delta Reign", "cards": 12, "withoutPicture": 3, "withSale": 2,
               "withWeek": 1, "withMonth": 0}
        dated = self.summary_with([self.game("pokoin_digimon", coverage=[
            {**row, "firstMonthDay": "2026-12-30"}])])["message"]
        self.assertEqual(self.check_line(dated, "New set "),
                         "New set Delta Reign (pokoin_digimon): 12 cards, 3 without a picture, "
                         "2 with a near-mint sale, 1 with a week figure, 0 with a month figure. "
                         "First month figure possible 2026-12-30.")
        bare = self.summary_with([self.game("pokoin_digimon", coverage=[row])])["message"]
        self.assertEqual(self.check_line(bare, "New set "),
                         "New set Delta Reign (pokoin_digimon): 12 cards, 3 without a picture, "
                         "2 with a near-mint sale, 1 with a week figure, 0 with a month figure.")

    def test_a_set_without_a_sale_says_so_instead_of_a_figure_day(self):
        message = self.summary_with([self.game("pokoin_digimon", coverage=[
            {"set": "Delta Reign", "cards": 12, "withoutPicture": 3, "withSale": 0,
             "withWeek": 0, "withMonth": 0, "firstMonthDay": "2027-01-04"}])])["message"]
        self.assertEqual(self.check_line(message, "New set "),
                         "New set Delta Reign (pokoin_digimon): 12 cards, 3 without a picture, "
                         "0 with a near-mint sale, 0 with a week figure, 0 with a month figure. "
                         "No sale history yet.")

    def test_thin_days_are_named_once_for_the_whole_run(self):
        message = self.summary_with([
            self.game("pokoin_digimon", coverage=[{"set": "Delta Reign", "cards": 12, "withoutPicture": 3,
                                                   "withSale": 4, "withWeek": 3, "withMonth": 2,
                                                   "thinDays": ["2026-12-03", "2026-12-09"]}]),
            self.game("pokoin_magic", coverage=[{"set": "Romance Dawn", "cards": 11, "withoutPicture": 0,
                                                 "withSale": None, "thinDays": ["2026-12-03"]}])])["message"]
        self.assertEqual(self.check_line(message, "Sales data looks incomplete"),
                         "Sales data looks incomplete on 2026-12-03, 2026-12-09: "
                         "the figures above may be too low.")
        lines = message.splitlines()
        self.assertGreater(lines.index(self.check_line(message, "Sales data looks incomplete")),
                           max(index for index, line in enumerate(lines) if line.startswith("New set ")))

    def test_at_most_five_thin_days_are_named(self):
        message = self.summary_with([self.game("pokoin_digimon", coverage=[
            {"set": "Delta Reign", "cards": 12, "withSale": 4,
             "thinDays": ["2026-12-10", "2026-12-01", "2026-12-05", "2026-12-02", "2026-12-07", "2026-11-30"]}])])["message"]
        self.assertEqual(self.check_line(message, "Sales data looks incomplete"),
                         "Sales data looks incomplete on 2026-11-30, 2026-12-01, 2026-12-02, "
                         "2026-12-05, 2026-12-07: the figures above may be too low.")

    def test_a_database_without_the_sold_table_reports_no_sale_history(self):
        message = self.summary_with([self.game("pokoin_yugioh", coverage=[
            {"set": "Delta Reign", "cards": 12, "withoutPicture": 3, "withSale": None, "withWeek": None,
             "withMonth": None, "firstWeekDay": None, "firstMonthDay": None, "halfMonthDay": None,
             "salesThrough": None}])])["message"]
        self.assertEqual(self.check_line(message, "New set "),
                         "New set Delta Reign (pokoin_yugioh): 12 cards, 3 without a picture. No sale history yet.")

    def test_at_most_six_new_sets_are_reported_largest_first(self):
        coverage = [{"set": f"Set {index}", "cards": index, "withoutPicture": 0,
                     "withSale": index, "withWeek": 1, "withMonth": 1} for index in range(1, 9)]
        message = self.summary_with([self.game("pokoin_digimon", coverage=coverage)])["message"]
        reported = [line for line in message.splitlines() if line.startswith("New set ")]
        self.assertEqual(len(reported), 6)
        self.assertEqual([int(line.split(":")[1].split()[0]) for line in reported], [8, 7, 6, 5, 4, 3])

    def test_an_import_check_failure_is_named_without_changing_the_status(self):
        result = self.summary_with([self.game("pokoin_marketplace", drift=self.drift(name=1)),
                                    self.game("pokoin_magic", error="relation does not exist")])
        self.assertEqual(result["status"], "complete")
        self.assertEqual(self.check_line(result["message"], "Import check failed"),
                         "Import check failed for: pokoin_magic.")
        self.assertEqual(self.check_line(result["message"], "Changed at CardTrader"),
                         "Changed at CardTrader since we imported: 0 sets, 1 names, 0 numbers.")

    def test_malformed_import_checks_are_ignored(self):
        for check in ["x", None, [], 5, True, {"error": 3}, {"error": ""}, {"drift": "x"}, {"coverage": "x"},
                      {"drift": {"name": {"count": "5", "examples": [{"id": None}, "x", {"id": True}]}}},
                      {"coverage": ["x", {"set": "Set"}, {"cards": "12"}, {"cards": -1}, {"cards": True}]}]:
            with self.subTest(check=check):
                message = self.summary_with([{"database": "pokoin_digimon", "check": check}])["message"]
                for phrase in ["Changed at CardTrader", "New set ", "Import check failed",
                               "Sales data looks incomplete"]:
                    self.assertNotIn(phrase, message)

    def test_a_malformed_thin_days_field_adds_no_incomplete_line(self):
        for days in ["2026-12-03", [None, 3], {"0": "2026-12-03"}, 5]:
            with self.subTest(days=days):
                message = self.summary_with([self.game("pokoin_digimon", coverage=[
                    {"set": "Delta Reign", "cards": 12, "withSale": 4, "thinDays": days}])])["message"]
                self.assertNotIn("Sales data looks incomplete", message)
                self.assertIn("New set Delta Reign (pokoin_digimon)", message)

    def test_a_game_entry_without_a_database_is_still_counted(self):
        message = self.summary_with([{"check": {"drift": self.drift(name=1)}}, "not-a-game",
                                     {"database": "pokoin_magic", "check": {"error": "boom"}}])["message"]
        self.assertEqual(self.check_line(message, "Changed at CardTrader"),
                         "Changed at CardTrader since we imported: 0 sets, 1 names, 0 numbers.")
        self.assertEqual(self.check_line(message, "Import check failed"),
                         "Import check failed for: pokoin_magic.")
        unnamed = self.summary_with([{"check": {"coverage": [
            {"set": "Delta Reign", "cards": 4, "withSale": 0, "withWeek": 0, "withMonth": 0}]}}])["message"]
        self.assertEqual(self.check_line(unnamed, "New set "),
                         "New set Delta Reign (unknown game): 4 cards, 0 without a picture, "
                         "0 with a near-mint sale, 0 with a week figure, 0 with a month figure. "
                         "No sale history yet.")

    def test_import_check_lines_follow_the_deferred_line_and_keep_the_run_status(self):
        deferred = "New expansions deferred to the next run (CardTrader export not ready): pokoin_flesh_and_blood 4908."
        check_prefixes = ("Changed at CardTrader", "New set ", "Import check failed",
                          "Sales data looks incomplete")
        for report, wanted in [({"deferred": [{"database": "pokoin_flesh_and_blood",
                                               "expansions": [{"id": 4908}]}]}, "complete"),
                               ({"expected": ["pokoin_marketplace", "pokoin_vanguard"],
                                 "games": [{"database": "pokoin_marketplace"}]}, "partial")]:
            with self.subTest(report=list(report)):
                self.write_catalog(**report)
                plain = self.summary()["status"]
                self.assertEqual(plain, wanted)
                for check in [{"error": "boom"}, {"drift": self.drift(set=3, name=4, number=5, identity=2)},
                              {"coverage": [{"set": "Delta Reign", "cards": 12, "withSale": 0,
                                             "withWeek": 0, "withMonth": 0, "thinDays": ["2026-12-03"]}]}]:
                    self.write_catalog(**{**report,
                                          "games": [{"database": "pokoin_marketplace", "check": check}]})
                    result = self.summary()
                    self.assertEqual(result["status"], wanted)
                    self.assertEqual(result["importExitCode"], 0)
                    lines = result["message"].splitlines()
                    if deferred in result["message"]:
                        self.assertLess(lines.index(deferred),
                                        next(index for index, line in enumerate(lines)
                                             if line.startswith(check_prefixes)))
                    self.assertGreater(lines.index("Daily prices are listing asks; inferred sold prices remain separate."),
                                    max(index for index, line in enumerate(lines)
                                        if line.startswith(check_prefixes)))

    def test_killed_catalogue_names_the_games_it_never_reached(self):
        self.write_catalog(expected=CATALOG_DATABASES, startedAt=START, errors=[],
                           games=[{"database": db, "finishedAt": START} for db in CATALOG_DATABASES[:14]])
        result = self.summary(137, {**STAGES, "catalog": 137})
        self.assertEqual(result["status"], "partial")
        self.assertIn("Catalogue games not reached: pokoin_vanguard, pokoin_yugioh."
                      " No new listing book for them tonight.", result["message"])
        self.assertNotIn("Catalogue failures", result["message"])
        self.assertNotIn("did not finish", result["message"])

    def test_expected_games_that_finished_failed_or_skipped_add_no_line(self):
        self.write_catalog(expected=CATALOG_DATABASES, finishedAt="2026-10-02T00:10:00Z",
                           games=[{"database": db} for db in CATALOG_DATABASES[:10]],
                           errors=[{"database": db, "error": "Unfetched expansions: 1"}
                                   for db in CATALOG_DATABASES[10:13]],
                           skipped=[{"database": db, "reason": "Empty placeholder database"}
                                    for db in CATALOG_DATABASES[13:]])
        result = self.summary(1, {**STAGES, "catalog": 1})
        self.assertEqual(result["status"], "partial")
        self.assertIn("Catalogue failures:", result["message"])
        self.assertNotIn("not reached", result["message"])

    def test_a_complete_catalogue_run_adds_no_not_reached_line(self):
        self.write_catalog(expected=CATALOG_DATABASES, startedAt=START, errors=[],
                           finishedAt="2026-10-02T00:20:00Z",
                           games=[{"database": db, "finishedAt": START} for db in CATALOG_DATABASES])
        result = self.summary()
        self.assertEqual(result["status"], "complete")
        self.assertNotIn("not reached", result["message"])

    def test_games_not_reached_never_report_complete_with_zero_stage_codes(self):
        self.write_catalog(expected=CATALOG_DATABASES, startedAt=START, errors=[],
                           games=[{"database": db} for db in CATALOG_DATABASES[:14]])
        result = self.summary()
        self.assertTrue(result["rawDumpComplete"])
        self.assertEqual(result["status"], "partial")
        self.assertIn("Catalogue games not reached: pokoin_vanguard, pokoin_yugioh.", result["message"])
        self.assertNotIn("Catalogue, pictures and artwork stages completed.", result["message"])

    def test_older_report_with_an_unfinished_catalogue_run_says_so(self):
        unfinished = "Catalogue run did not finish; games after the last finished one were not reached."
        cases = [({"errors": []}, {**STAGES, "catalog": 137}, 137, unfinished),
                 ({"errors": [], "finishedAt": "2026-10-02T00:20:00Z"}, {**STAGES, "catalog": 137}, 137, None),
                 ({"errors": []}, STAGES, 0, None)]
        for report, stages, code, expected_line in cases:
            with self.subTest(report=report, catalog=stages.get("catalog", 0)):
                self.write_catalog(**report)
                result = self.summary(code, stages)
                if expected_line:
                    self.assertIn(expected_line, result["message"])
                else:
                    self.assertNotIn("did not finish", result["message"])
                self.assertNotIn("Catalogue games not reached", result["message"])

    def test_malformed_expected_is_ignored_without_inventing_names(self):
        for expected in ["pokoin_marketplace", [1, 2, 3], {"database": "pokoin_vanguard"}, None, 16]:
            with self.subTest(expected=expected):
                self.write_catalog(expected=expected, errors=[], finishedAt="2026-10-02T00:20:00Z")
                result = self.summary(1, {**STAGES, "catalog": 1})
                self.assertNotIn("Catalogue games not reached", result["message"])
        self.write_catalog(expected=["pokoin_marketplace", 42, None, "pokoin_vanguard"], errors=[],
                           games=[{"database": "pokoin_marketplace"}])
        result = self.summary(1, {**STAGES, "catalog": 1})
        self.assertIn("Catalogue games not reached: pokoin_vanguard."
                      " No new listing book for them tonight.", result["message"])

    def test_partial_or_failed_dump_never_reports_completion(self):
        for change in [{"completed": 3000}, {"errors": [{"expansionId": 4678}]}, {"totalExpansions": 0}]:
            with self.subTest(change=change):
                listing = self.listing.copy()
                self.listing.update(change)
                self.write_reports()
                result = self.summary(1)
                self.assertFalse(result["rawDumpComplete"])
                self.assertEqual(result["status"], "failed")
                self.listing = listing

    def test_missing_malformed_or_unfinished_reports_are_unverified(self):
        report = self.root / "listing-dump-status.json"
        for content in ["not-json", "[]", json.dumps({**self.listing, "finishedAt": None})]:
            with self.subTest(content=content):
                report.write_text(content)
                self.assertIn("completion is unverified", self.summary()["message"])
        report.unlink()
        self.assertEqual(self.summary()["status"], "failed")

    def test_previous_run_report_cannot_be_reused_after_early_dump_failure(self):
        self.listing["startedAt"] = "2026-09-30T23:17:21Z"
        self.listing["finishedAt"] = "2026-10-01T03:36:57Z"
        self.write_reports()
        result = self.summary(1, {**STAGES, "dump": 1})
        self.assertFalse(result["rawDumpComplete"])
        self.assertIn("stale report", result["message"])

    def test_successful_raw_dump_cannot_establish_writer_freshness(self):
        for analytics in [{"state": "unknown"}, {"state": "missing"}, {**FRESH, "state": "stale"}]:
            with self.subTest(state=analytics["state"]):
                result = self.summary(analytics=analytics)
                self.assertEqual(result["status"], "partial")
                self.assertTrue(result["rawDumpComplete"])
                self.assertNotIn("price analytics: fresh;", result["message"])

    def test_previous_nights_analytics_is_expected_before_the_oracle_refresh(self):
        # The notifier runs ~00:55; the Oracle refresh builds tonight's bucket ~02:40.
        expected = {"state": "expected", "dumpDay": "2026-09-30",
                    "sourceTimestamp": "2026-10-01T02:40:13+00:00", "printings": 66050}
        result = self.summary(analytics=expected)
        self.assertEqual(result["status"], "complete")
        self.assertIn("previous night's bucket", result["message"])
        self.assertIn("dump bucket 2026-09-30", result["message"])
        result = self.summary(analytics={**expected, "state": "stale", "dumpDay": "2026-09-29"})
        self.assertEqual(result["status"], "partial")
        self.assertIn("BEHIND, a nightly refresh was missed", result["message"])

    def test_job_code_commit_and_undeployed_commits_are_named(self):
        result = notify.build_summary(self.root, START, 0, STAGES, FRESH, {"commit": "abc123def456", "undeployed": 0})
        self.assertIn("Job code abc123def456.", result["message"])
        self.assertEqual(result["status"], "complete")
        result = notify.build_summary(self.root, START, 0, STAGES, FRESH, {"commit": "abc123def456", "undeployed": 3})
        self.assertIn("3 newer job-script commits on origin/main are not deployed", result["message"])
        self.assertEqual(result["status"], "complete")

    def test_writer_probe_has_timeouts_and_handles_missing_or_stale_data(self):
        for output, expected in [("", "missing"), ("not-json", "unknown"), ("[]", "unknown"),
                                 (json.dumps({**FRESH, "dumpDay": "2026-09-30",
                                              "sourceTimestamp": "2026-10-01T02:40:13Z"}), "expected"),
                                 (json.dumps({**FRESH, "dumpDay": "2026-09-29",
                                              "sourceTimestamp": "2026-09-30T02:40:13Z"}), "stale"),
                                 (json.dumps({**FRESH, "dumpDay": None,
                                              "sourceTimestamp": "2026-10-01T02:21:13Z"}), "stale"),
                                 (json.dumps(FRESH), "fresh")]:
            with self.subTest(output=output), patch.object(notify.subprocess, "run") as run:
                run.return_value = subprocess.CompletedProcess([], 0, output, "")
                self.assertEqual(notify.probe_analytics(START)["state"], expected)
                self.assertEqual(run.call_args.kwargs["timeout"], 12)
                self.assertIn("PGOPTIONS=-c statement_timeout=5000 -c lock_timeout=1000", run.call_args.args[0])

    def test_writer_timeout_or_process_error_is_unknown_without_exposing_error(self):
        for error in [subprocess.TimeoutExpired("docker", 12), FileNotFoundError("private path")]:
            with self.subTest(error=error), patch.object(notify.subprocess, "run", side_effect=error):
                self.assertEqual(notify.probe_analytics(START), {"state": "unknown"})

    def test_notification_failure_retains_exact_replayable_payload(self):
        args = ["--run-root", str(self.root), "--started-at", START, "--exit-code", "0"]
        for name, code in STAGES.items():
            args += ["--stage-result", f"{name}={code}"]
        with patch.object(notify, "probe_analytics", return_value=FRESH), \
                patch.object(notify, "send_summary", return_value=False), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(notify.main(args), 1)
        payload = json.loads((self.root / "notification-status.json").read_text())
        self.assertEqual(payload["delivery"], "pending")
        self.assertEqual(payload["importExitCode"], 0)
        self.assertEqual(payload["eventKey"], "cardtrader:2026-10-01:" + START)
        self.assertEqual(len(list((self.root / "notification-outbox").glob("*.json"))), 1)

    def test_failed_stages_reach_journal_with_delivery_status_and_exit_codes_unchanged(self):
        args = ["--run-root", str(self.root), "--started-at", START, "--exit-code", "1",
                "--stage-result", "preflight=1", "--stage-result", "catalog=1",
                "--stage-result", "dump=0"]
        for delivered in [False, True]:
            output = io.StringIO()
            with self.subTest(delivered=delivered), \
                    patch.object(notify, "probe_analytics", return_value=FRESH), \
                    patch.object(notify, "send_summary", return_value=delivered), \
                    contextlib.redirect_stdout(output):
                self.assertEqual(notify.main(args), 0 if delivered else 1)
            payload = json.loads((self.root / "notification-status.json").read_text())
            status = "delivered" if delivered else "pending"
            self.assertEqual(output.getvalue(), payload["message"] + "\n" +
                             f"CardTrader notification {status}; update status partial.\n")
            self.assertIn("Failed stages: preflight, catalog.", output.getvalue())

    def test_delivery_uses_bounded_shared_notifier_and_captures_private_output(self):
        with patch.object(notify.subprocess, "run") as run:
            run.return_value = subprocess.CompletedProcess([], 1, "private chat", "token error")
            self.assertFalse(notify.send_summary(self.summary(), "/test/notifier.py"))
            self.assertEqual(run.call_args.kwargs["timeout"], 30)
            self.assertTrue(run.call_args.kwargs["capture_output"])
            self.assertIn("--event-key", run.call_args.args[0])

    def test_deploy_preflight_failure_restores_previous_commit_before_units(self):
        fixture = pathlib.Path(self.folder.name)
        deploy = fixture / "deploy"
        checkout = deploy / "cardtrader-daily"
        (checkout / "scripts").mkdir(parents=True)
        (checkout / "scripts/cardtrader-daily-preflight.sh").write_text(
            'echo "ERROR [pictures,artwork] /nonexistent: missing executable"\nexit 1\n')
        state = fixture / "head"
        state.write_text("oldcommit1234")
        log = fixture / "commands"
        bin_dir = fixture / "mock-bin"
        bin_dir.mkdir()
        git = bin_dir / "git"
        git.write_text("""#!/usr/bin/env python3
import os, pathlib, sys
args = sys.argv[1:]
state = pathlib.Path(os.environ['TEST_HEAD'])
with open(os.environ['TEST_COMMANDS'], 'a') as log:
    log.write(' '.join(args) + '\\n')
if 'checkout' in args:
    state.write_text(args[-1])
elif '--path-format=absolute' in args:
    print(os.environ['TEST_COMMON'])
elif 'rev-parse' in args:
    if 'HEAD' in args: print(state.read_text())
    elif '--git-dir' in args: print('.git')
    else: print('newcommit1234')
""")
        git.chmod(0o755)
        # Any attempted unit installation is a test failure, never a host operation.
        for tool in ['install', 'systemctl']:
            executable = bin_dir / tool
            executable.write_text('#!/bin/sh\necho unexpected-unit-operation >> "$TEST_COMMANDS"\nexit 99\n')
            executable.chmod(0o755)
        common = fixture / "common" / ".git"
        common.mkdir(parents=True)
        env = {**os.environ, "PATH": str(bin_dir) + ":" + os.environ["PATH"],
               "TEST_HEAD": str(state), "TEST_COMMANDS": str(log), "TEST_COMMON": str(common),
               "POKOIN_DEPLOY_DIR": str(deploy), "POKOIN_SYSTEMD_USER_DIR": str(fixture / "units"),
               "POKOIN_CT_DAILY_LOCK": str(fixture / "daily.lock")}
        result = subprocess.run(['bash', str(SCRIPTS / 'deploy-cardtrader-daily-checkout.sh')],
                                env=env, capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertIn('/nonexistent', result.stdout)
        self.assertIn('restored oldcommit123; units unchanged', result.stderr)
        self.assertEqual(state.read_text(), 'oldcommit1234')
        commands = log.read_text()
        self.assertIn('checkout -q --detach --force newcommit1234', commands)
        self.assertIn('checkout -q --detach --force oldcommit1234', commands)
        self.assertNotIn('unexpected-unit-operation', commands)

    def test_wrapper_keeps_import_exit_status_when_notification_fails(self):
        # Replace only the absolute Python runtime in the temporary fixture;
        # stub executables prevent catalogue/dump/network work.
        wrapper = (SCRIPTS / "run-all-cardtrader-daily.sh").read_text()
        wrapper = wrapper.replace("/home/nez/Projects/AI/ai-toolkit/venv/bin/python", "python3")
        repo = pathlib.Path(self.folder.name) / "repo"
        (repo / "scripts").mkdir(parents=True)
        script = repo / "scripts" / "run.sh"
        script.write_text(wrapper)
        (repo / "scripts" / "cardtrader-daily-paths.sh").write_text(
            (SCRIPTS / "cardtrader-daily-paths.sh").read_text())
        (repo / "scripts" / "cardtrader-daily-preflight.sh").write_text(
            'exit "${PREFLIGHT_EXIT:-0}"\n')
        bin_dir = pathlib.Path(self.folder.name) / "bin"
        bin_dir.mkdir()
        for executable, content in {
            "node": '#!/bin/bash\nif [[ "$1" == *refresh-all-cardtrader-catalogues* ]]; then exit "$CATALOG_EXIT"; fi\nexit 0\n',
            "python3": '#!/bin/bash\nif [[ "$1" == *cardtrader-daily-notify* ]]; then exit 1; fi\nexit 0\n',
            "dump": "#!/bin/bash\nexit 0\n",
            "prices": "#!/bin/bash\nexit 0\n",
        }.items():
            path = bin_dir / executable
            path.write_text(content)
            path.chmod(0o755)
        for import_exit, preflight_exit in [(0, 0), (1, 0), (0, 1)]:
            with self.subTest(import_exit=import_exit, preflight_exit=preflight_exit):
                env = {**os.environ, "PATH": str(bin_dir) + ":" + os.environ["PATH"],
                       "POKOIN_CATALOG_RUN_ROOT": str(self.root), "CATALOG_EXIT": str(import_exit),
                       "PREFLIGHT_EXIT": str(preflight_exit),
                       "POKOIN_GPU_LEASE": str(bin_dir / "dump"),
                       "POKOIN_CARD_REFRESH": "off", "POKOIN_CT_SOLD": "off",
                       "POKOIN_CT_DUMP_BIN": str(bin_dir / "dump"),
                       "POKOIN_CT_PRICE_BIN": str(bin_dir / "prices")}
                result = subprocess.run(["bash", str(script)], env=env, capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, max(import_exit, preflight_exit))
                self.assertIn("import result is unchanged", result.stderr)


if __name__ == "__main__":
    unittest.main()
