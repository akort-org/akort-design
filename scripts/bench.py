#!/usr/bin/env python3
"""Repeatable cold/warm and GPU/CPU benchmark runner for akort-design."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 2
REPO_ROOT = Path(__file__).resolve().parent.parent
BUNDLED_FIXTURE = Path("tests/fixtures/minimal.akdesign")
OPTIONAL_FIXTURES = (Path("tests/fixtures/kitchen_sink.fig"), Path("tests/fixtures/openpencil_golden.fig"))
DEFAULT_BIN_CANDIDATES = (Path("target/release/akort-design"), Path("target/profiling/akort-design"))
MEASUREMENT_ORDER = ("gpu_cold", "gpu_warm", "cpu_cold", "cpu_warm")


class BenchError(RuntimeError):
    pass


@dataclass(frozen=True)
class CaseSpec:
    name: str
    path: Path
    fixture_label: str


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def nearest_rank_p95(values: list[float]) -> float:
    ordered = sorted(values)
    return ordered[max(0, min(len(ordered) - 1, math.ceil(0.95 * len(ordered)) - 1))]


def summarize_wall(values: list[float]) -> dict[str, float]:
    return {
        "median": round(statistics.median(values), 3),
        "p95": round(nearest_rank_p95(values), 3),
        "min": round(min(values), 3),
        "max": round(max(values), 3),
    }


def summarize_stages(samples: list[dict[str, Any]]) -> dict[str, dict[str, float]]:
    order: list[str] = []
    totals: dict[str, list[float]] = {}
    selfs: dict[str, list[float]] = {}
    for sample in samples:
        for entry in sample["stages"]:
            name = entry["stage"]
            if name not in totals:
                order.append(name)
                totals[name], selfs[name] = [], []
            totals[name].append(entry["total_ms"])
            selfs[name].append(entry["self_ms"])
    return {
        name: {"median_total_ms": round(statistics.median(totals[name]), 3), "median_self_ms": round(statistics.median(selfs[name]), 3)}
        for name in order
    }


def display_path(path: Path) -> str:
    try:
        return path.resolve().relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return str(path)


def sanitized_fixture_label(path: Path) -> str:
    try:
        return path.resolve().relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return path.name


def resolve_binary(explicit: str | None) -> Path:
    if explicit is not None:
        candidate = Path(explicit)
        if not candidate.is_file():
            raise BenchError(f"binary not found: {explicit}")
        if not os.access(candidate, os.X_OK):
            raise BenchError(f"binary is not executable: {explicit}")
        return candidate.resolve()
    for rel in DEFAULT_BIN_CANDIDATES:
        candidate = REPO_ROOT / rel
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    tried = ", ".join(p.as_posix() for p in DEFAULT_BIN_CANDIDATES)
    raise BenchError(f"no default binary found (checked {tried}); pass --bin PATH")


def query_binary_version(binary: Path, timeout: float) -> str:
    try:
        proc = subprocess.run([str(binary), "--version"], capture_output=True, text=True, timeout=timeout, check=False)
    except subprocess.TimeoutExpired as exc:
        raise BenchError(f"--version timed out after {timeout}s: {exc.stderr or ''}".strip()) from exc
    except OSError as exc:
        raise BenchError(f"failed to execute {binary}: {exc}") from exc
    if proc.returncode != 0:
        raise BenchError(f"--version exited with {proc.returncode}: {(proc.stderr or proc.stdout).strip()}")
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        raise BenchError("--version produced empty output")
    return lines[0]


def unique_name(base: str, used: set[str]) -> str:
    if base not in used:
        used.add(base)
        return base
    idx = 2
    while f"{base}-{idx}" in used:
        idx += 1
    used.add(f"{base}-{idx}")
    return f"{base}-{idx}"


def discover_cases(extra_figs: list[str], case_filters: list[str]) -> list[CaseSpec]:
    cases: list[CaseSpec] = []
    used: set[str] = set()
    bundled = REPO_ROOT / BUNDLED_FIXTURE
    if not bundled.is_file():
        raise BenchError(f"bundled fixture missing: {BUNDLED_FIXTURE.as_posix()}")
    cases.append(CaseSpec(unique_name(bundled.stem, used), bundled, BUNDLED_FIXTURE.as_posix()))

    for rel in OPTIONAL_FIXTURES:
        full = REPO_ROOT / rel
        if full.is_file():
            cases.append(CaseSpec(unique_name(full.stem, used), full, rel.as_posix()))
        else:
            print(f"SKIP optional fixture (missing): {rel.as_posix()}")

    for raw in extra_figs:
        fig_path = Path(raw)
        if not fig_path.is_file():
            raise BenchError(f"--fig file not found: {raw}")
        resolved = fig_path.resolve()
        cases.append(CaseSpec(unique_name(resolved.stem, used), resolved, sanitized_fixture_label(resolved)))

    if case_filters:
        lowered = [f.lower() for f in case_filters]
        filtered = [c for c in cases if any(f in c.name.lower() for f in lowered)]
        if not filtered:
            raise BenchError(f"--case {case_filters} matched no cases (available: {', '.join(c.name for c in cases)})")
        return filtered
    return cases


def _require_number(obj: dict[str, Any], key: str, ctx: str) -> float:
    val = obj.get(key)
    if isinstance(val, bool) or not isinstance(val, (int, float)) or not math.isfinite(val):
        raise BenchError(f"invalid numeric field `{key}` in {ctx}: {val!r}")
    return float(val)


def extract_fallback_reason(diagnostics: list[Any], backend_used: str) -> str:
    for item in diagnostics:
        if isinstance(item, dict) and str(item.get("code", "")).lower() == "gpufallbacktocpu":
            msg = str(item.get("message", "")).strip()
            if msg:
                return msg
    for item in diagnostics:
        if isinstance(item, dict) and "gpu" in str(item.get("code", "")).lower():
            msg = str(item.get("message", "")).strip()
            if msg:
                return msg
    return f"backend_used={backend_used} (no GpuFallbackToCpu diagnostic)"


def parse_render_output(stdout: str, wall_ms: float, label: str) -> tuple[dict[str, Any], list[Any]]:
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise BenchError(f"{label}: invalid JSON on stdout: {exc}") from exc
    if not isinstance(payload, dict):
        raise BenchError(f"{label}: expected JSON object on stdout")

    backend_raw = payload.get("backend_used")
    if not isinstance(backend_raw, str) or not backend_raw.strip():
        raise BenchError(f"{label}: missing `backend_used` in render JSON")
    profile = payload.get("profile")
    if not isinstance(profile, dict):
        raise BenchError(f"{label}: missing `profile` object in render JSON")
    raw_stages = profile.get("stages")
    if not isinstance(raw_stages, list):
        raise BenchError(f"{label}: missing `profile.stages` list in render JSON")

    stages: list[dict[str, Any]] = []
    for idx, item in enumerate(raw_stages):
        if not isinstance(item, dict) or not isinstance(item.get("stage"), str):
            raise BenchError(f"{label}: malformed stage entry at index {idx}")
        stages.append({
            "stage": item["stage"],
            "total_ms": round(_require_number(item, "total_ms", f"{label}.stages[{idx}]"), 3),
            "self_ms": round(_require_number(item, "self_ms", f"{label}.stages[{idx}]"), 3),
        })

    cache_raw, list_cache_raw, prof_wall = profile.get("cache"), payload.get("list_cache"), profile.get("wall_ms")
    profile_wall_ms = (
        round(float(prof_wall), 3)
        if not isinstance(prof_wall, bool) and isinstance(prof_wall, (int, float)) and math.isfinite(prof_wall)
        else None
    )
    diagnostics = payload.get("diagnostics") if isinstance(payload.get("diagnostics"), list) else []
    sample = {
        "wall_ms": round(wall_ms, 3),
        "profile_wall_ms": profile_wall_ms,
        "backend_used": backend_raw.strip().lower(),
        "cache": cache_raw.strip().lower() if isinstance(cache_raw, str) else None,
        "list_cache": list_cache_raw.strip().lower() if isinstance(list_cache_raw, str) else None,
        "stages": stages,
        "ops": profile.get("ops") if isinstance(profile.get("ops"), list) else [],
        "gpu_passes": profile.get("gpu_passes") if isinstance(profile.get("gpu_passes"), list) else [],
        "counters": profile.get("counters") if isinstance(profile.get("counters"), dict) else {},
        "notes": profile.get("notes") if isinstance(profile.get("notes"), list) else [],
    }
    return sample, diagnostics


def run_once(binary: Path, fixture_copy: Path, out_png: Path, backend: str, timeout: float, label: str) -> tuple[dict[str, Any], list[Any]]:
    # GPU measurements pass --backend auto so CPU-only builds classify via backend_used instead of aborting.
    cli_backend = "auto" if backend == "gpu" else backend
    cmd = [str(binary), "render", str(fixture_copy), "--backend", cli_backend, "--profile", "--json", "--out", str(out_png)]
    start = time.perf_counter()
    try:
        proc = subprocess.run(cmd, cwd=str(fixture_copy.parent), capture_output=True, text=True, timeout=timeout, check=False)
    except subprocess.TimeoutExpired as exc:
        err = exc.stderr.decode("utf-8", errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        raise BenchError(f"{label}: timed out after {timeout}s\nstderr: {err.strip()}") from exc
    except OSError as exc:
        raise BenchError(f"{label}: failed to start process: {exc}") from exc
    wall_ms = (time.perf_counter() - start) * 1000.0
    if proc.returncode != 0:
        raise BenchError(f"{label}: exited with code {proc.returncode}\nstderr: {proc.stderr.strip() or proc.stdout.strip()}")
    return parse_render_output(proc.stdout, wall_ms, label)


def clear_cache_dir(work_dir: Path) -> None:
    cache_dir = work_dir / ".akort"
    if cache_dir.exists():
        shutil.rmtree(cache_dir)


def check_cache_state(sample: dict[str, Any], expected: str, label: str, mismatches: list[dict[str, Any]], excluded: bool) -> bool:
    actual = sample["cache"]
    if actual != expected:
        suffix = " (excluded from stats)" if excluded else ""
        print(
            f"ERROR [cache mismatch] {label}: expected profile.cache={expected!r}, "
            f"got {actual!r} (list_cache={sample['list_cache']!r}){suffix}",
            file=sys.stderr,
        )
        mismatches.append({"label": label, "expected": expected, "actual": actual, "list_cache": sample["list_cache"]})
        return False
    return True


def measure_mode(
    binary: Path,
    case: CaseSpec,
    work_dir: Path,
    fixture_copy: Path,
    out_png: Path,
    backend: str,
    cache_mode: str,
    runs: int,
    warmup: int,
    timeout: float,
) -> dict[str, Any]:
    mismatches: list[dict[str, Any]] = []
    samples: list[dict[str, Any]] = []
    fallback_samples: list[dict[str, Any]] = []
    excluded_samples: list[dict[str, Any]] = []
    fallback_reasons: list[str] = []
    mode_tag = f"{case.name}/{backend}/{cache_mode}"

    def record_fallback(sample: dict[str, Any], diagnostics: list[Any], tag: str, note: str) -> None:
        reason = extract_fallback_reason(diagnostics, sample["backend_used"])
        if reason not in fallback_reasons:
            fallback_reasons.append(reason)
        print(f"WARNING [gpu fallback] {tag}: {reason}{note}", file=sys.stderr)

    def check_unmeasured(sample: dict[str, Any], diagnostics: list[Any], expected_cache: str, tag: str) -> None:
        if backend == "gpu" and sample["backend_used"] != "gpu":
            record_fallback(sample, diagnostics, tag, "")
        else:
            check_cache_state(sample, expected_cache, tag, mismatches, excluded=False)

    if cache_mode == "cold":
        for idx in range(1, warmup + 1):
            clear_cache_dir(work_dir)
            tag = f"{mode_tag}/warmup#{idx}"
            s, d = run_once(binary, fixture_copy, out_png, backend, timeout, tag)
            check_unmeasured(s, d, "miss", tag)
    else:
        # Warm cache always requires one unmeasured fill run even when --warmup is 0.
        clear_cache_dir(work_dir)
        fill_tag = f"{mode_tag}/fill"
        s, d = run_once(binary, fixture_copy, out_png, backend, timeout, fill_tag)
        check_unmeasured(s, d, "miss", fill_tag)
        for idx in range(1, max(0, warmup - 1) + 1):
            tag = f"{mode_tag}/warmup#{idx}"
            s, d = run_once(binary, fixture_copy, out_png, backend, timeout, tag)
            check_unmeasured(s, d, "hit", tag)

    expected_cache = "miss" if cache_mode == "cold" else "hit"
    for idx in range(1, runs + 1):
        if cache_mode == "cold":
            clear_cache_dir(work_dir)
        run_label = f"{mode_tag}/run#{idx}"
        sample, diagnostics = run_once(binary, fixture_copy, out_png, backend, timeout, run_label)
        if backend == "gpu" and sample["backend_used"] != "gpu":
            record_fallback(sample, diagnostics, run_label, " (excluded from GPU numbers)")
            fallback_samples.append(sample)
            continue
        if not check_cache_state(sample, expected_cache, run_label, mismatches, excluded=True):
            excluded_samples.append(sample)
            continue
        samples.append(sample)

    status = "ok" if samples else ("invalid" if excluded_samples else "fallback")
    return {
        "backend": backend,
        "cache_mode": cache_mode,
        "status": status,
        "fallback": bool(fallback_samples),
        "fallback_backends": sorted({s["backend_used"] for s in fallback_samples}),
        "fallback_reasons": fallback_reasons,
        "cache_mismatches": mismatches,
        "excluded_cache_count": len(excluded_samples),
        "wall_ms": summarize_wall([s["wall_ms"] for s in samples]) if samples else None,
        "stages_ms": summarize_stages(samples) if samples else {},
        "samples": samples,
        "fallback_samples": fallback_samples,
        "excluded_samples": excluded_samples,
    }


def ordered_keys(keys: Any) -> list[str]:
    present = list(keys)
    return [k for k in MEASUREMENT_ORDER if k in present] + sorted(k for k in present if k not in MEASUREMENT_ORDER)


def format_table(headers: list[str], rows: list[list[str]], right_align: set[int]) -> str:
    widths = [len(h) for h in headers]
    for row in rows:
        for idx, cell in enumerate(row):
            widths[idx] = max(widths[idx], len(cell))

    def fmt_row(cells: list[str]) -> str:
        return "  ".join(cell.rjust(widths[i]) if i in right_align else cell.ljust(widths[i]) for i, cell in enumerate(cells))

    return "\n".join([fmt_row(headers), "  ".join("-" * w for w in widths), *(fmt_row(r) for r in rows)])


def print_run_report(report: dict[str, Any]) -> None:
    print(f"Binary version: {report['binary_version']}  (runs={report['runs']}, warmup={report['warmup']})")
    for case_name, case_data in report["cases"].items():
        print(f"\n=== Case: {case_name} ({case_data['fixture']}) ===")
        rows: list[list[str]] = []
        stage_rows: list[list[str]] = []
        for key in ordered_keys(case_data["measurements"].keys()):
            m = case_data["measurements"][key]
            mode_label = f"{m['backend']}/{m['cache_mode']}"
            excl = m.get("excluded_cache_count", 0)
            cache_note = f"EXCLUDED({excl})" if excl else (f"MISMATCH({len(m['cache_mismatches'])})" if m["cache_mismatches"] else "ok")
            if m["status"] == "invalid":
                rows.append([mode_label, "INVALID", cache_note, "-", "-", "-", "-"])
            elif m["wall_ms"] is None:
                fb = ",".join(m["fallback_backends"]) or "unknown"
                rows.append([mode_label, f"FALLBACK({fb})", cache_note, "-", "-", "-", "-"])
            else:
                status = f"partial-fb({len(m['fallback_samples'])})" if m["fallback"] else "ok"
                w = m["wall_ms"]
                rows.append([mode_label, status, cache_note, f"{w['median']:.2f}", f"{w['p95']:.2f}", f"{w['min']:.2f}", f"{w['max']:.2f}"])
            for stage_name, st in m["stages_ms"].items():
                stage_rows.append([mode_label, stage_name, f"{st['median_total_ms']:.2f}", f"{st['median_self_ms']:.2f}"])
        print(format_table(["Mode", "Status", "Cache", "Median ms", "p95 ms", "Min ms", "Max ms"], rows, {3, 4, 5, 6}))
        if stage_rows:
            print("\nStage medians:")
            print(format_table(["Mode", "Stage", "Total ms", "Self ms"], stage_rows, {2, 3}))


def collect_gpu_skip_reasons(report: dict[str, Any]) -> tuple[bool, list[str]]:
    any_skipped = False
    reasons: list[str] = []
    for case_data in report["cases"].values():
        for m in case_data["measurements"].values():
            if m["backend"] == "gpu" and m["status"] == "fallback":
                any_skipped = True
                for r in m.get("fallback_reasons", []):
                    if r not in reasons:
                        reasons.append(r)
    return any_skipped, reasons


def load_report(path_str: str) -> dict[str, Any]:
    try:
        raw = json.loads(Path(path_str).read_text(encoding="utf-8"))
    except OSError as exc:
        raise BenchError(f"cannot read {path_str}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise BenchError(f"invalid JSON in {path_str}: {exc}") from exc
    if not isinstance(raw, dict):
        raise BenchError(f"{path_str}: expected JSON object")
    version = raw.get("schema_version")
    if type(version) is not int or version != SCHEMA_VERSION:
        raise BenchError(f"{path_str}: unsupported schema_version {version!r} (expected {SCHEMA_VERSION})")
    if not isinstance(raw.get("cases"), dict):
        raise BenchError(f"{path_str}: missing `cases` object")
    return raw


def format_delta(before: float | None, after: float | None) -> tuple[str, str]:
    if before is None or after is None:
        return "-", "-"
    delta = after - before
    return f"{delta:+.2f}", ("n/a" if before == 0.0 else f"{(delta / before) * 100.0:+.1f}%")


def _measurement_label(m: dict[str, Any] | None) -> str | None:
    if m is None:
        return "-"
    if m.get("status") == "invalid":
        return "INVALID"
    if m.get("status") == "fallback" or m.get("wall_ms") is None:
        return "FALLBACK" if m.get("fallback") else "INVALID"
    return None


def compare_reports(before_path: str, after_path: str) -> None:
    before, after = load_report(before_path), load_report(after_path)
    print(
        f"Compare: before={before.get('binary_version', '?')} (runs={before.get('runs', '?')}) "
        f"-> after={after.get('binary_version', '?')} (runs={after.get('runs', '?')})"
    )
    before_cases, after_cases = before["cases"], after["cases"]
    all_cases = list(before_cases.keys()) + [c for c in after_cases.keys() if c not in before_cases]

    for case_name in all_cases:
        b_case, a_case = before_cases.get(case_name), after_cases.get(case_name)
        side_note = " [after only]" if b_case is None else (" [before only]" if a_case is None else "")
        print(f"\n=== Case: {case_name}{side_note} ===")
        if isinstance(b_case, dict) and isinstance(a_case, dict):
            b_sha, a_sha = b_case.get("fixture_sha256"), a_case.get("fixture_sha256")
            if not isinstance(b_sha, str) or not isinstance(a_sha, str) or b_sha != a_sha:
                warn = (
                    f"WARNING: fixture SHA-256 differs for case '{case_name}' "
                    f"(before={str(b_sha)[:12]}, after={str(a_sha)[:12]}); skipping deltas."
                )
                print(warn)
                print(warn, file=sys.stderr)
                continue

        b_meas = b_case.get("measurements", {}) if isinstance(b_case, dict) else {}
        a_meas = a_case.get("measurements", {}) if isinstance(a_case, dict) else {}
        rows: list[list[str]] = []

        for key in ordered_keys(set(b_meas.keys()) | set(a_meas.keys())):
            bm, am = b_meas.get(key), a_meas.get(key)
            mode_label = key.replace("_", "/")
            b_tag, a_tag = _measurement_label(bm), _measurement_label(am)
            bw = None if b_tag is not None else float(bm["wall_ms"]["median"])  # type: ignore[index]
            aw = None if a_tag is not None else float(am["wall_ms"]["median"])  # type: ignore[index]
            d_ms, d_pct = format_delta(bw, aw)
            rows.append([mode_label, "wall", b_tag if bw is None else f"{bw:.2f}", a_tag if aw is None else f"{aw:.2f}", d_ms, d_pct])

            b_stages = bm.get("stages_ms", {}) if isinstance(bm, dict) and b_tag is None else {}
            a_stages = am.get("stages_ms", {}) if isinstance(am, dict) and a_tag is None else {}
            for stage in list(b_stages.keys()) + [s for s in a_stages.keys() if s not in b_stages]:
                bs = float(b_stages[stage]["median_total_ms"]) if stage in b_stages else None
                as_ = float(a_stages[stage]["median_total_ms"]) if stage in a_stages else None
                ds, dp = format_delta(bs, as_)
                b_cell = f"{bs:.2f}" if bs is not None else (b_tag if b_tag in ("INVALID", "FALLBACK") else "-")
                a_cell = f"{as_:.2f}" if as_ is not None else (a_tag if a_tag in ("INVALID", "FALLBACK") else "-")
                rows.append([mode_label, stage, b_cell, a_cell, ds, dp])

        print(format_table(["Mode", "Metric", "Before ms", "After ms", "Delta ms", "Delta %"], rows, {2, 3, 4, 5}))


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Repeatable cold/warm and GPU/CPU benchmark runner for akort-design. "
            "Wall time is measured around each process; p95 uses the nearest-rank method "
            "(sorted[ceil(0.95 * n) - 1])."
        ),
    )
    parser.add_argument("--bin", dest="binary", metavar="PATH", help="Path to akort-design binary (default: target/release/akort-design, else target/profiling/akort-design)")
    parser.add_argument("--runs", type=int, default=5, help="Measured runs per mode (default: 5, min: 1)")
    parser.add_argument("--warmup", type=int, default=1, help="Unmeasured warmup runs per mode (default: 1)")
    parser.add_argument("--case", action="append", default=[], metavar="FILTER", help="Case name filter (substring match; repeatable)")
    parser.add_argument("--backend", choices=("cpu", "gpu", "both"), default="both", help="Backends to benchmark (default: both)")
    parser.add_argument("--timeout", type=float, default=120.0, help="Per-process timeout in seconds (default: 120)")
    parser.add_argument("--fig", action="append", default=[], metavar="PATH", help="Additional .fig (or .akd/.akdesign) fixture to benchmark (repeatable)")
    parser.add_argument("--save", metavar="FILE.json", help="Save benchmark results and raw samples to JSON")
    parser.add_argument("--compare", nargs=2, metavar=("BEFORE.json", "AFTER.json"), help="Compare two saved benchmark JSON files without running any benchmarks")
    return parser


def run_benchmarks(args: argparse.Namespace) -> int:
    if args.runs < 1:
        raise BenchError(f"--runs must be at least 1 (got {args.runs})")
    if args.warmup < 0:
        raise BenchError(f"--warmup must be >= 0 (got {args.warmup})")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        raise BenchError(f"--timeout must be a positive finite number (got {args.timeout})")

    binary = resolve_binary(args.binary)
    print(f"Using binary: {display_path(binary)}")
    binary_version = query_binary_version(binary, args.timeout)
    cases = discover_cases(args.fig, args.case)
    backends = ["gpu", "cpu"] if args.backend == "both" else [args.backend]

    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "binary_version": binary_version,
        "runs": args.runs,
        "warmup": args.warmup,
        "backends": backends,
        "p95_method": "nearest_rank",
        "cases": {},
    }

    with tempfile.TemporaryDirectory(prefix="akort-bench-") as tmp_root_str:
        tmp_root = Path(tmp_root_str)
        for case in cases:
            work_dir = tmp_root / case.name
            work_dir.mkdir(parents=True, exist_ok=True)
            fixture_copy = work_dir / case.path.name
            shutil.copy2(case.path, fixture_copy)
            out_png = tmp_root / f"{case.name}.png"
            measurements: dict[str, Any] = {}
            for backend in backends:
                for cache_mode in ("cold", "warm"):
                    measurements[f"{backend}_{cache_mode}"] = measure_mode(
                        binary, case, work_dir, fixture_copy, out_png, backend, cache_mode, args.runs, args.warmup, args.timeout
                    )
            report["cases"][case.name] = {
                "fixture": case.fixture_label,
                "fixture_sha256": sha256_file(case.path),
                "measurements": measurements,
            }

    print_run_report(report)
    if args.save:
        save_path = Path(args.save)
        save_path.parent.mkdir(parents=True, exist_ok=True)
        save_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"\nSaved benchmark report to {args.save}")

    any_gpu_skipped, reasons = collect_gpu_skip_reasons(report)
    if any_gpu_skipped:
        print(f"\nGPU skipped: {'; '.join(reasons) if reasons else 'GPU unavailable'}")
        if args.backend == "gpu":
            return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.compare:
            compare_reports(args.compare[0], args.compare[1])
            return 0
        return run_benchmarks(args)
    except BenchError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
