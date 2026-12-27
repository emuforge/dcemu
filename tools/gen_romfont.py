#!/usr/bin/env python3
"""Reproducible Dreamcast ROMFONT generator for dc-bios.

Rasterizes a permissively licensed system font (default: Noto Sans CJK JP Regular,
SIL Open Font License 1.1, Copyright 2010-2012 Google Corporation) into the exact
Dreamcast BIOS ROMFONT binary layout at BIOS offset 0x0010_0020 (519,984 bytes):

  0x00000..0x00D80 :   96 x 36B  (12x24) Half-width ASCII 0x20..0x7E + Yen at 95 (0x0D5C)
  0x00D80..0x01B00 :   96 x 36B  (12x24) Half-width ISO-8859-1 0xA0..0xFF
  0x01B00..0x02880 :   96 x 36B  (12x24) Half-width Katakana 0xA0..0xFF (0xA1..0xDF -> U+FF61..U+FF9F)
  0x02880..0x0E190 :  658 x 72B  (24x24) Full-width JIS X 0208 Non-Kanji (Ku 1..=7)
  0x0E190..0x42F90 : 3008 x 72B  (24x24) Full-width JIS X 0208 Level-1 Kanji (Ku 16..=47)
  0x42F90..0x7E900 : 3390 x 72B  (24x24) Full-width JIS X 0208 Level-2 Kanji (Ku 48..=84 Ten 6)
  0x7E900..0x7EF30 :   22 x 72B  (24x24) Clean geometric VMU/controller icons

The output is compressed with a simple deterministic LZSS stream (magic "DCRF",
little-endian u32 raw length, then flag-byte + 8 literal/match tokens) decoded at
runtime into a OnceLock in crates/dc-bios/src/font.rs with zero extra crate dependencies.

Usage:
  python3 tools/gen_romfont.py
  python3 tools/gen_romfont.py --font /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc --index 0
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

DEFAULT_FONT = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"
DEFAULT_OUT = Path(__file__).resolve().parent.parent / "crates/dc-bios/src/romfont_ofl.lzss"

HALF_W = 12
FULL_W = 24
CELL_H = 24
HALF_BYTES = (HALF_W * CELL_H) // 8  # 36
FULL_BYTES = (FULL_W * CELL_H) // 8  # 72

OFF_ASCII = 0x00000
OFF_LATIN1 = 0x00D80
OFF_HWKANA = 0x01B00
OFF_JIS_NONKANJI = 0x02880
OFF_JIS_L1 = 0x0E190
OFF_JIS_L2 = 0x42F90
OFF_ICONS = 0x7E900
ICON_COUNT = 22
RAW_TOTAL = OFF_ICONS + ICON_COUNT * FULL_BYTES  # 0x7EF30 = 519,984 bytes


def pack_1bpp(img: Image.Image, width: int, threshold: int) -> bytes:
    """Packs an 8-bit grayscale PIL image (width x 24) into MSB-first 1bpp bytes."""
    px = img.tobytes()
    out = bytearray((width * CELL_H) // 8)
    bit_idx = 0
    for val in px:
        if val >= threshold:
            out[bit_idx >> 3] |= 1 << (7 - (bit_idx & 7))
        bit_idx += 1
    return bytes(out)


def render_glyph(
    ch: str,
    width: int,
    font: ImageFont.FreeTypeFont,
    baseline_y: int,
    threshold: int,
) -> bytes:
    """Renders a single Unicode character into a (width x 24) 1bpp Dreamcast glyph."""
    if not ch or ch in (" ", "\u00a0", "\u3000"):
        return bytes((width * CELL_H) // 8)

    # Render onto a slightly larger canvas so wide or overhanging glyphs never clip
    # prematurely, then align horizontally and vertically to the shared typographic baseline.
    pad = 8
    cw = width + pad * 2
    ch_h = CELL_H + pad * 2
    tmp = Image.new("L", (cw, ch_h), 0)
    draw = ImageDraw.Draw(tmp)
    # Use anchor="ls" (left-baseline) so every glyph shares an exact consistent baseline!
    draw.text((pad, pad + baseline_y), ch, fill=255, font=font, anchor="ls")

    bbox = tmp.getbbox()
    if bbox is None:
        return bytes((width * CELL_H) // 8)

    left, top, right, bottom = bbox
    gw = right - left
    gh = bottom - top

    # Horizontal placement: keep natural advance inside the cell when it fits; if the
    # glyph overhangs horizontally, shift or gently fit inside [0, width).
    cell = Image.new("L", (width, CELL_H), 0)
    adv = font.getlength(ch)
    if gw > width:
        # Scale down horizontally only if wider than cell (e.g. 'W', 'M', wide symbols).
        cropped = tmp.crop((left, top, right, bottom))
        new_w = width
        resized = cropped.resize((new_w, gh), Image.Resampling.BILINEAR)
        dst_y = max(0, min(CELL_H - gh, top - pad))
        cell.paste(resized, (0, dst_y))
    else:
        # Center the glyph advance box in the cell, keeping natural sidebearings
        # (so punctuation like '。' and '、' keep their proper left/right position!).
        shift_x = int(round((width - adv) * 0.5))
        src_x0 = pad - shift_x
        # Clamp only if ink would fall outside the cell.
        if left - src_x0 < 0:
            src_x0 = left
        elif right - src_x0 > width:
            src_x0 = right - width

        src_y0 = pad
        if top - src_y0 < 0:
            src_y0 = top
        elif bottom - src_y0 > CELL_H:
            src_y0 = bottom - CELL_H

        crop = tmp.crop((src_x0, src_y0, src_x0 + width, src_y0 + CELL_H))
        cell.paste(crop, (0, 0))

    return pack_1bpp(cell, width, threshold)


def render_geometric_icon(idx: int) -> bytes:
    """Generates clean 24x24 geometric icon placeholders for BIOS icon slots 0..21."""
    img = Image.new("L", (FULL_W, CELL_H), 0)
    d = ImageDraw.Draw(img)
    # Clean frame + distinct inner pattern per icon index (zero proprietary art).
    d.rectangle((2, 2, 21, 21), outline=255, width=2)
    kind = idx % 4
    if kind == 0:
        d.ellipse((6, 6, 17, 17), outline=255, width=2)
    elif kind == 1:
        d.polygon([(12, 5), (19, 18), (5, 18)], outline=255)
    elif kind == 2:
        d.line((6, 6, 17, 17), fill=255, width=2)
        d.line((17, 6, 6, 17), fill=255, width=2)
    else:
        d.rectangle((7, 7, 16, 16), fill=255)
    return pack_1bpp(img, FULL_W, 128)


def build_raw_romfont(font_path: str, font_index: int) -> bytearray:
    """Builds the exact 519,984-byte Dreamcast ROMFONT table."""
    half_font = ImageFont.truetype(font_path, 17, index=font_index)
    full_font = ImageFont.truetype(font_path, 20, index=font_index)

    # Consistent baseline inside 24px cell (leaves room for descenders and top diacritics).
    half_baseline = 19
    full_baseline = 20
    half_thresh = 104
    full_thresh = 104

    buf = bytearray(RAW_TOTAL)

    # 1. Half-width ASCII 0x20..0x7E (indices 0..95) + Yen sign at index 95 (0x0D5C).
    for i in range(95):
        ch = chr(0x20 + i)
        off = OFF_ASCII + i * HALF_BYTES
        buf[off : off + HALF_BYTES] = render_glyph(ch, HALF_W, half_font, half_baseline, half_thresh)
    buf[OFF_ASCII + 95 * HALF_BYTES : OFF_ASCII + 96 * HALF_BYTES] = render_glyph(
        "\u00a5", HALF_W, half_font, half_baseline, half_thresh
    )

    # 2. Half-width ISO-8859-1 0xA0..0xFF (indices 96..192).
    for i in range(96):
        ch = chr(0xA0 + i)
        off = OFF_LATIN1 + i * HALF_BYTES
        buf[off : off + HALF_BYTES] = render_glyph(ch, HALF_W, half_font, half_baseline, half_thresh)

    # 3. Half-width Katakana 0xA0..0xFF (0xA1..0xDF -> U+FF61..U+FF9F).
    for i in range(1, 0x40):
        ch = chr(0xFF60 + i)
        off = OFF_HWKANA + i * HALF_BYTES
        buf[off : off + HALF_BYTES] = render_glyph(ch, HALF_W, half_font, half_baseline, half_thresh)

    def decode_jis(ku: int, ten: int) -> str | None:
        raw = bytes([0x20 + ku, 0x20 + ten])
        try:
            return (b"\x1b$B" + raw + b"\x1b(B").decode("iso2022_jp")
        except UnicodeDecodeError:
            return None

    # 4. Full-width JIS X 0208 Non-Kanji: Ku 1..=7 (658 slots at 0x02880..0x0E190).
    for ku in range(1, 8):
        for ten in range(1, 95):
            ch = decode_jis(ku, ten)
            if ch is None:
                continue
            idx = (ku - 1) * 94 + (ten - 1)
            off = OFF_JIS_NONKANJI + idx * FULL_BYTES
            buf[off : off + FULL_BYTES] = render_glyph(ch, FULL_W, full_font, full_baseline, full_thresh)

    # 5. Full-width JIS X 0208 Level-1 Kanji: Ku 16..=47 (3008 slots at 0x0E190..0x42F90).
    for ku in range(16, 48):
        for ten in range(1, 95):
            ch = decode_jis(ku, ten)
            if ch is None:
                continue
            idx = (ku - 16) * 94 + (ten - 1)
            off = OFF_JIS_L1 + idx * FULL_BYTES
            buf[off : off + FULL_BYTES] = render_glyph(ch, FULL_W, full_font, full_baseline, full_thresh)

    # 6. Full-width JIS X 0208 Level-2 Kanji: Ku 48..=84 Ten 6 (3390 slots at 0x42F90..0x7E900).
    for ku in range(48, 85):
        max_ten = 6 if ku == 84 else 94
        for ten in range(1, max_ten + 1):
            ch = decode_jis(ku, ten)
            if ch is None:
                continue
            idx = (ku - 48) * 94 + (ten - 1)
            off = OFF_JIS_L2 + idx * FULL_BYTES
            buf[off : off + FULL_BYTES] = render_glyph(ch, FULL_W, full_font, full_baseline, full_thresh)

    # 7. Clean geometric VMU/controller icons (22 slots at 0x7E900..0x7EF30).
    for i in range(ICON_COUNT):
        off = OFF_ICONS + i * FULL_BYTES
        buf[off : off + FULL_BYTES] = render_geometric_icon(i)

    return buf


def compress_lzss(data: bytes) -> bytes:
    """Deterministic LZSS compressor (12-bit dist 1..4096, 4-bit len 3..18)."""
    n = len(data)
    out = bytearray(b"DCRF")
    out.extend(struct.pack("<I", n))

    # Hash chains keyed on 3-byte prefixes for fast greedy matching.
    head: dict[bytes, list[int]] = {}
    pos = 0
    while pos < n:
        flag_pos = len(out)
        out.append(0)
        flags = 0
        for bit in range(8):
            if pos >= n:
                break
            best_len = 0
            best_dist = 0
            if pos + 3 <= n:
                key = data[pos : pos + 3]
                cands = head.get(key)
                if cands:
                    max_len = min(18, n - pos)
                    # Inspect most recent 24 candidates within 4096-byte window.
                    for prev in reversed(cands[-24:]):
                        dist = pos - prev
                        if dist > 4096:
                            break
                        if data[prev + best_len] != data[pos + best_len]:
                            continue
                        mlen = 3
                        while mlen < max_len and data[prev + mlen] == data[pos + mlen]:
                            mlen += 1
                        if mlen > best_len:
                            best_len = mlen
                            best_dist = dist
                            if best_len == max_len:
                                break

            if best_len >= 3:
                flags |= 1 << bit
                token = ((best_dist - 1) << 4) | (best_len - 3)
                out.append(token & 0xFF)
                out.append((token >> 8) & 0xFF)
                end = min(pos + best_len, n - 2)
                for p in range(pos, end):
                    k = data[p : p + 3]
                    lst = head.get(k)
                    if lst is None:
                        head[k] = [p]
                    else:
                        if len(lst) >= 32:
                            del lst[:16]
                        lst.append(p)
                pos += best_len
            else:
                out.append(data[pos])
                if pos + 3 <= n:
                    k = data[pos : pos + 3]
                    lst = head.get(k)
                    if lst is None:
                        head[k] = [pos]
                    else:
                        if len(lst) >= 32:
                            del lst[:16]
                        lst.append(pos)
                pos += 1
        out[flag_pos] = flags
    return bytes(out)


def decompress_lzss(blob: bytes) -> bytes:
    """Reference decoder matching dc-bios/src/font.rs for self-verification."""
    assert blob[:4] == b"DCRF"
    raw_len = struct.unpack_from("<I", blob, 4)[0]
    out = bytearray()
    i = 8
    blen = len(blob)
    while len(out) < raw_len and i < blen:
        flags = blob[i]
        i += 1
        for bit in range(8):
            if len(out) >= raw_len or i >= blen:
                break
            if (flags >> bit) & 1:
                token = blob[i] | (blob[i + 1] << 8)
                i += 2
                dist = (token >> 4) + 1
                length = (token & 0xF) + 3
                start = len(out) - dist
                for k in range(length):
                    out.append(out[start + k])
            else:
                out.append(blob[i])
                i += 1
    assert len(out) == raw_len
    return bytes(out)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--font", default=DEFAULT_FONT, help="Path to permissive TTF/OTF/TTC font")
    ap.add_argument("--index", type=int, default=0, help="TTC subfont index (0 = JP)")
    ap.add_argument("--out", type=Path, default=DEFAULT_OUT, help="Output compressed .lzss path")
    args = ap.parse_args()

    if not os.path.exists(args.font):
        print(f"error: font not found: {args.font}", file=sys.stderr)
        return 1

    raw = bytes(build_raw_romfont(args.font, args.index))
    assert len(raw) == RAW_TOTAL
    packed = compress_lzss(raw)
    assert decompress_lzss(packed) == raw, "LZSS roundtrip mismatch"

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(packed)
    ratio = 100.0 * len(packed) / len(raw)
    print(
        f"generated {args.out}: raw={len(raw)} bytes -> lzss={len(packed)} bytes ({ratio:.1f}%)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
