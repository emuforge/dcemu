#!/usr/bin/env python3
"""Cluster dcemu-lab sweep results by telemetry signature and diff against a baseline.

Reads a `dcemu-lab sweep` output directory (`<id>-<release>/sweep.json` entries,
or a flat JSON list at `results.json`), groups failing and anomalous titles into
actionable hardware/HLE buckets, optionally compares against a baseline sweep
directory (`--compare`), prints a concise Markdown summary to stdout, and
optionally writes structured JSON via `--out`.

Uses only the Python 3 standard library. Run with `PYTHONDONTWRITEBYTECODE=1`
(or `python3 -B`) to avoid leaving `__pycache__` inside the repository.
"""

from __future__ import annotations

import argparse
import json
import re
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

EARLY_BLACK_CUTOFF_SECS = 15.0


def load_sweep_entries(sweep_dir: Path) -> list[dict[str, Any]]:
    """Load all per-release `sweep.json` records from a `dcemu-lab sweep` directory."""
    if not sweep_dir.exists():
        raise FileNotFoundError(f"sweep directory not found: {sweep_dir}")

    flat_results = sweep_dir / "results.json"
    if flat_results.is_file():
        data = json.loads(flat_results.read_text(encoding="utf-8"))
        if isinstance(data, list):
            return [normalize_entry(d, d.get("dir", d.get("id", ""))) for d in data]

    entries: list[dict[str, Any]] = []
    for child in sorted(sweep_dir.iterdir()):
        if not child.is_dir():
            continue
        sweep_file = child / "sweep.json"
        if not sweep_file.is_file():
            continue
        raw = json.loads(sweep_file.read_text(encoding="utf-8"))
        entries.append(normalize_entry(raw, child.name))
    return entries


def normalize_entry(raw: dict[str, Any], dir_name: str) -> dict[str, Any]:
    """Normalize optional telemetry fields to predictable Python types."""
    return {
        "dir": dir_name,
        "id": str(raw.get("id") or ""),
        "release": str(raw.get("release") or ""),
        "name": str(raw.get("name") or dir_name),
        "commit": str(raw.get("commit") or ""),
        "backend": str(raw.get("backend") or ""),
        "outcome": str(raw.get("outcome") or ""),
        "why": str(raw.get("why") or ""),
        "boot_file": str(raw.get("boot_file") or ""),
        "area_symbols": str(raw.get("area_symbols") or ""),
        "product_number": str(raw.get("product_number") or ""),
        "is_wince": bool(raw.get("is_wince")),
        "mmu_enabled": bool(raw.get("mmu_enabled")),
        "halted": bool(raw.get("halted")),
        "went_black": bool(raw.get("went_black")),
        "first_picture": raw.get("first_picture"),
        "last_picture": raw.get("last_picture"),
        "scenes": int(raw.get("scenes") or 0),
        "tail_static_seconds": raw.get("tail_static_seconds"),
        "final_pc": raw.get("final_pc"),
        "renders": int(raw.get("renders") or 0),
        "syscalls": int(raw.get("syscalls") or 0),
        "ta_packets": int(raw.get("ta_packets") or 0),
        "yuv_packets": int(raw.get("yuv_packets") or 0),
        "ch2_dmas": int(raw.get("ch2_dmas") or 0),
        "g1_dmas": int(raw.get("g1_dmas") or 0),
        "g2_dmas": int(raw.get("g2_dmas") or 0),
        "pvr_dmas": int(raw.get("pvr_dmas") or 0),
        "sort_dmas": int(raw.get("sort_dmas") or 0),
        "maple_dmas": int(raw.get("maple_dmas") or 0),
        "vblanks": int(raw.get("vblanks") or 0),
        "audio_peak": int(raw.get("audio_peak") or 0),
        "jit_blocks": int(raw.get("jit_blocks") or 0),
        "avg_fps": raw.get("avg_fps"),
        "wall_seconds": raw.get("wall_seconds"),
        "scif_output": str(raw.get("scif_output") or ""),
    }


def has_picture(entry: dict[str, Any]) -> bool:
    return entry["outcome"] == "running" and entry["first_picture"] is not None


def is_early_went_black(entry: dict[str, Any]) -> bool:
    lp = entry["last_picture"]
    return (
        has_picture(entry)
        and entry["went_black"]
        and isinstance(lp, (int, float))
        and float(lp) < EARLY_BLACK_CUTOFF_SECS
    )


def parse_hex_pc(pc: Any) -> int | None:
    if isinstance(pc, int):
        return pc
    if isinstance(pc, str) and pc.strip():
        try:
            return int(pc.strip(), 16)
        except ValueError:
            return None
    return None


def looks_unlicensed_or_browser(entry: dict[str, Any]) -> bool:
    boot = entry["boot_file"].upper()
    prod = entry["product_number"].upper()
    scif = entry["scif_output"]
    name = entry["name"].upper()
    if boot.endswith(".DAT") or boot.startswith("WWW") or boot == "PROLOGO.BIN":
        return True
    if prod in ("", "FCD", "T0000", "T-00000") or prod.startswith("0000"):
        return True
    if "KallistiOS" in scif or "PlanetWeb" in scif:
        return True
    if "WEB BROWSER" in name or "ACTION REPLAY" in name or "XPLODER" in name:
        return True
    return False


def classify_no_picture(entry: dict[str, Any]) -> str:
    """Assign a running no-picture entry to a telemetry-signature bucket."""
    pc_val = parse_hex_pc(entry["final_pc"])
    if entry["is_wince"]:
        if not entry["mmu_enabled"]:
            return "wince_pre_mmu"
        if entry["renders"] == 0:
            return "wince_mmu_zero_renders"
        return "wince_mmu_rendered_black"

    if looks_unlicensed_or_browser(entry):
        if entry["boot_file"].upper().startswith("WWW"):
            return "unlicensed_datel_fb_direct"
        if entry["boot_file"].upper().endswith(".DAT"):
            return "unlicensed_custom_bootstrap_dat"
        if entry["renders"] == 0:
            return "unlicensed_browser_homebrew_zero_renders"
        return "unlicensed_browser_homebrew_rendered_black"

    if entry["renders"] > 0:
        if entry["yuv_packets"] > 0:
            return "kamui2_pvr2_rendered_black_with_yuv"
        return "kamui2_pvr2_rendered_black"

    if entry["ch2_dmas"] > 0:
        return "kamui2_pvr2_ch2_nonzero_zero_renders"

    if pc_val is not None and 0x8C00_F000 <= pc_val <= 0x8C00_FFFF:
        return "gdrom_bios_ip_bin_early_stall"

    if entry["vblanks"] >= 100 or entry["syscalls"] > 0:
        return "gdrom_bios_vblank_or_syscall_stall"

    return "other_no_picture"


def classify_went_black(entry: dict[str, Any]) -> str:
    """Separate real early-stall went_black titles from normal late fades."""
    if entry["is_wince"]:
        return "wince_went_black"
    if entry["mmu_enabled"]:
        return "non_wince_mmu_went_black"
    if entry["halted"]:
        return "halted_went_black"
    lp = entry["last_picture"]
    if isinstance(lp, (int, float)) and float(lp) < EARLY_BLACK_CUTOFF_SECS:
        return "stuck_black_early_lp_lt_15s"
    return "late_fade_or_transition_lp_ge_15s"


def normalize_title_key(name: str) -> str:
    """Collapse regional/version suffixes to spot passing regional siblings."""
    cleaned = re.sub(r"\([^)]*\)", " ", name.upper())
    cleaned = re.sub(r"[^A-Z0-9]+", " ", cleaned).strip()
    cleaned = re.sub(r"\b(DISC|CD|VOL|VER|REV|DEMO|TRIAL|SAMPLE)\s*\d*\b", "", cleaned)
    return re.sub(r"\s+", " ", cleaned).strip()


def compact_record(entry: dict[str, Any]) -> dict[str, Any]:
    """Keep the highest-signal fields for structured JSON output."""
    return {
        "dir": entry["dir"],
        "name": entry["name"],
        "boot_file": entry["boot_file"],
        "area_symbols": entry["area_symbols"],
        "product_number": entry["product_number"],
        "outcome": entry["outcome"],
        "why": entry["why"],
        "is_wince": entry["is_wince"],
        "mmu_enabled": entry["mmu_enabled"],
        "halted": entry["halted"],
        "went_black": entry["went_black"],
        "first_picture": entry["first_picture"],
        "last_picture": entry["last_picture"],
        "scenes": entry["scenes"],
        "final_pc": entry["final_pc"],
        "renders": entry["renders"],
        "syscalls": entry["syscalls"],
        "ta_packets": entry["ta_packets"],
        "yuv_packets": entry["yuv_packets"],
        "ch2_dmas": entry["ch2_dmas"],
        "g1_dmas": entry["g1_dmas"],
        "g2_dmas": entry["g2_dmas"],
        "maple_dmas": entry["maple_dmas"],
        "vblanks": entry["vblanks"],
        "audio_peak": entry["audio_peak"],
        "avg_fps": entry["avg_fps"],
    }


def summarize_sweep(entries: list[dict[str, Any]]) -> dict[str, Any]:
    """Compute top-level metrics and telemetry buckets for a single sweep."""
    total = len(entries)
    running = [e for e in entries if e["outcome"] == "running"]
    non_running = [e for e in entries if e["outcome"] != "running"]
    picture = [e for e in running if e["first_picture"] is not None]
    nothing = [e for e in running if e["first_picture"] is None]
    wince_all = [e for e in entries if e["is_wince"]]
    wince_pic = [e for e in wince_all if has_picture(e)]
    zero_renders = [e for e in running if e["renders"] == 0]
    went_black = [e for e in picture if e["went_black"]]
    audible = [e for e in running if e["audio_peak"] > 0]
    silent = [e for e in running if e["audio_peak"] == 0]
    halted = [e for e in running if e["halted"]]

    fps_vals = [float(e["avg_fps"]) for e in running if isinstance(e["avg_fps"], (int, float))]
    fps_median = round(statistics.median(fps_vals), 1) if fps_vals else None
    fps_mean = round(statistics.mean(fps_vals), 1) if fps_vals else None
    fps_min = round(min(fps_vals), 1) if fps_vals else None
    fps_under_60 = sum(1 for v in fps_vals if v < 60.0)

    outcome_counts = Counter(e["outcome"] for e in non_running)
    commits = Counter(e["commit"] for e in entries if e["commit"])
    backends = Counter(e["backend"] for e in entries if e["backend"])

    non_running_buckets: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for e in non_running:
        non_running_buckets[e["outcome"]].append(compact_record(e))

    no_picture_buckets: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for e in nothing:
        no_picture_buckets[classify_no_picture(e)].append(compact_record(e))

    went_black_buckets: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for e in went_black:
        went_black_buckets[classify_went_black(e)].append(compact_record(e))

    silent_patterns: dict[str, int] = {
        "silent_with_g2_dma": sum(1 for e in silent if e["g2_dmas"] > 0),
        "silent_no_g2_dma_pal_only": sum(
            1 for e in silent if e["g2_dmas"] == 0 and e["area_symbols"].strip().upper() == "E"
        ),
        "silent_no_g2_dma_other": sum(
            1 for e in silent if e["g2_dmas"] == 0 and e["area_symbols"].strip().upper() != "E"
        ),
    }

    passing_keys: dict[str, list[str]] = defaultdict(list)
    for e in picture:
        k = normalize_title_key(e["name"])
        if len(k) >= 4:
            passing_keys[k].append(f"{e['name']} ({e['area_symbols'] or '?'})")

    regional_splits: list[dict[str, Any]] = []
    for e in nothing + non_running:
        k = normalize_title_key(e["name"])
        if k in passing_keys:
            regional_splits.append(
                {
                    "failing_dir": e["dir"],
                    "failing_name": e["name"],
                    "failing_area": e["area_symbols"],
                    "passing_siblings": passing_keys[k][:4],
                }
            )

    pct = lambda n, d: round((100.0 * n / d), 2) if d else 0.0

    return {
        "metadata": {
            "commits": dict(commits.most_common(3)),
            "backends": dict(backends.most_common(3)),
        },
        "summary": {
            "total_releases": total,
            "picture": len(picture),
            "picture_pct": pct(len(picture), total),
            "nothing": len(nothing),
            "nothing_pct": pct(len(nothing), total),
            "non_running": len(non_running),
            "non_running_by_outcome": dict(sorted(outcome_counts.items())),
            "wince_total": len(wince_all),
            "wince_picture": len(wince_pic),
            "wince_picture_pct": pct(len(wince_pic), len(wince_all)),
            "zero_renders": len(zero_renders),
            "went_black": len(went_black),
            "audible": len(audible),
            "silent": len(silent),
            "halted": len(halted),
            "avg_fps_median": fps_median,
            "avg_fps_mean": fps_mean,
            "avg_fps_min": fps_min,
            "fps_under_60": fps_under_60,
        },
        "non_running_buckets": dict(sorted(non_running_buckets.items())),
        "no_picture_buckets": dict(sorted(no_picture_buckets.items())),
        "went_black_buckets": dict(sorted(went_black_buckets.items())),
        "silent_patterns": silent_patterns,
        "regional_sibling_splits": regional_splits,
    }


def compare_sweeps(
    current: list[dict[str, Any]], baseline: list[dict[str, Any]]
) -> dict[str, Any]:
    """Diff current sweep entries against a baseline sweep keyed by release dir."""
    cur_map = {e["dir"]: e for e in current}
    base_map = {e["dir"]: e for e in baseline}
    common = sorted(set(cur_map) & set(base_map))

    fixed_picture: list[dict[str, Any]] = []
    regressed_picture: list[dict[str, Any]] = []
    early_black_fixed: list[dict[str, Any]] = []
    early_black_regressed: list[dict[str, Any]] = []
    audio_fixed = 0
    audio_regressed = 0

    for key in common:
        b = base_map[key]
        c = cur_map[key]
        b_pic = has_picture(b)
        c_pic = has_picture(c)

        if not b_pic and c_pic:
            fixed_picture.append(
                {
                    "dir": key,
                    "name": c["name"],
                    "baseline_bucket": (
                        b["outcome"] if b["outcome"] != "running" else classify_no_picture(b)
                    ),
                    "renders": c["renders"],
                    "audio_peak": c["audio_peak"],
                }
            )
        elif b_pic and not c_pic:
            regressed_picture.append(
                {
                    "dir": key,
                    "name": c["name"],
                    "area_symbols": c["area_symbols"],
                    "baseline_renders": b["renders"],
                    "baseline_g2_dmas": b["g2_dmas"],
                    "current_outcome": c["outcome"],
                    "current_bucket": (
                        c["outcome"] if c["outcome"] != "running" else classify_no_picture(c)
                    ),
                    "current_renders": c["renders"],
                    "current_g2_dmas": c["g2_dmas"],
                    "current_final_pc": c["final_pc"],
                }
            )

        b_eb = is_early_went_black(b)
        c_eb = is_early_went_black(c)
        if b_eb and not c_eb and c_pic:
            early_black_fixed.append({"dir": key, "name": c["name"]})
        elif b_pic and not b_eb and c_eb:
            early_black_regressed.append(
                {
                    "dir": key,
                    "name": c["name"],
                    "baseline_lp": b["last_picture"],
                    "current_lp": c["last_picture"],
                    "baseline_renders": b["renders"],
                    "current_renders": c["renders"],
                    "baseline_g2_dmas": b["g2_dmas"],
                    "current_g2_dmas": c["g2_dmas"],
                    "baseline_audio_peak": b["audio_peak"],
                    "current_audio_peak": c["audio_peak"],
                }
            )

        if b["audio_peak"] == 0 and c["audio_peak"] > 0:
            audio_fixed += 1
        elif b["audio_peak"] > 0 and c["audio_peak"] == 0:
            audio_regressed += 1

    return {
        "common_releases": len(common),
        "only_in_current": len(set(cur_map) - set(base_map)),
        "only_in_baseline": len(set(base_map) - set(cur_map)),
        "fixed_picture_count": len(fixed_picture),
        "regressed_picture_count": len(regressed_picture),
        "early_black_fixed_count": len(early_black_fixed),
        "early_black_regressed_count": len(early_black_regressed),
        "audio_fixed_count": audio_fixed,
        "audio_regressed_count": audio_regressed,
        "fixed_picture": fixed_picture,
        "regressed_picture": regressed_picture,
        "early_black_regressed": early_black_regressed,
    }


def format_markdown(
    report: dict[str, Any],
    base_report: dict[str, Any] | None = None,
    diff: dict[str, Any] | None = None,
) -> str:
    """Render a concise Markdown summary table and failure bucket breakdown."""
    s = report["summary"]
    lines: list[str] = []

    if base_report is not None and diff is not None:
        b = base_report["summary"]
        lines.append("## Sweep Comparison")
        lines.append("")
        lines.append("| Metric | Baseline | Current | Delta |")
        lines.append("|---|---:|---:|---:|")
        lines.append(
            f"| Unique releases | {b['total_releases']} | {s['total_releases']} "
            f"| {s['total_releases'] - b['total_releases']:+d} |"
        )
        lines.append(
            f"| Picture | {b['picture']} ({b['picture_pct']:.2f}%) "
            f"| {s['picture']} ({s['picture_pct']:.2f}%) "
            f"| {s['picture'] - b['picture']:+d} ({s['picture_pct'] - b['picture_pct']:+.2f} pp) |"
        )
        lines.append(
            f"| Nothing (no picture) | {b['nothing']} ({b['nothing_pct']:.2f}%) "
            f"| {s['nothing']} ({s['nothing_pct']:.2f}%) "
            f"| {s['nothing'] - b['nothing']:+d} |"
        )
        lines.append(
            f"| Non-running | {b['non_running']} | {s['non_running']} "
            f"| {s['non_running'] - b['non_running']:+d} |"
        )
        lines.append(
            f"| WinCE picture | {b['wince_picture']}/{b['wince_total']} ({b['wince_picture_pct']:.2f}%) "
            f"| {s['wince_picture']}/{s['wince_total']} ({s['wince_picture_pct']:.2f}%) "
            f"| {s['wince_picture'] - b['wince_picture']:+d} |"
        )
        lines.append(
            f"| went_black | {b['went_black']} | {s['went_black']} "
            f"| {s['went_black'] - b['went_black']:+d} |"
        )
        lines.append(
            f"| Audible / Silent | {b['audible']} / {b['silent']} "
            f"| {s['audible']} / {s['silent']} "
            f"| {s['audible'] - b['audible']:+d} audible |"
        )
        lines.append(
            f"| Median / Mean FPS | {b['avg_fps_median']} / {b['avg_fps_mean']} "
            f"| {s['avg_fps_median']} / {s['avg_fps_mean']} | |"
        )
        lines.append("")
        lines.append(
            f"Diff ({diff['common_releases']} shared releases): "
            f"+{diff['fixed_picture_count']} picture fixed, "
            f"-{diff['regressed_picture_count']} picture regressed, "
            f"+{diff['early_black_fixed_count']} early went_black fixed, "
            f"-{diff['early_black_regressed_count']} early went_black regressed, "
            f"+{diff['audio_fixed_count']} / -{diff['audio_regressed_count']} audio."
        )
        if diff["regressed_picture"]:
            lines.append("")
            lines.append("### Picture Regressions")
            for item in diff["regressed_picture"]:
                lines.append(
                    f"- `{item['name']}` ({item['area_symbols']}): "
                    f"ren {item['baseline_renders']} -> {item['current_renders']}, "
                    f"g2 {item['baseline_g2_dmas']} -> {item['current_g2_dmas']}, "
                    f"pc={item['current_final_pc']} ({item['current_bucket']})"
                )
        if diff["early_black_regressed"]:
            lines.append("")
            lines.append("### Early went_black Regressions (lp < 15s)")
            for item in diff["early_black_regressed"]:
                lines.append(
                    f"- `{item['name']}`: lp {item['baseline_lp']} -> {item['current_lp']}, "
                    f"ren {item['baseline_renders']} -> {item['current_renders']}, "
                    f"g2 {item['baseline_g2_dmas']} -> {item['current_g2_dmas']}"
                )
    else:
        lines.append("## Sweep Summary")
        lines.append("")
        lines.append("| Metric | Value |")
        lines.append("|---|---:|")
        lines.append(f"| Unique releases | {s['total_releases']} |")
        lines.append(f"| Picture | {s['picture']} ({s['picture_pct']:.2f}%) |")
        lines.append(f"| Nothing (no picture) | {s['nothing']} ({s['nothing_pct']:.2f}%) |")
        lines.append(f"| Non-running | {s['non_running']} |")
        lines.append(
            f"| WinCE picture | {s['wince_picture']}/{s['wince_total']} ({s['wince_picture_pct']:.2f}%) |"
        )
        lines.append(f"| zero_renders (running) | {s['zero_renders']} |")
        lines.append(f"| went_black | {s['went_black']} |")
        lines.append(f"| Audible / Silent | {s['audible']} / {s['silent']} |")
        lines.append(
            f"| Median / Mean / Min FPS | {s['avg_fps_median']} / {s['avg_fps_mean']} / {s['avg_fps_min']} |"
        )

    lines.append("")
    lines.append("### No-Picture Buckets")
    if not report["no_picture_buckets"]:
        lines.append("- None (0 running no-picture releases)")
    else:
        for bucket, items in sorted(
            report["no_picture_buckets"].items(), key=lambda kv: (-len(kv[1]), kv[0])
        ):
            sample = ", ".join(f"`{it['name']}`" for it in items[:4])
            more = f" (+{len(items) - 4} more)" if len(items) > 4 else ""
            lines.append(f"- `{bucket}` ({len(items)}): {sample}{more}")

    lines.append("")
    lines.append("### went_black Buckets")
    for bucket, items in sorted(
        report["went_black_buckets"].items(), key=lambda kv: (-len(kv[1]), kv[0])
    ):
        lines.append(f"- `{bucket}`: {len(items)}")

    return "\n".join(lines)


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Bucket dcemu-lab sweep telemetry signatures and diff against a baseline."
    )
    parser.add_argument(
        "sweep_dir",
        type=Path,
        help="Path to a dcemu-lab sweep output directory containing <id>-<release>/sweep.json.",
    )
    parser.add_argument(
        "--compare",
        type=Path,
        default=None,
        help="Optional baseline sweep directory to compute before-vs-after deltas and regressions.",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Optional JSON output path (e.g. buckets.json).",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    entries = load_sweep_entries(args.sweep_dir)
    if not entries:
        print(f"error: no sweep.json entries found under {args.sweep_dir}", file=sys.stderr)
        return 1

    report = summarize_sweep(entries)
    base_report = None
    diff = None
    if args.compare is not None:
        base_entries = load_sweep_entries(args.compare)
        if not base_entries:
            print(f"error: no sweep.json entries found under {args.compare}", file=sys.stderr)
            return 1
        base_report = summarize_sweep(base_entries)
        diff = compare_sweeps(entries, base_entries)
        report["comparison"] = diff

    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print(format_markdown(report, base_report, diff))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
