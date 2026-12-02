#!/usr/bin/env python3
"""Western leftover OCR chrome crop matches art-cut.js illustration window."""
from __future__ import annotations

import contextlib
import io
import tempfile
import unittest
from PIL import Image

from importlib.machinery import SourceFileLoader
from pathlib import Path

MOD = SourceFileLoader(
    "western_full_ocr",
    str(Path(__file__).resolve().parent / "western-full-ocr.py"),
).load_module()

IMPORTER = SourceFileLoader(
    "import_marketplace_card_ocr",
    str(Path(__file__).resolve().parent / "import-marketplace-card-ocr.py"),
).load_module()

GPU = SourceFileLoader(
    "western_gpu_ocr",
    str(Path(__file__).resolve().parent / "western-gpu-ocr.py"),
).load_module()

CSV_COLUMNS = (
    "expansion_id",
    "expansion",
    "code",
    "nationality",
    "card_id",
    "ct_id",
    "name",
    "num",
    "image",
)


class WesternChromeCrop(unittest.TestCase):
    def test_art_fractions_match_js(self):
        self.assertEqual(MOD.ART_TOP, 0.125)
        self.assertEqual(MOD.ART_HEIGHT, 0.36)
        self.assertLessEqual(MOD.ART_TOP + MOD.ART_HEIGHT, 0.49)

    def test_regular_card_drops_the_art_window(self):
        im = Image.new("RGB", (330, 460), (20, 20, 20))
        canvas, mode = MOD.western_text_canvas(im, "Holo Rare | 004/102")
        self.assertEqual(mode, "chrome")
        self.assertEqual(canvas.width, 330)
        self.assertLess(canvas.height, 460)
        # Header ~0.155*460 + body from ~0.445*460
        self.assertGreater(canvas.height, 200)

    def test_illustration_rare_keeps_full_scan(self):
        im = Image.new("RGB", (330, 460), (20, 20, 20))
        canvas, mode = MOD.western_text_canvas(im, "Special Illustration Rare | 200/193")
        self.assertEqual(mode, "full")
        self.assertEqual(canvas.size, (330, 460))


class FooterOnlyRecord(unittest.TestCase):
    def record(self, crop: str) -> dict:
        return {"ok": True, "text": "Illus. X", "ct_id": 5, "crop": crop}

    def test_footer_strip_is_not_the_card_text(self):
        self.assertIsNone(IMPORTER.row_from_json(self.record("footer")))

    def test_chrome_record_still_becomes_a_row(self):
        row = IMPORTER.row_from_json(self.record("chrome"))
        self.assertIsNotNone(row)
        self.assertEqual(row["leftover_id"], 5)
        self.assertEqual(row["crop"], "chrome")

    def test_chrome_plus_footer_is_not_skipped(self):
        self.assertIsNotNone(IMPORTER.row_from_json(self.record("chrome+footer")))


class GpuOcrArguments(unittest.TestCase):
    def csv(self, tmpdir: Path) -> str:
        path = tmpdir / "leftovers.csv"
        path.write_text("1,Set,SETA,japanese,1234,2000,Card,1/100,2000_homepage.jpg\n")
        return str(path)

    def rejected(self, argv: list[str]) -> tuple[int, str]:
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            with self.assertRaises(SystemExit) as caught:
                GPU.parse_args(argv)
        return int(caught.exception.code), err.getvalue()

    def test_no_csv_exits_2_naming_the_nine_columns_in_order(self):
        code, err = self.rejected([])
        self.assertEqual(code, 2)
        self.assertEqual(err.count("\n"), 1)
        positions = [err.index(column) for column in CSV_COLUMNS]
        self.assertEqual(positions, sorted(positions))

    def test_missing_csv_exits_2_naming_the_nine_columns(self):
        code, err = self.rejected(["--csv", "/no/such/leftovers.csv"])
        self.assertEqual(code, 2)
        self.assertIn("leftovers.csv", err)
        for column in CSV_COLUMNS:
            self.assertIn(column, err)

    def test_footer_only_conflicts_with_retry_junk_footer(self):
        with tempfile.TemporaryDirectory() as raw:
            code, err = self.rejected(
                [
                    "--csv",
                    self.csv(Path(raw)),
                    "--out",
                    str(Path(raw) / "footer.jsonl"),
                    "--footer-only",
                    "--retry-junk-footer",
                ]
            )
        self.assertEqual(code, 2)
        self.assertIn("--footer-only", err)
        self.assertIn("--retry-junk-footer", err)

    def test_footer_only_requires_an_explicit_out(self):
        with tempfile.TemporaryDirectory() as raw:
            code, err = self.rejected(
                ["--csv", self.csv(Path(raw)), "--footer-only"]
            )
            self.assertEqual(code, 2)
            self.assertIn("--out", err)
            args = GPU.parse_args(
                [
                    "--csv",
                    self.csv(Path(raw)),
                    "--footer-only",
                    "--out",
                    str(Path(raw) / "footer.jsonl"),
                ]
            )
            self.assertTrue(args.footer_only)
            self.assertEqual(args.out, str(Path(raw) / "footer.jsonl"))

    def test_defaults_are_unchanged_without_footer_only(self):
        with tempfile.TemporaryDirectory() as raw:
            args = GPU.parse_args(["--csv", self.csv(Path(raw))])
        self.assertEqual(args.out, GPU.DEFAULT_OUT)
        self.assertIn("western-full-ocr-gpu.jsonl", args.out)
        self.assertEqual(args.parity, "even")
        self.assertFalse(args.footer_only)
        self.assertFalse(args.retry_junk_footer)

    def test_help_explains_every_parity_choice(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            with self.assertRaises(SystemExit) as caught:
                GPU.parse_args(["--help"])
        self.assertEqual(int(caught.exception.code), 0)
        text = out.getvalue()
        for name, meaning in GPU.PARITY_HELP.items():
            self.assertIn(name, text)
            self.assertIn(meaning, text)
        self.assertEqual(GPU.PARITY_CHOICES, ("all", "even", "odd"))

    def test_footer_only_help_says_a_rerun_appends(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            with self.assertRaises(SystemExit):
                GPU.parse_args(["--help"])
        text = " ".join(out.getvalue().split())
        self.assertIn("A rerun reads every row again and appends", text)
        self.assertIn("LAST record per ct_id", text)


class GpuOcrCardList(unittest.TestCase):
    def row(self, ct_id: str, card_id: str = "") -> dict:
        return {"ct_id": ct_id, "card_id": card_id}

    def test_clean_rows_need_no_report(self):
        self.assertIsNone(GPU.first_bad_id_row([self.row("12", "24")]))
        self.assertIsNone(GPU.first_bad_id_row([self.row(" 12 ", "24 ")]))

    def test_bad_ct_id_names_the_line_and_the_value(self):
        rows = [self.row("10", "20"), self.row("x7", "21"), self.row("12", "22")]
        self.assertEqual(GPU.first_bad_id_row(rows), (2, "ct_id", "x7"))

    def test_bad_card_id_is_caught_too(self):
        self.assertEqual(GPU.first_bad_id_row([self.row("10"), self.row("12", "24")]),
                         (1, "card_id", ""))

    def test_footer_only_keeps_the_first_row_per_ct_id(self):
        rows = [self.row("5", "10"), self.row("7", "14"), self.row("5", "11")]
        kept, dropped = GPU.dedupe_rows_by_ct_id(rows)
        self.assertEqual([row["card_id"] for row in kept], ["10", "14"])
        self.assertEqual(dropped, 1)

    def test_no_duplicate_rows_drops_nothing(self):
        kept, dropped = GPU.dedupe_rows_by_ct_id([self.row("5", "10")])
        self.assertEqual([row["ct_id"] for row in kept], ["5"])
        self.assertEqual(dropped, 0)


if __name__ == "__main__":
    unittest.main()
