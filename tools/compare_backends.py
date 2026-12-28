#!/usr/bin/env python3
"""Compare dcemu-dev outputs across GPU (sw vs vk) or CPU (interp vs jit) backends.

Runs dcemu-dev twice on the same game image (cold boot or --load-state), parses
telemetry and timing, decodes captured PNG screenshots with standard-library
Python (no Pillow required), computes per-frame SHA-256 and RGB diff metrics,
and optionally writes amplified difference heatmaps.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import shlex
import struct
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path
from typing import Any


def paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png_rgb(path: Path) -> tuple[int, int, bytes]:
    """Decode an 8-bit non-interlaced RGB or RGBA PNG into packed RGB bytes."""
    raw = path.read_bytes()
    if raw[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path}: not a PNG file")
    pos = 8
    width = height = bit_depth = color_type = 0
    idat_parts: list[bytes] = []
    while pos + 8 <= len(raw):
        length, ctype = struct.unpack(">I4s", raw[pos : pos + 8])
        pos += 8
        chunk = raw[pos : pos + length]
        pos += length + 4  # skip CRC
        if ctype == b"IHDR":
            width, height, bit_depth, color_type, comp, filt, interlace = struct.unpack(
                ">IIBBBBB", chunk
            )
            if bit_depth != 8 or color_type not in (2, 6) or comp != 0 or filt != 0 or interlace != 0:
                raise ValueError(
                    f"{path}: unsupported PNG format (depth={bit_depth}, color={color_type}, interlace={interlace})"
                )
        elif ctype == b"IDAT":
            idat_parts.append(chunk)
        elif ctype == b"IEND":
            break

    bpp = 4 if color_type == 6 else 3
    stride = width * bpp
    decomp = zlib.decompress(b"".join(idat_parts))
    expected = (stride + 1) * height
    if len(decomp) < expected:
        raise ValueError(f"{path}: truncated PNG pixel data ({len(decomp)} < {expected})")

    prev = bytearray(stride)
    rgb = bytearray(width * height * 3)
    out_off = 0
    in_off = 0
    for _ in range(height):
        ftype = decomp[in_off]
        in_off += 1
        row = bytearray(decomp[in_off : in_off + stride])
        in_off += stride
        if ftype == 1:  # Sub
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif ftype == 2:  # Up
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif ftype == 3:  # Average
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:  # Paeth
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up_left = prev[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + paeth(left, prev[i], up_left)) & 0xFF
        elif ftype != 0:
            raise ValueError(f"{path}: unknown PNG filter type {ftype}")

        if bpp == 3:
            rgb[out_off : out_off + stride] = row
            out_off += stride
        else:
            for i in range(0, stride, 4):
                rgb[out_off] = row[i]
                rgb[out_off + 1] = row[i + 1]
                rgb[out_off + 2] = row[i + 2]
                out_off += 3
        prev = row
    return width, height, bytes(rgb)


def write_png_rgb(path: Path, width: int, height: int, rgb: bytes) -> None:
    stride = width * 3
    raw = bytearray((stride + 1) * height)
    for y in range(height):
        dst = y * (stride + 1)
        src = y * stride
        raw[dst] = 0
        raw[dst + 1 : dst + 1 + stride] = rgb[src : src + stride]
    comp = zlib.compress(bytes(raw), level=6)

    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", comp) + chunk(b"IEND", b"")
    path.write_bytes(png)


def compare_rgb(
    path_a: Path, path_b: Path, pixel_threshold: int, diff_out: Path | None
) -> dict[str, Any]:
    wa, ha, ra = decode_png_rgb(path_a)
    wb, hb, rb = decode_png_rgb(path_b)
    sha_a = hashlib.sha256(ra).hexdigest()[:16]
    sha_b = hashlib.sha256(rb).hexdigest()[:16]
    if (wa, ha) != (wb, hb):
        return {
            "resolution_a": f"{wa}x{ha}",
            "resolution_b": f"{wb}x{hb}",
            "sha256_a": sha_a,
            "sha256_b": sha_b,
            "resolution_mismatch": True,
        }

    pixels = wa * ha
    lit_a = 0
    lit_b = 0
    changed = 0
    max_diff = 0
    sum_abs = 0
    sum_sq = 0
    diff_img = bytearray(len(ra)) if diff_out is not None else None

    for i in range(0, len(ra), 3):
        r0, g0, b0 = ra[i], ra[i + 1], ra[i + 2]
        r1, g1, b1 = rb[i], rb[i + 1], rb[i + 2]
        if r0 > 4 or g0 > 4 or b0 > 4:
            lit_a += 1
        if r1 > 4 or g1 > 4 or b1 > 4:
            lit_b += 1
        dr = abs(r0 - r1)
        dg = abs(g0 - g1)
        db = abs(b0 - b1)
        m = dr if dr >= dg else dg
        if db > m:
            m = db
        if m > max_diff:
            max_diff = m
        if m > pixel_threshold:
            changed += 1
        sum_abs += dr + dg + db
        sum_sq += dr * dr + dg * dg + db * db
        if diff_img is not None:
            if m > pixel_threshold:
                amp = min(255, m * 4)
                diff_img[i] = amp
                diff_img[i + 1] = 0
                diff_img[i + 2] = amp // 3
            else:
                gray = (r0 + g0 + b0) // 12
                diff_img[i] = gray
                diff_img[i + 1] = gray
                diff_img[i + 2] = gray

    if diff_out is not None and diff_img is not None:
        diff_out.parent.mkdir(parents=True, exist_ok=True)
        write_png_rgb(diff_out, wa, ha, bytes(diff_img))

    total_ch = max(1, pixels * 3)
    mean_abs = sum_abs / total_ch
    mse = sum_sq / total_ch
    psnr = float("inf") if mse == 0.0 else 10.0 * math.log10((255.0 * 255.0) / mse)
    return {
        "resolution": f"{wa}x{ha}",
        "sha256_a": sha_a,
        "sha256_b": sha_b,
        "exact_match": ra == rb,
        "non_black_a_pct": round((lit_a * 100.0) / max(1, pixels), 2),
        "non_black_b_pct": round((lit_b * 100.0) / max(1, pixels), 2),
        "changed_pixels": changed,
        "changed_pct": round((changed * 100.0) / max(1, pixels), 4),
        "max_channel_diff": max_diff,
        "mean_abs_diff": round(mean_abs, 4),
        "psnr_db": "inf" if math.isinf(psnr) else round(psnr, 2),
    }


def parse_dev_stdout(stdout: str) -> dict[str, Any]:
    parsed: dict[str, Any] = {}
    for line in stdout.splitlines():
        if line.startswith("ran "):
            m = re.search(
                r"ran (\d+) frames in ([0-9.]+)s \(([0-9.]+) fps\) \| cpu=(\S+) gpu=(\S+) res=(\S+) non_black=([0-9.]+)%",
                line,
            )
            if m:
                parsed["frames"] = int(m.group(1))
                parsed["elapsed_s"] = float(m.group(2))
                parsed["fps"] = float(m.group(3))
                parsed["cpu"] = m.group(4)
                parsed["gpu"] = m.group(5)
                parsed["res"] = m.group(6)
                parsed["non_black_pct"] = float(m.group(7))
        elif line.startswith("cpu: "):
            parsed["cpu_line"] = line[5:]
        elif line.startswith("telemetry: "):
            parsed["telemetry_line"] = line[11:]
        elif line.startswith("holly: "):
            parsed["holly_line"] = line[7:]
        elif line.startswith("jit: "):
            parsed["jit_line"] = line[5:]
    return parsed


def default_binary() -> Path:
    repo_root = Path(__file__).resolve().parent.parent
    for rel in ("target/release/dcemu-dev", "target/debug/dcemu-dev"):
        cand = repo_root / rel
        if cand.is_file():
            return cand
    return Path("dcemu-dev")


def run_side(
    binary: Path,
    game: Path,
    base_args: list[str],
    extra_args: list[str],
    shot_dir: Path,
) -> dict[str, Any]:
    cmd = [str(binary), "run", str(game), *base_args, *extra_args, "--screenshot-dir", str(shot_dir)]
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed (rc={proc.returncode}): {' '.join(cmd)}\n{proc.stderr.strip()}"
        )
    out = parse_dev_stdout(proc.stdout)
    out["cmd"] = cmd
    out["screenshots"] = sorted(shot_dir.glob("*.png"))
    return out


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Compare dcemu-dev screenshots and telemetry across GPU or CPU backends."
    )
    parser.add_argument("game", type=Path, help="Path to a Dreamcast disc image or ELF/BIN")
    parser.add_argument(
        "--mode",
        choices=("gpu", "cpu", "custom"),
        default="gpu",
        help="Comparison preset: gpu (sw vs vk), cpu (interp vs jit), or custom (--a-args/--b-args)",
    )
    parser.add_argument("--cpu", default="jit", help="Shared --cpu mode when --mode gpu (default: jit)")
    parser.add_argument("--gpu", default="sw", help="Shared --gpu mode when --mode cpu (default: sw)")
    parser.add_argument("--a-args", default="", help="Extra args for side A when --mode custom")
    parser.add_argument("--b-args", default="", help="Extra args for side B when --mode custom")
    parser.add_argument("--frames", type=int, default=60, help="Frames to run (default: 60)")
    parser.add_argument(
        "--screenshot-at",
        default="",
        help="Comma-separated frame numbers to capture (default: final frame)",
    )
    parser.add_argument("--load-state", type=Path, help="Optional savestate path for both runs")
    parser.add_argument("--tap", default="", help="Optional --tap BTN:FRAME[,...] input script")
    parser.add_argument("--scale", type=int, default=1, help="Render scale (default: 1)")
    parser.add_argument("--binary", type=Path, default=default_binary(), help="Path to dcemu-dev")
    parser.add_argument(
        "--pixel-threshold",
        type=int,
        default=2,
        help="Per-channel abs diff above which a pixel counts as changed (default: 2)",
    )
    parser.add_argument("--diff-dir", type=Path, help="Optional directory to save diff heatmap PNGs")
    parser.add_argument(
        "--max-mean-diff",
        type=float,
        default=None,
        help="Exit non-zero if any frame mean_abs_diff exceeds this threshold",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON report")
    args = parser.parse_args()

    if args.mode == "gpu":
        label_a, extra_a = "sw", ["--cpu", args.cpu, "--gpu", "sw"]
        label_b, extra_b = "vk", ["--cpu", args.cpu, "--gpu", "vk"]
    elif args.mode == "cpu":
        label_a, extra_a = "interp", ["--cpu", "interp", "--gpu", args.gpu]
        label_b, extra_b = "jit", ["--cpu", "jit", "--gpu", args.gpu]
    else:
        label_a, extra_a = "A", shlex.split(args.a_args)
        label_b, extra_b = "B", shlex.split(args.b_args)

    base_args = ["--frames", str(args.frames), "--scale", str(args.scale)]
    if args.screenshot_at:
        base_args.extend(["--screenshot-at", args.screenshot_at])
    if args.load_state is not None:
        base_args.extend(["--load-state", str(args.load_state)])
    if args.tap:
        base_args.extend(["--tap", args.tap])

    with tempfile.TemporaryDirectory(prefix="dcemu-cmp-") as tmp:
        dir_a = Path(tmp) / "a"
        dir_b = Path(tmp) / "b"
        try:
            res_a = run_side(args.binary, args.game, base_args, extra_a, dir_a)
            res_b = run_side(args.binary, args.game, base_args, extra_b, dir_b)
        except Exception as exc:
            print(f"compare_backends: {exc}", file=sys.stderr)
            return 2

        shots_a = {p.name: p for p in res_a["screenshots"]}
        shots_b = {p.name: p for p in res_b["screenshots"]}
        common = sorted(set(shots_a) & set(shots_b))
        frame_diffs: list[dict[str, Any]] = []
        failed_threshold = False

        for name in common:
            diff_out = (args.diff_dir / f"diff_{name}") if args.diff_dir is not None else None
            stats = compare_rgb(shots_a[name], shots_b[name], args.pixel_threshold, diff_out)
            stats["frame_file"] = name
            frame_diffs.append(stats)
            if (
                args.max_mean_diff is not None
                and not stats.get("resolution_mismatch")
                and stats["mean_abs_diff"] > args.max_mean_diff
            ):
                failed_threshold = True

    report = {
        "mode": args.mode,
        "label_a": label_a,
        "label_b": label_b,
        "side_a": {k: v for k, v in res_a.items() if k != "screenshots"},
        "side_b": {k: v for k, v in res_b.items() if k != "screenshots"},
        "frames": frame_diffs,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(
            f"[{label_a}] {res_a.get('fps', 0):.1f} fps | res={res_a.get('res')} | "
            f"{res_a.get('cpu_line', '')}"
        )
        print(f"    telemetry: {res_a.get('telemetry_line', '')}")
        print(
            f"[{label_b}] {res_b.get('fps', 0):.1f} fps | res={res_b.get('res')} | "
            f"{res_b.get('cpu_line', '')}"
        )
        print(f"    telemetry: {res_b.get('telemetry_line', '')}")
        if res_a.get("cpu_line") != res_b.get("cpu_line"):
            print("NOTE: final CPU state differs between runs")
        if res_a.get("telemetry_line") != res_b.get("telemetry_line"):
            print("NOTE: telemetry counters differ between runs")
        print("\nFrame comparison:")
        for fd in frame_diffs:
            if fd.get("resolution_mismatch"):
                print(
                    f"  {fd['frame_file']}: RESOLUTION MISMATCH "
                    f"({fd['resolution_a']} vs {fd['resolution_b']})"
                )
            else:
                print(
                    f"  {fd['frame_file']} ({fd['resolution']}): "
                    f"exact={fd['exact_match']} changed={fd['changed_pct']:.3f}% "
                    f"max_diff={fd['max_channel_diff']} mean_abs={fd['mean_abs_diff']:.3f} "
                    f"psnr={fd['psnr_db']} dB | non_black={fd['non_black_a_pct']:.1f}% vs {fd['non_black_b_pct']:.1f}% "
                    f"| sha={fd['sha256_a']} vs {fd['sha256_b']}"
                )

    return 1 if failed_threshold else 0


if __name__ == "__main__":
    sys.exit(main())
