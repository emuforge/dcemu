#!/usr/bin/env python3
"""Inspect a dcemu savestate (.state or raw DCEM stream) without a ROM.

Decodes the outer EMUFORG header (with FNV-1a integrity verification), lists all
forge-state sections (tag, version, offset, size), and prints human-readable or
JSON summaries of SH-4 CPU/MMU state, PVR2 registers, AICA channels/ARM7 state,
GD-ROM drive registers, and HLE BIOS/GDC server state. Optionally extracts Main
RAM, VRAM, or AICA Wave RAM blobs for offline inspection.
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
from pathlib import Path
from typing import Any

EMUFORG_MAGIC = b"EMUFORG\x01"
FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x00000100000001B3
MASK64 = 0xFFFFFFFFFFFFFFFF

EG_STATE_NAMES = {0: "Attack", 1: "Decay1", 2: "Decay2", 3: "Release"}
PCMS_NAMES = {0: "PCM16", 1: "PCM8", 2: "ADPCM", 3: "ADPCM_STR"}
FB_READ_DEPTH_NAMES = {0: "RGB0555", 1: "RGB565", 2: "RGB888", 3: "RGB0888"}
FB_WRITE_FMT_NAMES = {
    0: "RGB0555",
    1: "RGB565",
    2: "RGB4444",
    3: "ARGB1555",
    4: "RGB888",
    5: "RGB0888",
    6: "ARGB8888",
}


class Reader:
    """Little-endian cursor over a slice of bytes."""

    def __init__(self, data: memoryview, start: int = 0, end: int | None = None) -> None:
        self.data = data
        self.pos = start
        self.end = len(data) if end is None else end

    @property
    def remaining(self) -> int:
        return max(0, self.end - self.pos)

    def read_bytes(self, n: int) -> bytes:
        if self.pos + n > self.end:
            raise ValueError(
                f"unexpected EOF at offset 0x{self.pos:X} (need {n}, have {self.remaining})"
            )
        out = bytes(self.data[self.pos : self.pos + n])
        self.pos += n
        return out

    def skip(self, n: int) -> None:
        if self.pos + n > self.end:
            raise ValueError(
                f"unexpected EOF skipping {n} bytes at 0x{self.pos:X} (have {self.remaining})"
            )
        self.pos += n

    def read_fmt(self, fmt: str) -> tuple[Any, ...]:
        size = struct.calcsize(fmt)
        return struct.unpack(fmt, self.read_bytes(size))

    def u8(self) -> int:
        return self.read_fmt("<B")[0]

    def i16(self) -> int:
        return self.read_fmt("<h")[0]

    def u16(self) -> int:
        return self.read_fmt("<H")[0]

    def i32(self) -> int:
        return self.read_fmt("<i")[0]

    def u32(self) -> int:
        return self.read_fmt("<I")[0]

    def u64(self) -> int:
        return self.read_fmt("<Q")[0]

    def flag(self) -> bool:
        return self.u8() != 0

    def blob_span(self) -> tuple[int, int]:
        n = self.u64()
        start = self.pos
        self.skip(n)
        return start, n

    def string(self) -> str:
        start, n = self.blob_span()
        return bytes(self.data[start : start + n]).decode("utf-8", errors="replace")

    def section(self, expected_tag: bytes | None = None) -> tuple[bytes, int, int, int]:
        header_off = self.pos
        tag = self.read_bytes(4)
        version = self.u32()
        length = self.u64()
        if expected_tag is not None and tag != expected_tag:
            raise ValueError(
                f"expected section {expected_tag!r} at 0x{header_off:X}, found {tag!r}"
            )
        body_start = self.pos
        body_end = body_start + length
        if body_end > self.end:
            raise ValueError(
                f"section {tag!r} at 0x{header_off:X} runs past parent end "
                f"(0x{body_end:X} > 0x{self.end:X})"
            )
        self.pos = body_end
        return tag, version, body_start, body_end


def fnv1a_64(buf: memoryview) -> int:
    h = FNV_OFFSET
    for b in buf:
        h = ((h ^ b) * FNV_PRIME) & MASK64
    return h


def fmt_tag(tag: bytes) -> str:
    return "".join(chr(b) if 32 <= b < 127 else "\\0" if b == 0 else f"\\x{b:02x}" for b in tag)


def count_nonzero(buf: memoryview) -> int:
    # Fast pure-Python count via bytes.count(0) in C.
    raw = buf.tobytes()
    return len(raw) - raw.count(0)


def decode_sh4(data: memoryview, start: int, end: int, version: int) -> dict[str, Any]:
    r = Reader(data, start, end)
    regs = list(r.read_fmt("<16I"))
    r_bank = list(r.read_fmt("<8I"))
    pc = r.u32()
    delayed_pc = r.u32()
    in_delay_slot = r.flag()
    sr = r.u32()
    ssr = r.u32()
    spc = r.u32()
    sgr = r.u32()
    dbr = r.u32()
    gbr = r.u32()
    vbr = r.u32()
    mach = r.u32()
    macl = r.u32()
    pr = r.u32()
    r.skip(16 * 4)  # fr[16]
    r.skip(16 * 4)  # xf[16]
    fpscr = r.u32()
    fpul = r.u32()
    pteh = r.u32()
    ptel = r.u32()
    ttb = r.u32()
    tea = r.u32()
    mmucr = r.u32()
    ptea = r.u32()
    return {
        "version": version,
        "pc": pc,
        "delayed_pc": delayed_pc,
        "in_delay_slot": in_delay_slot,
        "sr": sr,
        "sr_flags": {
            "MD": (sr >> 30) & 1,
            "RB": (sr >> 29) & 1,
            "BL": (sr >> 28) & 1,
            "FD": (sr >> 15) & 1,
            "IMASK": (sr >> 4) & 0xF,
            "T": sr & 1,
        },
        "pr": pr,
        "sp": regs[15],
        "vbr": vbr,
        "gbr": gbr,
        "spc": spc,
        "ssr": ssr,
        "sgr": sgr,
        "dbr": dbr,
        "mach": mach,
        "macl": macl,
        "fpscr": fpscr,
        "fpul": fpul,
        "r": regs,
        "r_bank": r_bank,
        "mmu": {
            "enabled": bool(mmucr & 1),
            "asid": pteh & 0xFF,
            "pteh": pteh,
            "ptel": ptel,
            "ttb": ttb,
            "tea": tea,
            "mmucr": mmucr,
            "ptea": ptea,
        },
    }


def decode_pvr2(
    data: memoryview, start: int, end: int, version: int
) -> tuple[dict[str, Any], tuple[int, int]]:
    r = Reader(data, start, end)
    vram_span = r.blob_span()
    r.skip(1024 * 4)  # palette[1024]
    regs = list(r.read_fmt("<128I"))
    scanline = r.u32()
    total_lines = r.u32()
    line_start_cycle = r.u64()
    field_num = 0
    if version >= 2:
        r.skip(128 * 4)  # fog_table[128]
        field_num = r.u8()

    def reg(byte_off: int) -> int:
        return regs[byte_off >> 2]

    fb_r_ctrl = reg(0x044)
    fb_w_ctrl = reg(0x048)
    fb_r_size = reg(0x05C)
    fb_w_sof1 = reg(0x060)
    fb_x_clip = reg(0x068)
    fb_y_clip = reg(0x06C)
    depth_idx = (fb_r_ctrl >> 2) & 3
    wfmt_idx = fb_w_ctrl & 7
    info = {
        "version": version,
        "vram_bytes": vram_span[1],
        "scanline": scanline,
        "total_lines": total_lines,
        "line_start_cycle": line_start_cycle,
        "field_num": field_num,
        "regs": {
            "PARAM_BASE": reg(0x020),
            "REGION_BASE": reg(0x02C),
            "FB_R_CTRL": fb_r_ctrl,
            "FB_R_ENABLE": bool(fb_r_ctrl & 1),
            "FB_R_DEPTH": FB_READ_DEPTH_NAMES.get(depth_idx, str(depth_idx)),
            "FB_R_SOF1": reg(0x050),
            "FB_R_SOF2": reg(0x054),
            "FB_R_SIZE": fb_r_size,
            "FB_R_SIZE_W_WORDS": (fb_r_size & 0x3FF) + 1,
            "FB_R_SIZE_H": ((fb_r_size >> 10) & 0x3FF) + 1,
            "FB_W_CTRL": fb_w_ctrl,
            "FB_W_FMT": FB_WRITE_FMT_NAMES.get(wfmt_idx, str(wfmt_idx)),
            "FB_W_LINESTRIDE_BYTES": (reg(0x04C) & 0x1FF) * 8,
            "FB_W_SOF1": fb_w_sof1,
            "FB_W_SOF1_RTT64": bool(fb_w_sof1 & (1 << 24)),
            "FB_W_SOF2": reg(0x064),
            "FB_X_CLIP": [fb_x_clip & 0x7FF, (fb_x_clip >> 16) & 0x7FF],
            "FB_Y_CLIP": [fb_y_clip & 0x3FF, (fb_y_clip >> 16) & 0x3FF],
            "SPG_CONTROL": reg(0x0D0),
            "SPG_LOAD": reg(0x0D8),
            "VO_CONTROL": reg(0x0E8),
            "PAL_RAM_CTRL": reg(0x108),
            "PT_ALPHA_REF": reg(0x11C) & 0xFF,
            "TA_OL_BASE": reg(0x124),
            "TA_ISP_BASE": reg(0x128),
            "TA_YUV_TEX_BASE": reg(0x148),
            "TA_YUV_TEX_CTRL": reg(0x14C),
            "TA_YUV_TEX_CNT": reg(0x150),
        },
    }
    return info, vram_span


def decode_aica_channel(r: Reader, idx: int) -> dict[str, Any]:
    kyonb = r.flag()
    ssctl = r.flag()
    lpctl = r.flag()
    pcms = r.u8()
    sa = r.u32()
    lsa = r.u16()
    lea = r.u16()
    d2r = r.u8()
    d1r = r.u8()
    ar = r.u8()
    lpslnk = r.flag()
    krs = r.u8()
    dl = r.u8()
    rr = r.u8()
    oct_raw = r.u8()
    fns = r.u16()
    r.skip(7)  # lfore, lfof, plfows, plfos, alfows, alfos, isel
    imxl = r.u8()
    disdl = r.u8()
    dipan = r.u8()
    tl = r.u8()
    lpoff = r.flag()
    q = r.u8()
    r.skip(5 * 2 + 4)  # flv[5], fd1r, far, frr, fd2r
    active = r.flag()
    looped = r.flag()
    sample_pos = r.u32()
    sample_frac = r.u16()
    r.skip(2 + 2 + 4 * 4 + 1 + 4)  # prev, curr, adpcm_*
    eg_state = r.u8()
    eg_level = r.u32()
    r.skip(4 + 4 + 1 + 4 + 4 + 4)  # lfo_phase, noise_lfsr, fe_state, fe_level, lp_band, lp_low
    oct_signed = oct_raw - 16 if (oct_raw & 8) else oct_raw
    return {
        "ch": idx,
        "active": active,
        "kyonb": kyonb,
        "ssctl": ssctl,
        "lpctl": lpctl,
        "pcms": PCMS_NAMES.get(pcms, str(pcms)),
        "sa": sa,
        "lsa": lsa,
        "lea": lea,
        "pos": sample_pos,
        "frac": sample_frac,
        "ar": ar,
        "d1r": d1r,
        "d2r": d2r,
        "dl": dl,
        "rr": rr,
        "krs": krs,
        "lpslnk": lpslnk,
        "oct": oct_signed,
        "fns": fns,
        "tl": tl,
        "disdl": disdl,
        "dipan": dipan,
        "imxl": imxl,
        "lpoff": lpoff,
        "q": q,
        "looped": looped,
        "eg_state": EG_STATE_NAMES.get(eg_state, str(eg_state)),
        "eg_level_10bit": eg_level >> 16,
    }


def decode_aica(
    data: memoryview, start: int, end: int, version: int
) -> tuple[dict[str, Any], tuple[int, int]]:
    r = Reader(data, start, end)
    wave_span = r.blob_span()
    _, arm_ver, arm_start, arm_end = r.section(b"ARM7")
    arm_r = Reader(data, arm_start, arm_end)
    arm_gprs = list(arm_r.read_fmt("<16I"))
    arm_cpsr = arm_r.u32()
    arm_spsr = arm_r.u32()
    arm_cycles = arm_r.u64()
    arm_r.u64()  # next_event
    arm_halted = arm_r.flag()

    arm_reset = r.flag()
    rtc_seconds = r.u32()
    rtc_write_enable = r.flag()
    last_cycle = r.u64()
    sample_accum = r.u64()

    channels = [decode_aica_channel(r, i) for i in range(64)]
    active_channels = [c for c in channels if c["active"]]
    info = {
        "version": version,
        "wave_ram_bytes": wave_span[1],
        "wave_ram_nonzero": count_nonzero(data[wave_span[0] : wave_span[0] + wave_span[1]]),
        "arm7": {
            "version": arm_ver,
            "reset": arm_reset,
            "pc": arm_gprs[15],
            "sp": arm_gprs[13],
            "lr": arm_gprs[14],
            "cpsr": arm_cpsr,
            "spsr": arm_spsr,
            "cycles": arm_cycles,
            "halted": arm_halted,
        },
        "rtc_seconds": rtc_seconds,
        "rtc_write_enable": rtc_write_enable,
        "last_cycle": last_cycle,
        "sample_accum": sample_accum,
        "active_channel_count": len(active_channels),
        "active_channels": active_channels,
        "all_channels": channels,
    }
    return info, wave_span


def decode_gdrom(data: memoryview, start: int, end: int, version: int) -> dict[str, Any]:
    r = Reader(data, start, end)
    return {
        "version": version,
        "status": r.u8(),
        "error": r.u8(),
        "features": r.u8(),
        "int_reason": r.u8(),
        "sect_cnt": r.u8(),
        "byte_count": r.u16(),
        "dev_select": r.u8(),
        "dev_ctrl": r.u8(),
        "drive_state": r.u8(),
        "sense_key": r.u8(),
        "sense_asc": r.u8(),
        "sense_ascq": r.u8(),
        "current_fad": r.u32(),
    }


def decode_bios(data: memoryview, start: int, end: int, version: int) -> dict[str, Any]:
    r = Reader(data, start, end)
    font_locked = r.flag()
    syscalls_handled = r.u64()
    info: dict[str, Any] = {
        "version": version,
        "font_locked": font_locked,
        "syscalls_handled": syscalls_handled,
    }
    if version >= 2:
        gdc: dict[str, Any] = {
            "next_cmd_id": r.u32(),
            "last_cmd_id": r.u32(),
            "last_cmd_status": r.i32(),
            "last_bytes_transferred": r.u32(),
            "sector_mode": list(r.read_fmt("<3I")),
            "dma_callback": r.u32(),
            "dma_callback_param": r.u32(),
            "pio_callback": r.u32(),
            "pio_callback_param": r.u32(),
            "drive_state": r.u32(),
            "current_fad": r.u32(),
        }
        if version >= 3:
            gdc.update(
                {
                    "stream_active": r.flag(),
                    "stream_is_dma": r.flag(),
                    "stream_start_fad": r.u32(),
                    "stream_sec_size": r.u32(),
                    "stream_total_bytes": r.u32(),
                    "stream_offset": r.u32(),
                    "stream_last_chunk": r.u32(),
                }
            )
        info["gdc"] = gdc
        info["menu_exit_requested"] = r.flag()
        info["reboot_requested"] = r.flag()
    return info


def inspect_state(path: Path) -> tuple[dict[str, Any], dict[str, tuple[int, int]], memoryview]:
    raw = path.read_bytes()
    view = memoryview(raw)
    result: dict[str, Any] = {
        "file": str(path),
        "file_bytes": len(raw),
    }

    r = Reader(view)
    if raw.startswith(EMUFORG_MAGIC):
        r.skip(len(EMUFORG_MAGIC))
        _, file_ver, f_start, f_end = r.section(b"FILE")
        fr = Reader(view, f_start, f_end)
        emu = fr.string()
        game = fr.string()
        expected_sum = fr.u64()
        payload = view[r.pos :]
        actual_sum = fnv1a_64(payload)
        result["container"] = {
            "format": "EMUFORG\\x01",
            "header_version": file_ver,
            "emulator": emu,
            "game": game,
            "payload_offset": r.pos,
            "payload_bytes": len(payload),
            "checksum_expected": f"0x{expected_sum:016X}",
            "checksum_actual": f"0x{actual_sum:016X}",
            "checksum_ok": expected_sum == actual_sum,
        }
    elif raw.startswith(b"DCEM"):
        result["container"] = {
            "format": "raw-DCEM",
            "payload_offset": 0,
            "payload_bytes": len(raw),
        }
    else:
        off = raw.find(b"DCEM")
        if off < 0:
            raise ValueError("file is neither an EMUFORG\\x01 savestate nor a raw DCEM stream")
        r.pos = off
        result["container"] = {
            "format": "embedded-DCEM",
            "payload_offset": off,
            "payload_bytes": len(raw) - off,
        }

    _, dcem_ver, d_start, d_end = r.section(b"DCEM")
    dr = Reader(view, d_start, d_end)
    sections: list[dict[str, Any]] = []
    blobs: dict[str, tuple[int, int]] = {}

    def record(tag: bytes, ver: int, b_start: int, b_end: int) -> None:
        sections.append(
            {
                "tag": fmt_tag(tag),
                "version": ver,
                "offset": b_start - 16,
                "bytes": b_end - b_start,
            }
        )

    tag, ver, s0, s1 = dr.section(b"SH4\0")
    record(tag, ver, s0, s1)
    result["sh4"] = decode_sh4(view, s0, s1, ver)

    ram_span = dr.blob_span()
    blobs["ram"] = ram_span
    sections.append(
        {"tag": "RAM(blob)", "version": 0, "offset": ram_span[0] - 8, "bytes": ram_span[1]}
    )
    result["main_ram"] = {
        "bytes": ram_span[1],
        "nonzero_bytes": count_nonzero(view[ram_span[0] : ram_span[0] + ram_span[1]]),
    }

    tag, ver, s0, s1 = dr.section(b"HLLY")
    record(tag, ver, s0, s1)

    tag, ver, s0, s1 = dr.section(b"PVR2")
    record(tag, ver, s0, s1)
    pvr_info, vram_span = decode_pvr2(view, s0, s1, ver)
    blobs["vram"] = vram_span
    result["pvr2"] = pvr_info

    tag, ver, s0, s1 = dr.section(b"AICA")
    record(tag, ver, s0, s1)
    aica_info, wave_span = decode_aica(view, s0, s1, ver)
    blobs["wave_ram"] = wave_span
    result["aica"] = aica_info

    tag, ver, s0, s1 = dr.section(b"MAPL")
    record(tag, ver, s0, s1)

    tag, ver, s0, s1 = dr.section(b"GDRM")
    record(tag, ver, s0, s1)
    result["gdrom"] = decode_gdrom(view, s0, s1, ver)

    tag, ver, s0, s1 = dr.section(b"BIOS")
    record(tag, ver, s0, s1)
    result["bios"] = decode_bios(view, s0, s1, ver)

    frame_count = dr.u64() if dr.remaining >= 8 else None
    result["dcem_version"] = dcem_ver
    result["frame_count"] = frame_count
    result["sections"] = sections
    return result, blobs, view


def print_human(info: dict[str, Any], show_regs: bool, all_channels: bool) -> None:
    c = info["container"]
    print(f"File: {info['file']} ({info['file_bytes']:,} bytes, format={c['format']})")
    if "emulator" in c:
        ok = "OK" if c["checksum_ok"] else "MISMATCH"
        print(
            f"Header: emulator={c['emulator']} game={c['game']} "
            f"checksum={c['checksum_actual']} ({ok})"
        )
    print(f"DCEM v{info['dcem_version']} | frame_count={info['frame_count']}")

    print("\nSections:")
    for s in info["sections"]:
        print(f"  {s['tag']:<10} v{s['version']}  off=0x{s['offset']:08X}  size={s['bytes']:,} B")

    sh4 = info["sh4"]
    sf = sh4["sr_flags"]
    mmu = sh4["mmu"]
    print(
        f"\nSH-4 (v{sh4['version']}): PC=0x{sh4['pc']:08X} SR=0x{sh4['sr']:08X} "
        f"[MD={sf['MD']} RB={sf['RB']} BL={sf['BL']} IMASK={sf['IMASK']} FD={sf['FD']} T={sf['T']}]"
    )
    print(
        f"  PR=0x{sh4['pr']:08X} SP=0x{sh4['sp']:08X} VBR=0x{sh4['vbr']:08X} "
        f"GBR=0x{sh4['gbr']:08X} SPC=0x{sh4['spc']:08X} SSR=0x{sh4['ssr']:08X}"
    )
    print(
        f"  MMU: enabled={mmu['enabled']} ASID=0x{mmu['asid']:02X} "
        f"MMUCR=0x{mmu['mmucr']:08X} TTB=0x{mmu['ttb']:08X} TEA=0x{mmu['tea']:08X}"
    )
    print(
        f"  Main RAM: {info['main_ram']['nonzero_bytes']:,} / {info['main_ram']['bytes']:,} non-zero bytes"
    )
    if show_regs:
        for row in range(0, 16, 4):
            chunk = "  ".join(f"R{i:02d}=0x{sh4['r'][i]:08X}" for i in range(row, row + 4))
            print(f"  {chunk}")
        bank = "  ".join(f"RB{i}=0x{sh4['r_bank'][i]:08X}" for i in range(4))
        bank2 = "  ".join(f"RB{i}=0x{sh4['r_bank'][i]:08X}" for i in range(4, 8))
        print(f"  {bank}\n  {bank2}")

    pvr = info["pvr2"]
    pr = pvr["regs"]
    print(
        f"\nPVR2 (v{pvr['version']}): scanline={pvr['scanline']}/{pvr['total_lines']} "
        f"field={pvr['field_num']} FB_R_EN={pr['FB_R_ENABLE']} fmt={pr['FB_R_DEPTH']}"
    )
    print(
        f"  FB_R_SOF1=0x{pr['FB_R_SOF1']:08X} FB_R_SOF2=0x{pr['FB_R_SOF2']:08X} "
        f"FB_R_SIZE=0x{pr['FB_R_SIZE']:08X} ({pr['FB_R_SIZE_W_WORDS']} words x {pr['FB_R_SIZE_H']})"
    )
    print(
        f"  FB_W_SOF1=0x{pr['FB_W_SOF1']:08X} (rtt64={pr['FB_W_SOF1_RTT64']}) "
        f"FB_W_FMT={pr['FB_W_FMT']} stride={pr['FB_W_LINESTRIDE_BYTES']}B "
        f"clip=({pr['FB_X_CLIP'][0]}..{pr['FB_X_CLIP'][1]}, {pr['FB_Y_CLIP'][0]}..{pr['FB_Y_CLIP'][1]})"
    )
    print(
        f"  PARAM_BASE=0x{pr['PARAM_BASE']:08X} REGION_BASE=0x{pr['REGION_BASE']:08X} "
        f"TA_OL=0x{pr['TA_OL_BASE']:08X} TA_ISP=0x{pr['TA_ISP_BASE']:08X}"
    )
    print(
        f"  YUV: BASE=0x{pr['TA_YUV_TEX_BASE']:08X} CTRL=0x{pr['TA_YUV_TEX_CTRL']:08X} "
        f"CNT={pr['TA_YUV_TEX_CNT']} | SPG_CTRL=0x{pr['SPG_CONTROL']:08X} "
        f"VO_CTRL=0x{pr['VO_CONTROL']:08X}"
    )

    aica = info["aica"]
    arm = aica["arm7"]
    print(
        f"\nAICA (v{aica['version']}): ARM7 reset={arm['reset']} PC=0x{arm['pc']:06X} "
        f"CPSR=0x{arm['cpsr']:08X} halted={arm['halted']} | "
        f"wave_ram={aica['wave_ram_nonzero']:,}/{aica['wave_ram_bytes']:,} non-zero B"
    )
    ch_list = aica["all_channels"] if all_channels else aica["active_channels"]
    print(f"  Active channels: {aica['active_channel_count']} / 64")
    for ch in ch_list:
        print(
            f"  ch{ch['ch']:02d} {'ON ' if ch['active'] else 'off'} {ch['pcms']:<9} "
            f"lp={int(ch['lpctl'])} sa=0x{ch['sa']:06X} pos={ch['pos']}/{ch['lea']} "
            f"oct={ch['oct']:+d} fns={ch['fns']:4d} tl=0x{ch['tl']:02X} "
            f"eg={ch['eg_state']:<7}(0x{ch['eg_level_10bit']:03X}) "
            f"ar={ch['ar']:2d} d1r={ch['d1r']:2d} krs={ch['krs']:2d} "
            f"sdl={ch['disdl']:2d} pan=0x{ch['dipan']:02X}"
        )

    gd = info["gdrom"]
    print(
        f"\nGD-ROM (v{gd['version']}): status=0x{gd['status']:02X} err=0x{gd['error']:02X} "
        f"drive_state={gd['drive_state']} fad={gd['current_fad']} "
        f"sense={gd['sense_key']:X}/{gd['sense_asc']:02X}/{gd['sense_ascq']:02X}"
    )

    bios = info["bios"]
    print(
        f"\nBIOS (v{bios['version']}): syscalls={bios['syscalls_handled']} "
        f"font_locked={bios['font_locked']} menu_exit={bios.get('menu_exit_requested')} "
        f"reboot={bios.get('reboot_requested')}"
    )
    if "gdc" in bios:
        g = bios["gdc"]
        print(
            f"  GDC: next_id={g['next_cmd_id']} last_id={g['last_cmd_id']} "
            f"last_status={g['last_cmd_status']} xfer={g['last_bytes_transferred']} "
            f"drive_state={g['drive_state']} fad={g['current_fad']} "
            f"dma_cb=0x{g['dma_callback']:08X}"
        )
        if g.get("stream_active"):
            print(
                f"  GDC stream: dma={g['stream_is_dma']} fad={g['stream_start_fad']} "
                f"sec={g['stream_sec_size']} off={g['stream_offset']}/{g['stream_total_bytes']}"
            )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Inspect a dcemu savestate (.state or raw DCEM stream) without a ROM."
    )
    parser.add_argument("state", type=Path, help="Path to a .state file or raw DCEM savestate")
    parser.add_argument("--json", action="store_true", help="Emit full decoded JSON")
    parser.add_argument("--regs", action="store_true", help="Include SH-4 R0..R15 and banked regs")
    parser.add_argument(
        "--all-channels", action="store_true", help="List all 64 AICA channels, not only active ones"
    )
    parser.add_argument("--dump-ram", type=Path, help="Write 16 MiB Main RAM blob to PATH")
    parser.add_argument("--dump-vram", type=Path, help="Write 8 MiB PVR2 VRAM blob to PATH")
    parser.add_argument("--dump-wave-ram", type=Path, help="Write 2 MiB AICA Wave RAM to PATH")
    args = parser.parse_args()

    try:
        info, blobs, view = inspect_state(args.state)
    except Exception as exc:
        print(f"inspect_state: {exc}", file=sys.stderr)
        return 1

    for flag_val, key in (
        (args.dump_ram, "ram"),
        (args.dump_vram, "vram"),
        (args.dump_wave_ram, "wave_ram"),
    ):
        if flag_val is not None:
            start, length = blobs[key]
            flag_val.write_bytes(bytes(view[start : start + length]))
            print(f"wrote {key} ({length:,} bytes) -> {flag_val}", file=sys.stderr)

    if args.json:
        out = dict(info)
        if not args.all_channels:
            out["aica"] = {k: v for k, v in info["aica"].items() if k != "all_channels"}
        print(json.dumps(out, indent=2))
    else:
        print_human(info, show_regs=args.regs, all_channels=args.all_channels)
    return 0


if __name__ == "__main__":
    sys.exit(main())
