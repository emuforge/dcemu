#!/usr/bin/env python3
"""Analyze or compare 16-bit PCM WAV dumps from dcemu-dev --dump-wav.

Single-file mode reports sample rate, duration, per-channel RMS (dBFS), peak,
clipping count, DC offset, max adjacent sample jump (clicks/pops), and silence
gaps. Two-file mode additionally computes sample-aligned max diff, mean abs
diff, RMS diff, correlation, first diverging timestamp, and windowed RMS delta.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
import wave
from pathlib import Path
from typing import Any


def read_wav_i16(path: Path) -> tuple[int, int, list[int]]:
    with wave.open(str(path), "rb") as wf:
        channels = wf.getnchannels()
        sampwidth = wf.getsampwidth()
        rate = wf.getframerate()
        nframes = wf.getnframes()
        if sampwidth != 2:
            raise ValueError(f"{path}: expected 16-bit PCM WAV, got {sampwidth * 8}-bit")
        raw = wf.readframes(nframes)
    count = len(raw) // 2
    samples = list(struct.unpack(f"<{count}h", raw))
    return channels, rate, samples


def dbfs(val: float) -> float | str:
    if val <= 0.0:
        return "-inf"
    return round(20.0 * math.log10(val / 32768.0), 2)


def analyze_wav(
    path: Path, silence_thresh: int, silence_min_ms: float
) -> tuple[dict[str, Any], int, int, list[int]]:
    channels, rate, samples = read_wav_i16(path)
    nframes = len(samples) // max(1, channels)
    duration_s = nframes / max(1, rate)

    ch_stats: list[dict[str, Any]] = []
    for c in range(channels):
        ch_samples = samples[c::channels]
        n = len(ch_samples)
        if n == 0:
            ch_stats.append({"channel": c, "rms_dbfs": "-inf", "peak": 0})
            continue
        sq = 0
        acc = 0
        peak = 0
        clips = 0
        max_jump = 0
        prev = ch_samples[0]
        for s in ch_samples:
            acc += s
            sq += s * s
            a = -s if s < 0 else s
            if a > peak:
                peak = a
            if a >= 32767:
                clips += 1
            j = abs(s - prev)
            if j > max_jump:
                max_jump = j
            prev = s
        rms = math.sqrt(sq / n)
        ch_stats.append(
            {
                "channel": c,
                "rms": round(rms, 2),
                "rms_dbfs": dbfs(rms),
                "peak": peak,
                "peak_dbfs": dbfs(float(peak)),
                "dc_offset": round(acc / n, 2),
                "clipped_samples": clips,
                "max_sample_jump": max_jump,
            }
        )

    # Detect silence windows across all channels simultaneously.
    min_silent_frames = max(1, int(round((silence_min_ms / 1000.0) * rate)))
    silent_frames_total = 0
    silence_windows = 0
    longest_silence = 0
    run_len = 0
    for f in range(nframes):
        base = f * channels
        quiet = True
        for c in range(channels):
            if abs(samples[base + c]) > silence_thresh:
                quiet = False
                break
        if quiet:
            silent_frames_total += 1
            run_len += 1
        else:
            if run_len >= min_silent_frames:
                silence_windows += 1
                if run_len > longest_silence:
                    longest_silence = run_len
            run_len = 0
    if run_len >= min_silent_frames:
        silence_windows += 1
        if run_len > longest_silence:
            longest_silence = run_len

    info = {
        "file": str(path),
        "channels": channels,
        "sample_rate": rate,
        "frames": nframes,
        "duration_s": round(duration_s, 3),
        "active_pct": round(((nframes - silent_frames_total) * 100.0) / max(1, nframes), 2),
        "silence_windows": silence_windows,
        "longest_silence_ms": round((longest_silence * 1000.0) / max(1, rate), 1),
        "per_channel": ch_stats,
    }
    return info, channels, rate, samples


def compare_wavs(
    ch_a: int,
    rate_a: int,
    s_a: list[int],
    ch_b: int,
    rate_b: int,
    s_b: list[int],
    window_ms: float,
) -> dict[str, Any]:
    if ch_a != ch_b or rate_a != rate_b:
        return {
            "format_mismatch": True,
            "format_a": f"{ch_a}ch @ {rate_a}Hz",
            "format_b": f"{ch_b}ch @ {rate_b}Hz",
        }
    n = min(len(s_a), len(s_b))
    max_diff = 0
    sum_abs = 0
    sum_sq = 0
    sum_a2 = 0
    sum_b2 = 0
    dot = 0
    first_diff_idx: int | None = None

    for i in range(n):
        a = s_a[i]
        b = s_b[i]
        d = abs(a - b)
        if d > 0 and first_diff_idx is None:
            first_diff_idx = i
        if d > max_diff:
            max_diff = d
        sum_abs += d
        sum_sq += d * d
        sum_a2 += a * a
        sum_b2 += b * b
        dot += a * b

    rms_diff = math.sqrt(sum_sq / max(1, n))
    denom = math.sqrt(sum_a2 * sum_b2)
    corr = round(dot / denom, 6) if denom > 0.0 else (1.0 if sum_sq == 0 else 0.0)

    win_samples = max(ch_a, int(round((window_ms / 1000.0) * rate_a)) * ch_a)
    windows: list[dict[str, Any]] = []
    for off in range(0, n, win_samples):
        end = min(n, off + win_samples)
        cnt = end - off
        w_a2 = 0
        w_b2 = 0
        w_d2 = 0
        for i in range(off, end):
            a = s_a[i]
            b = s_b[i]
            w_a2 += a * a
            w_b2 += b * b
            d = a - b
            w_d2 += d * d
        windows.append(
            {
                "start_ms": round((off / ch_a) * 1000.0 / rate_a, 1),
                "rms_a_dbfs": dbfs(math.sqrt(w_a2 / cnt)),
                "rms_b_dbfs": dbfs(math.sqrt(w_b2 / cnt)),
                "rms_diff_dbfs": dbfs(math.sqrt(w_d2 / cnt)),
            }
        )

    first_diff_ms = (
        None
        if first_diff_idx is None
        else round((first_diff_idx // ch_a) * 1000.0 / rate_a, 3)
    )
    return {
        "compared_samples": n,
        "length_diff_samples": abs(len(s_a) - len(s_b)),
        "exact_match": len(s_a) == len(s_b) and max_diff == 0,
        "max_sample_diff": max_diff,
        "mean_abs_diff": round(sum_abs / max(1, n), 4),
        "rms_diff": round(rms_diff, 4),
        "rms_diff_dbfs": dbfs(rms_diff),
        "correlation": corr,
        "first_diff_sample": first_diff_idx,
        "first_diff_ms": first_diff_ms,
        "windows": windows,
    }


def print_single(label: str, info: dict[str, Any]) -> None:
    print(
        f"[{label}] {info['file']} | {info['channels']}ch {info['sample_rate']}Hz "
        f"{info['frames']} frames ({info['duration_s']:.3f}s) | "
        f"active={info['active_pct']:.1f}% silence_gaps={info['silence_windows']} "
        f"(longest={info['longest_silence_ms']:.1f}ms)"
    )
    for ch in info["per_channel"]:
        print(
            f"  ch{ch['channel']}: rms={ch['rms_dbfs']} dBFS  peak={ch['peak']} ({ch['peak_dbfs']} dBFS)  "
            f"dc={ch['dc_offset']:+.1f}  clips={ch['clipped_samples']}  max_jump={ch['max_sample_jump']}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Inspect one WAV file or compare two WAV dumps from dcemu-dev --dump-wav."
    )
    parser.add_argument("wav_a", type=Path, help="Primary WAV file")
    parser.add_argument("wav_b", type=Path, nargs="?", help="Optional second WAV file to compare")
    parser.add_argument(
        "--silence-thresh",
        type=int,
        default=16,
        help="Abs sample amplitude at or below which a sample counts as silent (default: 16)",
    )
    parser.add_argument(
        "--silence-ms",
        type=float,
        default=50.0,
        help="Minimum contiguous silence window in ms to report (default: 50.0)",
    )
    parser.add_argument(
        "--window-ms",
        type=float,
        default=500.0,
        help="Window duration in ms for two-file RMS comparison table (default: 500.0)",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    try:
        info_a, ch_a, rate_a, s_a = analyze_wav(args.wav_a, args.silence_thresh, args.silence_ms)
        if args.wav_b is not None:
            info_b, ch_b, rate_b, s_b = analyze_wav(
                args.wav_b, args.silence_thresh, args.silence_ms
            )
            diff = compare_wavs(ch_a, rate_a, s_a, ch_b, rate_b, s_b, args.window_ms)
        else:
            info_b = None
            diff = None
    except Exception as exc:
        print(f"diff_audio: {exc}", file=sys.stderr)
        return 2

    if args.json:
        out: dict[str, Any] = {"a": info_a}
        if info_b is not None:
            out["b"] = info_b
            out["diff"] = diff
        print(json.dumps(out, indent=2))
        return 0

    print_single("A", info_a)
    if info_b is not None and diff is not None:
        print_single("B", info_b)
        if diff.get("format_mismatch"):
            print(f"\nFORMAT MISMATCH: {diff['format_a']} vs {diff['format_b']}")
            return 1
        print(
            f"\nDiff: exact={diff['exact_match']} max_diff={diff['max_sample_diff']} "
            f"mean_abs={diff['mean_abs_diff']:.3f} rms_diff={diff['rms_diff_dbfs']} dBFS "
            f"corr={diff['correlation']} first_diff_ms={diff['first_diff_ms']}"
        )
        if diff["windows"]:
            print(f"\nWindows ({args.window_ms:.0f} ms):")
            for w in diff["windows"]:
                print(
                    f"  t={w['start_ms']:7.1f} ms | A={str(w['rms_a_dbfs']):>7} dBFS | "
                    f"B={str(w['rms_b_dbfs']):>7} dBFS | diff={str(w['rms_diff_dbfs']):>7} dBFS"
                )
    return 0


if __name__ == "__main__":
    sys.exit(main())
