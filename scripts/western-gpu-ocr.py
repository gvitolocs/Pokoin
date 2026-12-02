#!/usr/bin/env python3
"""Official PP-OCRv5 ONNX on the 7900 XTX via onnxruntime-rocm.

Weights: Hugging Face PaddlePaddle/PP-OCRv5_mobile_det_onnx +
PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx (same family as CPU Paddle).
ROCMExecutionProvider first — not MIGraphX (PP-OCR rec is dynamic width).
MIOpen JIT needs ~/.local/rocm/include (rocrand + Triton's hip_runtime.h);
there is no /opt/rocm on this box.

--device cpu skips all of that and runs the same two ONNX models on the
installed CPU-only onnxruntime, for a few hundred cards a night.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import sys
import time
from pathlib import Path

ORT = "/tmp/pokoin-ort-rocm"
ORT_ENV_VAR = "POKOIN_ORT_ROCM_DIR"
ROCM_HOME = str(Path.home() / ".local/rocm")
SONAMES = str(Path.home() / ".local/lib/rocm-sonames")
TORCH_LIB = "/home/nez/Projects/AI/ai-toolkit/venv/lib/python3.12/site-packages/torch/lib"
DET_ONNX = "/home/nez/.cache/ppocrv5-onnx/det/inference.onnx"
REC_ONNX = "/home/nez/.cache/ppocrv5-onnx/en-rec/inference.onnx"
REC_KEYS = "/home/nez/.cache/ppocrv5-onnx/en-rec/keys.txt"
DEFAULT_OUT = (
    "/home/nez/Projects/Startup/Pokoin/pokoin-web/scripts/out/western-full-ocr-gpu.jsonl"
)
CSV_COLUMNS = (
    "expansion_id, expansion, code, nationality, card_id, ct_id, name, num, image"
)
PARITY_HELP = {
    "all": "every card in the CSV",
    "even": "only even ct_id",
    "odd": "only odd ct_id",
}
PARITY_CHOICES = tuple(PARITY_HELP)
DEVICES = ("gpu", "cpu")
ENGINES = {"gpu": "ppocrv5-onnx-rocm", "cpu": "ppocrv5-onnx-cpu"}
DEFAULT_THREADS = 4
THREADS_MIN = 1
THREADS_MAX = 64
CPU_COUNT = os.cpu_count()


def thread_count(value: str) -> int:
    """argparse type: --threads must land inside 1..64."""
    try:
        threads = int(value)
    except ValueError:
        raise argparse.ArgumentTypeError(f"--threads needs an integer, got {value!r}")
    if not THREADS_MIN <= threads <= THREADS_MAX:
        raise argparse.ArgumentTypeError(
            f"--threads must be {THREADS_MIN}..{THREADS_MAX}, got {threads}"
        )
    return threads


def resolve_threads(value: int | None) -> tuple[int, bool]:
    """(threads, given on the command line) — unset keeps the old default of 4."""
    if value is None:
        return DEFAULT_THREADS, False
    return value, True


def effective_threads(threads: int, given: bool, env: dict) -> int:
    """The one thread count both OMP_NUM_THREADS and the session hint must use:
    --threads when given, else an exported OMP_NUM_THREADS that parses, else 4."""
    if given:
        return threads
    try:
        return int(str(env.get("OMP_NUM_THREADS", "")).strip())
    except ValueError:
        return threads


def clamp_threads(threads: int, cpus: int | None) -> tuple[int, bool]:
    """rapidocr_onnxruntime drops an intra_op_num_threads above the CPU count."""
    if cpus and threads > cpus:
        return cpus, True
    return threads, False


def use_rocm_patch(device: str) -> bool:
    """Only gpu asks rapidocr for ROCMExecutionProvider; cpu takes the default."""
    return device == "gpu"


def apply_threads(env: dict, threads: int, given: bool) -> int:
    """Export OMP_NUM_THREADS before the heavy imports and return the effective
    count; an unset --threads must not clobber a value the caller exported."""
    effective = effective_threads(threads, given, env)
    if given or "OMP_NUM_THREADS" not in env:
        env["OMP_NUM_THREADS"] = str(effective)
    return effective


def prepare_runtime(args: argparse.Namespace, env: dict, path_entries: list) -> None:
    """Threads on both devices, args.threads becoming the effective count; the
    ROCm environment only for --device gpu."""
    args.threads = apply_threads(env, args.threads, args.threads_given)
    if args.device == "gpu":
        prepare_gpu_env(env, path_entries)


def ort_runtime_dir(env: dict) -> str:
    """The onnxruntime-rocm build directory; /tmp does not survive a reboot."""
    return env.get(ORT_ENV_VAR) or ORT


def require_ort_runtime_dir(env: dict) -> str:
    location = ort_runtime_dir(env)
    if not Path(location).is_dir():
        usage_error(
            f"{location}: no onnxruntime-rocm build there (--device gpu reads it "
            f"from {ORT_ENV_VAR}, default {ORT}): restore it, point the variable "
            "at it, or run --device cpu"
        )
    return location


def prepare_gpu_env(env: dict, path_entries: list) -> None:
    """ROCm environment plus the private onnxruntime-rocm build.

    This ran at module import; moving it here keeps importing the file free of
    side effects, and main() still runs it before the heavy imports.
    """
    location = require_ort_runtime_dir(env)
    env.setdefault("HIP_VISIBLE_DEVICES", "0")
    env.setdefault("HSA_OVERRIDE_GFX_VERSION", "11.0.0")
    env.setdefault("ROCM_PATH", ROCM_HOME)
    env.setdefault("HIP_PATH", ROCM_HOME)
    inc = str(Path(ROCM_HOME) / "include")
    env["CPATH"] = inc + os.pathsep + env.get("CPATH", "")
    env["CPLUS_INCLUDE_PATH"] = inc + os.pathsep + env.get("CPLUS_INCLUDE_PATH", "")
    ld = [p for p in (SONAMES, TORCH_LIB) if Path(p).is_dir()]
    if env.get("LD_LIBRARY_PATH"):
        ld.append(env["LD_LIBRARY_PATH"])
    env["LD_LIBRARY_PATH"] = os.pathsep.join(ld)
    if location not in path_entries:
        path_entries.insert(0, location)


def load_cpu_mod():
    spec = importlib.util.spec_from_file_location(
        "western_full_ocr",
        Path(__file__).resolve().parent / "western-full-ocr.py",
    )
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ILLUS_RE = re.compile(r"(?:illus|ithus|wus|fles|llus)\.?", re.I)


def footer_canvas(rgb, frac: float = 0.22):
    w, h = rgb.size
    top = max(0, int(round((1.0 - frac) * h)))
    return rgb.crop((0, top, w, h))


def ocr_lines(ocr, image) -> list[str]:
    result, _elapse = ocr(image)
    texts = []
    if result:
        for item in result:
            if isinstance(item, (list, tuple)) and len(item) >= 2:
                texts.append(str(item[1]))
    return texts


def latest_ocr_rows(*jsonls: Path) -> dict[int, dict]:
    by_id: dict[int, dict] = {}
    for jsonl in jsonls:
        if not jsonl or not jsonl.is_file():
            continue
        for line in jsonl.read_text().splitlines():
            if not line.strip():
                continue
            row = json.loads(line)
            by_id[int(row["ct_id"])] = row
    return by_id


def needs_footer_retry(row: dict | None) -> bool:
    if not row or not row.get("ok"):
        return False
    text = str(row.get("text") or "")
    if ILLUS_RE.search(text):
        return False
    return bool(row.get("junk"))


def first_bad_id_row(rows: list[dict]) -> tuple[int, str, str] | None:
    """(csv line, column, value) of the first row whose ct_id or card_id is not an int."""
    for line, row in enumerate(rows, start=1):
        for column in ("ct_id", "card_id"):
            value = str(row.get(column)) if row.get(column) is not None else ""
            try:
                int(value)
            except ValueError:
                return (line, column, value)
    return None


def dedupe_rows_by_ct_id(rows: list[dict]) -> tuple[list[dict], int]:
    """Keep the first row per ct_id; also return how many duplicate rows were dropped."""
    seen: set[int] = set()
    kept: list[dict] = []
    dropped = 0
    for row in rows:
        ct_id = int(row["ct_id"])
        if ct_id in seen:
            dropped += 1
            continue
        seen.add(ct_id)
        kept.append(row)
    return kept, dropped


def patch_rapidocr_rocm() -> None:
    from rapidocr_onnxruntime.utils import infer_engine as ie

    original = ie.OrtInferSession._get_ep_list

    def _get_ep_list(self):
        providers = original(self)
        if "ROCMExecutionProvider" in self.had_providers:
            opts = {"device_id": 0, "arena_extend_strategy": "kSameAsRequested"}
            providers.insert(0, ("ROCMExecutionProvider", opts))
        return providers

    ie.OrtInferSession._get_ep_list = _get_ep_list


def usage_error(message: str) -> None:
    """One line on stderr, status 2 (parser.error would also dump the usage)."""
    print(message, file=sys.stderr, flush=True)
    raise SystemExit(2)


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "OCR the leftover scans listed in --csv and append one jsonl record per card."
        )
    )
    parser.add_argument(
        "--csv",
        default=None,
        help=f"Card list, no header, nine columns: {CSV_COLUMNS}. Required.",
    )
    parser.add_argument(
        "--out",
        default=None,
        help=(
            f"jsonl to append. Defaults to {DEFAULT_OUT}; required with --footer-only "
            "so footer records never join the canonical text output."
        ),
    )
    parser.add_argument("--also-done", action="append", default=None)
    parser.add_argument(
        "--device",
        choices=DEVICES,
        default="gpu",
        help=(
            "gpu = the 7900 XTX through ROCmExecutionProvider, the default. "
            "cpu = the installed CPU-only onnxruntime with CPUExecutionProvider: "
            "no ROCm environment, no onnxruntime-rocm build, records tagged "
            f"{ENGINES['cpu']}. Works with --footer-only, --retry-junk-footer "
            "and every other mode. gpu reads the onnxruntime-rocm build from "
            f"{ORT} unless {ORT_ENV_VAR} names another directory; that directory "
            "is lost on reboot, so point the variable at one that survives."
        ),
    )
    parser.add_argument(
        "--threads",
        type=thread_count,
        default=None,
        metavar="N",
        help=(
            f"CPU threads the OCR uses, {THREADS_MIN}..{THREADS_MAX} "
            f"(default {DEFAULT_THREADS}); without it an exported OMP_NUM_THREADS "
            "wins over the default. Sets OMP_NUM_THREADS and the OCR session "
            f"threads, which rapidocr_onnxruntime ignores above the CPU count "
            f"({CPU_COUNT} here), so a larger value is clamped to it and printed."
        ),
    )
    parser.add_argument(
        "--parity",
        choices=PARITY_CHOICES,
        default="even",
        help="Which ct_ids to run: "
        + "; ".join(f"{name} = {what}" for name, what in PARITY_HELP.items())
        + ".",
    )
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument(
        "--retry-junk-footer",
        action="store_true",
        help="Re-OCR the bottom strip of chrome-junk leftovers that have no Illus. token.",
    )
    parser.add_argument(
        "--footer-only",
        action="store_true",
        help=(
            "OCR only the bottom strip of every CSV row and stamp crop=footer, "
            "ignoring earlier output. For the Latin Illus. line on JP/CN/KR prints. "
            "Repeated ct_id rows are read once (the first). A rerun reads every row "
            "again and appends, so a consumer takes the LAST record per ct_id."
        ),
    )
    args = parser.parse_args(argv)
    args.threads, args.threads_given = resolve_threads(args.threads)
    if args.footer_only and args.retry_junk_footer:
        parser.error("--footer-only cannot be combined with --retry-junk-footer")
    if not args.csv:
        usage_error(f"--csv is required: no header, nine columns in order: {CSV_COLUMNS}")
    if not Path(args.csv).is_file():
        usage_error(
            f"--csv {args.csv} not found: no header, nine columns in order: {CSV_COLUMNS}"
        )
    if args.footer_only and not args.out:
        usage_error(
            "--footer-only requires --out: footer records must not be appended to the "
            f"canonical text jsonl ({DEFAULT_OUT})"
        )
    if not args.out:
        args.out = DEFAULT_OUT
    return args


def main() -> None:
    args = parse_args(sys.argv[1:])

    prepare_runtime(args, os.environ, sys.path)

    import numpy as np
    import onnxruntime as ort
    from PIL import Image
    from rapidocr_onnxruntime import RapidOCR

    print(
        args.device,
        ENGINES[args.device],
        "ort",
        ort.__version__,
        "providers",
        ort.get_available_providers(),
        flush=True,
    )
    if use_rocm_patch(args.device):
        if "ROCMExecutionProvider" not in ort.get_available_providers():
            raise SystemExit("ROCMExecutionProvider missing")
        patch_rapidocr_rocm()

    ocr_kwargs = dict(
        use_cls=False,
        det_model_path=DET_ONNX,
        rec_model_path=REC_ONNX,
        rec_keys_path=REC_KEYS,
        rec_img_shape=[3, 48, 320],
        det_limit_side_len=960,
        det_limit_type="max",
        det_mean=[0.485, 0.456, 0.406],
        det_std=[0.229, 0.224, 0.225],
        det_thresh=0.3,
        det_box_thresh=0.6,
        det_unclip_ratio=1.5,
    )
    if args.device == "cpu":
        # The explicit session value outranks OMP_NUM_THREADS, so it has to carry
        # the effective count prepare_runtime settled on; rapidocr caps it at
        # os.cpu_count(), silently, so clamp and say so.
        hinted, clamped = clamp_threads(args.threads, CPU_COUNT)
        if clamped:
            print(f"threads: {args.threads} clamped to {hinted} CPUs", flush=True)
        ocr_kwargs["intra_op_num_threads"] = hinted
    ocr = RapidOCR(**ocr_kwargs)
    print(
        "ppocrv5-onnx ready",
        "det_ep",
        ocr.text_det.infer.session.get_providers()[0],
        "rec_ep",
        ocr.text_rec.session.session.get_providers()[0],
        flush=True,
    )

    mod = load_cpu_mod()
    rows = mod.load_csv(Path(args.csv))
    bad = first_bad_id_row(rows)
    if bad is not None:
        usage_error(
            f"--csv {args.csv} line {bad[0]}: {bad[1]} is not an integer: {bad[2]!r}"
        )
    mod.attach_paths(rows)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    also = args.also_done or [
        "/home/nez/Projects/Startup/Pokoin/pokoin-web/scripts/out/western-full-ocr.jsonl"
    ]
    prior = {} if args.footer_only else latest_ocr_rows(out, *[Path(p) for p in also])
    parity = args.parity
    dup_dropped = 0
    if args.footer_only:
        todo, dup_dropped = dedupe_rows_by_ct_id(rows)
        done = set()
        parity = "all"
    elif args.retry_junk_footer:
        todo = [
            row
            for row in rows
            if needs_footer_retry(prior.get(int(row["ct_id"])))
        ]
        done = {ct for ct, rec in prior.items() if not needs_footer_retry(rec)}
    else:
        done = set(prior)
        todo = [row for row in rows if int(row["ct_id"]) not in done]
        if parity != "all":
            want_even = parity == "even"
            todo = [row for row in todo if (int(row["ct_id"]) % 2 == 0) == want_even]
    if args.limit:
        todo = todo[: args.limit]
    print(
        f"{args.device} {ENGINES[args.device]} todo {len(todo)} resume {len(done)} "
        f"parity={parity} footer={args.retry_junk_footer} footer_only={args.footer_only} "
        f"dup_dropped={dup_dropped}",
        flush=True,
    )
    if not todo:
        return

    started = time.time()
    ok = junk = fail = 0
    with out.open("a", encoding="utf-8") as progress:
        for index, row in enumerate(todo, start=1):
            path = Path(row["path"]) if row.get("path") else None
            record = {
                "expansion_id": int(row["expansion_id"]),
                "expansion": row["expansion"],
                "code": row["code"],
                "nationality": str(row.get("nationality") or ""),
                "card_id": int(row["card_id"]),
                "ct_id": int(row["ct_id"]),
                "name": row["name"],
                "num": row["num"],
                "engine": ENGINES[args.device],
            }
            record["crop"] = (
                "footer"
                if args.footer_only or args.retry_junk_footer
                else "full" if mod.uses_full_card(row.get("num", "")) else "chrome"
            )
            t0 = time.perf_counter()
            try:
                if path is None:
                    raise FileNotFoundError("missing")
                with Image.open(path) as im:
                    rgb = im.convert("RGB")
                if args.footer_only or args.retry_junk_footer:
                    canvas = footer_canvas(rgb)
                    crop = "footer"
                    prev = (
                        ""
                        if args.footer_only
                        else str((prior.get(int(row["ct_id"])) or {}).get("text") or "")
                    )
                else:
                    canvas, crop = mod.western_text_canvas(rgb, row.get("num", ""))
                    prev = ""
                texts = ocr_lines(ocr, canvas)
                blob = "\n".join(texts)
                if (
                    not args.footer_only
                    and not args.retry_junk_footer
                    and mod.english_ocr_is_junk(blob)
                    and not ILLUS_RE.search(blob)
                ):
                    extra = ocr_lines(ocr, footer_canvas(rgb))
                    extra_blob = "\n".join(extra)
                    if extra_blob.strip():
                        texts.extend(extra)
                        blob = f"{blob}\n{extra_blob}".strip()
                        crop = f"{crop}+footer"
                if prev:
                    blob = f"{prev}\n{blob}".strip()
                    crop = "chrome+footer"
                record["crop"] = crop
                record.update(
                    ok=True,
                    junk=mod.english_ocr_is_junk(blob),
                    text=blob[:1500],
                    conf=0,
                    s=round(time.perf_counter() - t0, 3),
                    file=path.name,
                    lines=len(texts),
                )
            except Exception as exc:
                record.update(
                    ok=False,
                    junk=True,
                    text="",
                    conf=0,
                    s=round(time.perf_counter() - t0, 3),
                    err=f"{type(exc).__name__}: {exc}",
                )
            progress.write(json.dumps(record, ensure_ascii=False) + "\n")
            progress.flush()
            if not record.get("ok"):
                fail += 1
            elif record.get("junk"):
                junk += 1
            else:
                ok += 1
            if index % 10 == 0 or index <= 3 or index == len(todo):
                elapsed = time.time() - started
                rate = index / elapsed if elapsed else 0
                print(
                    f"{args.device} {index}/{len(todo)} "
                    f"ok={ok} junk={junk} fail={fail} "
                    f"{rate:.2f}/s last={record.get('s')}s "
                    f"eta={(len(todo)-index)/rate/60 if rate else 0:.1f}m",
                    flush=True,
                )

    # ROCM EP allocator aborts in atexit ("corrupted size vs prev_size").
    os._exit(0)


if __name__ == "__main__":
    main()
