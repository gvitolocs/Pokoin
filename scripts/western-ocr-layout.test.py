#!/usr/bin/env python3
"""Western leftover OCR chrome crop matches art-cut.js illustration window."""
from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import sys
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

GPU_SOURCE = str(Path(__file__).resolve().parent / "western-gpu-ocr.py")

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


ROCM_ENV_KEYS = (
    "ROCM_PATH",
    "HIP_PATH",
    "CPATH",
    "CPLUS_INCLUDE_PATH",
    "LD_LIBRARY_PATH",
    "HIP_VISIBLE_DEVICES",
    "HSA_OVERRIDE_GFX_VERSION",
)

# This module already loaded western-gpu-ocr.py above, so a probe must not start
# from an environment that load may have dirtied.
PROBE_ENV_KEYS = frozenset(ROCM_ENV_KEYS) | {"OMP_NUM_THREADS", "POKOIN_ORT_ROCM_DIR"}


def card_csv(tmpdir: Path) -> str:
    path = tmpdir / "leftovers.csv"
    path.write_text("1,Set,SETA,japanese,1234,2000,Card,1/100,2000_homepage.jpg\n")
    return str(path)


def gpu_args(raw: str, *flags: str):
    """parse_args on a one-row card list plus the flags under test."""
    return GPU.parse_args(["--csv", card_csv(Path(raw)), *flags])


def gpu_rejected(raw: str, *flags: str) -> tuple[int, str]:
    """(status, stderr) when parse_args refuses those flags."""
    err = io.StringIO()
    try:
        with contextlib.redirect_stderr(err):
            gpu_args(raw, *flags)
    except SystemExit as exit_:
        return int(exit_.code), err.getvalue()
    raise AssertionError(f"parse_args accepted: {flags}")


class GpuOcrImportSideEffects(unittest.TestCase):
    """The ROCm setup used to run at import; importing must change nothing.

    Measured in a fresh interpreter, because a second import in this one cannot
    see a side effect the first import already applied.
    """

    PROBE = "\n".join(
        (
            "import json, os, sys",
            "from importlib.machinery import SourceFileLoader",
            "env, path = dict(os.environ), list(sys.path)",
            "SourceFileLoader('western_gpu_ocr_probe', sys.argv[1]).load_module()",
            "print(json.dumps({",
            "    'env': {k: v for k, v in os.environ.items() if env.get(k) != v},",
            "    'path': [p for p in sys.path if p not in path],",
            "    'heavy': sorted(",
            "        m",
            "        for m in ('numpy', 'PIL', 'onnxruntime', 'rapidocr_onnxruntime')",
            "        if m in sys.modules",
            "    ),",
            "}))",
        )
    )

    def probe(self) -> dict:
        clean = {k: v for k, v in os.environ.items() if k not in PROBE_ENV_KEYS}
        run = subprocess.run(
            [sys.executable, "-B", "-c", self.PROBE, GPU_SOURCE],
            capture_output=True,
            text=True,
            env=clean,
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        return json.loads(run.stdout)

    def test_import_changes_no_environment_variable(self):
        self.assertEqual(self.probe()["env"], {})

    def test_import_adds_no_sys_path_entry(self):
        self.assertEqual(self.probe()["path"], [])

    def test_import_pulls_in_no_engine_modules(self):
        self.assertEqual(self.probe()["heavy"], [])


class GpuOcrDeviceAndThreads(unittest.TestCase):
    def test_device_defaults_to_gpu_and_threads_to_four(self):
        with tempfile.TemporaryDirectory() as raw:
            args = gpu_args(raw)
        self.assertEqual(args.device, "gpu")
        self.assertEqual(args.threads, 4)
        self.assertFalse(args.threads_given)

    def test_device_cpu_and_threads_are_accepted(self):
        with tempfile.TemporaryDirectory() as raw:
            args = gpu_args(raw, "--device", "cpu", "--threads", "12")
            self.assertEqual(args.device, "cpu")
            self.assertEqual(args.threads, 12)
            self.assertTrue(args.threads_given)
            for bounds in ("1", "64"):
                got = gpu_args(raw, "--device", "cpu", "--threads", bounds)
                self.assertEqual(got.threads, int(bounds))
            self.assertEqual(gpu_args(raw).device, "gpu")

    def test_bad_device_exits_2(self):
        with tempfile.TemporaryDirectory() as raw:
            code, err = gpu_rejected(raw, "--device", "npu")
        self.assertEqual(code, 2)
        self.assertIn("--device", err)

    def test_threads_outside_1_to_64_are_rejected(self):
        with tempfile.TemporaryDirectory() as raw:
            for value in ("0", "65"):
                code, err = gpu_rejected(raw, "--device", "cpu", "--threads", value)
                self.assertEqual(code, 2)
                self.assertIn("--threads", err)

    def test_cpu_mode_keeps_every_existing_mode_and_check(self):
        with tempfile.TemporaryDirectory() as raw:
            out = str(Path(raw) / "footer.jsonl")
            self.assertEqual(gpu_args(raw, "--device", "cpu").out, GPU.DEFAULT_OUT)
            footer = gpu_args(raw, "--device", "cpu", "--footer-only", "--out", out)
            self.assertTrue(footer.footer_only)
            self.assertEqual(footer.out, out)
            retry = gpu_args(raw, "--device", "cpu", "--retry-junk-footer")
            self.assertTrue(retry.retry_junk_footer)
            code, err = gpu_rejected(raw, "--device", "cpu", "--footer-only")
            self.assertEqual(code, 2)
            self.assertIn("--out", err)
            code, err = gpu_rejected(
                raw,
                "--device",
                "cpu",
                "--footer-only",
                "--retry-junk-footer",
                "--out",
                out,
            )
            self.assertEqual(code, 2)
            self.assertIn("--footer-only", err)
            self.assertIn("--retry-junk-footer", err)
            missing = io.StringIO()
            with contextlib.redirect_stderr(missing):
                with self.assertRaises(SystemExit) as refused:
                    GPU.parse_args(["--device", "cpu"])
            self.assertEqual(int(refused.exception.code), 2)
            self.assertIn("--csv is required", missing.getvalue())

    def test_help_describes_device_threads_and_the_rocm_directory(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            with self.assertRaises(SystemExit):
                GPU.parse_args(["--help"])
        text = " ".join(out.getvalue().split())
        self.assertIn("--device", text)
        self.assertIn("--threads", text)
        self.assertIn("POKOIN_ORT_ROCM_DIR", text)
        self.assertIn("1..64", text)
        self.assertIn("clamped", text)


class GpuEnvironmentPreparation(unittest.TestCase):
    def test_prepare_gpu_env_adds_the_rocm_setup(self):
        with tempfile.TemporaryDirectory() as raw:
            ort = Path(raw) / "ort"
            ort.mkdir()
            env = {GPU.ORT_ENV_VAR: str(ort), "CPATH": "/old/cpath"}
            path_entries = ["/usr/lib/python3"]
            GPU.prepare_gpu_env(env, path_entries)
            self.assertEqual(env["HIP_VISIBLE_DEVICES"], "0")
            self.assertEqual(env["HSA_OVERRIDE_GFX_VERSION"], "11.0.0")
            self.assertEqual(env["ROCM_PATH"], GPU.ROCM_HOME)
            self.assertEqual(env["HIP_PATH"], GPU.ROCM_HOME)
            include = str(Path(GPU.ROCM_HOME) / "include")
            self.assertEqual(env["CPATH"], include + os.pathsep + "/old/cpath")
            self.assertTrue(env["CPLUS_INCLUDE_PATH"].startswith(include + os.pathsep))
            self.assertEqual(path_entries, [str(ort), "/usr/lib/python3"])

    def test_prepare_gpu_env_appends_to_an_existing_library_path(self):
        with tempfile.TemporaryDirectory() as raw:
            ort = Path(raw) / "ort"
            ort.mkdir()
            env = {GPU.ORT_ENV_VAR: str(ort), "LD_LIBRARY_PATH": "/old/lib"}
            GPU.prepare_gpu_env(env, [])
            entries = env["LD_LIBRARY_PATH"].split(os.pathsep)
            self.assertEqual(entries[-1], "/old/lib")
            for added in entries[:-1]:
                self.assertTrue(Path(added).is_dir(), added)

    def test_prepare_runtime_for_cpu_touches_no_rocm(self):
        with tempfile.TemporaryDirectory() as raw:
            args = gpu_args(raw, "--device", "cpu")
            env, path_entries = {}, ["/usr/lib/python3"]
            GPU.prepare_runtime(args, env, path_entries)
            self.assertEqual(path_entries, ["/usr/lib/python3"])
            for key in ROCM_ENV_KEYS:
                self.assertNotIn(key, env)
            self.assertEqual(env, {"OMP_NUM_THREADS": "4"})

    def test_prepare_runtime_for_gpu_does(self):
        with tempfile.TemporaryDirectory() as raw:
            ort = Path(raw) / "ort"
            ort.mkdir()
            args = gpu_args(raw, "--device", "gpu", "--threads", "8")
            env = {GPU.ORT_ENV_VAR: str(ort)}
            path_entries: list[str] = []
            GPU.prepare_runtime(args, env, path_entries)
            self.assertEqual(path_entries, [str(ort)])
            for key in ROCM_ENV_KEYS:
                self.assertIn(key, env)
            self.assertEqual(env["OMP_NUM_THREADS"], "8")

    def test_apply_threads_keeps_an_exported_value_when_unset(self):
        env = {"OMP_NUM_THREADS": "9"}
        self.assertEqual(GPU.apply_threads(env, 4, False), 9)
        self.assertEqual(env["OMP_NUM_THREADS"], "9")
        self.assertEqual(GPU.apply_threads(env, 4, True), 4)
        self.assertEqual(env["OMP_NUM_THREADS"], "4")
        fresh = {}
        self.assertEqual(GPU.apply_threads(fresh, 4, False), 4)
        self.assertEqual(fresh, {"OMP_NUM_THREADS": "4"})


class GpuOcrEngine(unittest.TestCase):
    def test_engine_per_device(self):
        self.assertEqual(GPU.ENGINES["gpu"], "ppocrv5-onnx-rocm")
        self.assertEqual(GPU.ENGINES["cpu"], "ppocrv5-onnx-cpu")


class GpuOcrThreadDecision(unittest.TestCase):
    """The decisions main() takes from --threads and --device."""

    def test_flag_beats_an_exported_value(self):
        self.assertEqual(GPU.effective_threads(12, True, {"OMP_NUM_THREADS": "9"}), 12)

    def test_exported_value_is_effective_without_the_flag(self):
        self.assertEqual(GPU.effective_threads(4, False, {"OMP_NUM_THREADS": "9"}), 9)
        self.assertEqual(GPU.effective_threads(4, False, {"OMP_NUM_THREADS": " 9 "}), 9)

    def test_default_when_nothing_is_given_or_exported(self):
        self.assertEqual(GPU.effective_threads(4, False, {}), 4)
        self.assertEqual(GPU.effective_threads(4, False, {"OMP_NUM_THREADS": "all"}), 4)

    def test_session_hint_is_clamped_to_the_cpu_count(self):
        self.assertEqual(GPU.clamp_threads(32, 8), (8, True))
        self.assertEqual(GPU.clamp_threads(8, 8), (8, False))
        self.assertEqual(GPU.clamp_threads(6, 8), (6, False))
        self.assertEqual(GPU.clamp_threads(32, None), (32, False))

    def test_rocm_patch_is_gpu_only(self):
        self.assertTrue(GPU.use_rocm_patch("gpu"))
        self.assertFalse(GPU.use_rocm_patch("cpu"))

    def test_prepare_runtime_settles_on_the_effective_count(self):
        with tempfile.TemporaryDirectory() as raw:
            args = gpu_args(raw, "--device", "cpu")
            env = {"OMP_NUM_THREADS": "9"}
            GPU.prepare_runtime(args, env, [])
            self.assertEqual(args.threads, 9)
            self.assertEqual(env, {"OMP_NUM_THREADS": "9"})
            self.assertEqual(GPU.clamp_threads(args.threads, 4), (4, True))


class GpuOrtRuntimeDir(unittest.TestCase):
    def test_default_and_override(self):
        self.assertEqual(GPU.ort_runtime_dir({}), "/tmp/pokoin-ort-rocm")
        self.assertEqual(
            GPU.ort_runtime_dir({"POKOIN_ORT_ROCM_DIR": "/srv/ort-rocm"}),
            "/srv/ort-rocm",
        )

    def test_missing_directory_exits_2_naming_it_and_the_variable(self):
        with tempfile.TemporaryDirectory() as raw:
            missing = str(Path(raw) / "gone")
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                with self.assertRaises(SystemExit) as caught:
                    GPU.prepare_gpu_env({GPU.ORT_ENV_VAR: missing}, ["x"])
            self.assertEqual(int(caught.exception.code), 2)
        text = err.getvalue()
        self.assertEqual(text.count("\n"), 1)
        self.assertIn(missing, text)
        self.assertIn("POKOIN_ORT_ROCM_DIR", text)
        self.assertIn("--device cpu", text)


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
