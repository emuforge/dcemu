//! Headless Sega Dreamcast developer CLI (`dcemu-dev`).
//!
//! Subcommands:
//! - `info GAME` - prints canonical IP.BIN / binary identity.
//! - `run GAME [--frames N] [--screenshot-at F] [--screenshot-dir DIR] [--trace-syscalls] [--firmware BIOS_PATH]`
//!   runs the core headlessly, saves PNG screenshots, and prints full boot telemetry.
//! - `reload GAME [--frames N]` - verifies savestate save/load equivalence.
//! - `firmware DUMP_PATH` (only with `--features firmware`) - identifies a local
//!   console dump for boundary-only `forge-firmware` comparison.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dc_bus::IrqController;
use dc_bus::config::PowerOn;
use dc_bus::traits::{DiscFormat, PvrFrame};
use dc_core::Machine;
use dc_core::identify::identify_path;

const USAGE: &str = "\
usage:
  dcemu-dev info GAME
  dcemu-dev run GAME [--frames N] [--screenshot-at F] [--screenshot-dir DIR] [--trace-syscalls] [--firmware PATH]
  dcemu-dev reload GAME [--frames N]
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args[0].as_str() {
        "info" => cmd_info(&args[1..]),
        "run" => cmd_run(&args[1..]),
        "reload" => cmd_reload(&args[1..]),
        #[cfg(feature = "firmware")]
        "firmware" => cmd_firmware(&args[1..]),
        other => Err(format!("unknown subcommand '{other}'\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("dcemu-dev: {msg}");
            ExitCode::FAILURE
        }
    }
}

struct RunOpts {
    frames: u64,
    screenshot_at: Vec<u64>,
    screenshot_dir: Option<PathBuf>,
    trace_syscalls: bool,
    firmware_path: Option<PathBuf>,
}

fn parse_run_opts(rest: &[String], default_frames: u64) -> Result<RunOpts, String> {
    let mut opts = RunOpts {
        frames: default_frames,
        screenshot_at: Vec::new(),
        screenshot_dir: None,
        trace_syscalls: false,
        firmware_path: None,
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--frames" => {
                let val = rest.get(i + 1).ok_or("--frames requires a value")?;
                opts.frames = val.parse().map_err(|_| format!("invalid --frames '{val}'"))?;
                i += 2;
            }
            "--screenshot-at" => {
                let val = rest.get(i + 1).ok_or("--screenshot-at requires a value")?;
                for part in val.split(',') {
                    let f: u64 = part
                        .trim()
                        .parse()
                        .map_err(|_| format!("invalid --screenshot-at '{part}'"))?;
                    opts.screenshot_at.push(f);
                }
                i += 2;
            }
            "--screenshot-dir" => {
                let val = rest.get(i + 1).ok_or("--screenshot-dir requires a value")?;
                opts.screenshot_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--trace-syscalls" => {
                opts.trace_syscalls = true;
                i += 1;
            }
            "--firmware" => {
                let val = rest.get(i + 1).ok_or("--firmware requires a path")?;
                opts.firmware_path = Some(PathBuf::from(val));
                i += 2;
            }
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok(opts)
}

fn open_machine(path: &Path, firmware_path: Option<&Path>) -> Result<Machine, String> {
    let id = identify_path(path)?;
    let mut machine = Machine::new_software(PowerOn::default());
    if let Some(fw) = firmware_path {
        let dump = std::fs::read(fw)
            .map_err(|e| format!("failed to read firmware {}: {e}", fw.display()))?;
        machine.set_external_bios(Some(dump))?;
    }
    if matches!(id.format, Some(DiscFormat::Elf | DiscFormat::Bin)) {
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        machine.load_binary(&bytes, id)?;
    } else {
        machine.load_disc_path(path)?;
    }
    Ok(machine)
}

fn cmd_info(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("info requires a GAME path")?;
    let id = identify_path(Path::new(path))?;
    println!("id: {}", id.id);
    println!("title: {}", id.title);
    if !id.product_number.is_empty() {
        println!("product: {}", id.product_number);
    }
    if !id.version.is_empty() {
        println!("version: {}", id.version);
    }
    if !id.area_symbols.is_empty() {
        println!("areas: {}", id.area_symbols);
    }
    if !id.boot_filename.is_empty() {
        println!("boot_file: {}", id.boot_filename);
    }
    Ok(())
}

fn non_black_ratio(frame: &PvrFrame) -> f64 {
    let pixels = frame.rgba.len() / 4;
    if pixels == 0 {
        return 0.0;
    }
    let lit = frame
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 4 || px[1] > 4 || px[2] > 4)
        .count();
    (lit as f64) / (pixels as f64)
}

fn cmd_run(args: &[String]) -> Result<(), String> {
    let path_str = args.first().ok_or("run requires a GAME path")?;
    let path = Path::new(path_str);
    let opts = parse_run_opts(&args[1..], 60)?;
    let mut machine = open_machine(path, opts.firmware_path.as_deref())?;
    machine.bios.record_boundary_events = opts.trace_syscalls;

    if let Some(dir) = opts.screenshot_dir.as_ref() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("frame");
    let mut frame = PvrFrame::default();
    let start_t = std::time::Instant::now();

    for f in 1..=opts.frames {
        machine.run_frame();
        if opts.screenshot_at.contains(&f)
            && let Some(dir) = opts.screenshot_dir.as_ref()
        {
            machine.capture_frame(&mut frame);
            let out_path = dir.join(format!("{stem}_f{f:04}.png"));
            write_png_rgba(&out_path, frame.width, frame.height, &frame.rgba)?;
        }
    }

    machine.capture_frame(&mut frame);
    if opts.screenshot_at.is_empty()
        && let Some(dir) = opts.screenshot_dir.as_ref()
    {
        let out_path = dir.join(format!("{stem}_f{:04}.png", opts.frames));
        write_png_rgba(&out_path, frame.width, frame.height, &frame.rgba)?;
    }

    let elapsed = start_t.elapsed().as_secs_f64();
    let ratio = non_black_ratio(&frame) * 100.0;
    println!(
        "ran {} frames in {:.2}s ({:.1} fps) | res={}x{} non_black={:.2}%",
        machine.frame_count,
        elapsed,
        (machine.frame_count as f64) / elapsed.max(1e-6),
        frame.width,
        frame.height,
        ratio
    );
    println!(
        "cpu: pc=0x{:08X} sr=0x{:08X} pr=0x{:08X} sp=0x{:08X} cycles={} halted={} mmu={}",
        machine.cpu.pc,
        machine.cpu.sr,
        machine.cpu.pr,
        machine.cpu.r[15],
        machine.cpu.cycles,
        machine.cpu.halted,
        machine.cpu.mmu.enabled()
    );
    println!(
        "telemetry: syscalls={} ta_pkts={} yuv_pkts={} renders={} vblanks={} maple_dma={} g1_dma={} g2_dma={} ch2_dma={} pvr_dma={} sort_dma={}",
        machine.bios.syscalls_handled,
        machine.telemetry.ta_packets,
        machine.telemetry.yuv_packets,
        machine.telemetry.start_renders,
        machine.telemetry.vblanks,
        machine.telemetry.maple_dmas,
        machine.telemetry.g1_dmas,
        machine.telemetry.g2_dmas,
        machine.telemetry.ch2_dmas,
        machine.telemetry.pvr_dmas,
        machine.telemetry.sort_dmas,
    );
    println!(
        "holly: istnrm=0x{:08X} istext=0x{:08X} isterr=0x{:08X} iml6nrm=0x{:08X} iml4nrm=0x{:08X} iml2nrm=0x{:08X} irl={}",
        machine.holly.irq.read_istnrm(),
        machine.holly.irq.istext,
        machine.holly.irq.isterr,
        machine.holly.irq.iml6nrm,
        machine.holly.irq.iml4nrm,
        machine.holly.irq.iml2nrm,
        machine.holly.irq.sh4_irl(),
    );
    if !machine.telemetry.scif_output.is_empty() {
        println!("scif: {}", machine.telemetry.scif_output.trim());
    }
    if opts.trace_syscalls && !machine.bios.boundary_events.is_empty() {
        let n = machine.bios.boundary_events.len();
        println!("syscalls logged ({n}, showing first 20):");
        for ev in machine.bios.boundary_events.iter().take(20) {
            println!(
                "  {:?} pc=0x{:08X} pr=0x{:08X} args=[0x{:X},0x{:X},0x{:X},0x{:X}] -> r0=0x{:X}",
                ev.syscall, ev.pc, ev.pr, ev.args[0], ev.args[1], ev.args[2], ev.args[3], ev.result
            );
        }
    }
    Ok(())
}

fn cmd_reload(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("reload requires a GAME path")?;
    let opts = parse_run_opts(&args[1..], 20)?;
    let frames = opts.frames;
    let half = frames / 2;

    let mut a = open_machine(Path::new(path), opts.firmware_path.as_deref())?;
    let mut b = open_machine(Path::new(path), opts.firmware_path.as_deref())?;
    for _ in 0..half {
        a.run_frame();
    }
    let saved = a.save_state();
    b.load_state(&saved)?;
    for _ in half..frames {
        a.run_frame();
        b.run_frame();
    }
    let mut fa = PvrFrame::default();
    let mut fb = PvrFrame::default();
    a.capture_frame(&mut fa);
    b.capture_frame(&mut fb);
    if fa.rgba != fb.rgba || a.cpu.pc != b.cpu.pc {
        return Err("reload divergence detected".into());
    }
    println!("reload matched after {frames} frames (split at {half})");
    Ok(())
}

#[cfg(feature = "firmware")]
fn cmd_firmware(args: &[String]) -> Result<(), String> {
    let dump_path = args.first().ok_or("firmware requires a local BIOS dump path")?;
    let dump = std::fs::read(dump_path)
        .map_err(|e| format!("failed to read local dump {dump_path}: {e}"))?;
    let known: &[forge_firmware::Known] = &[];
    let _ = dc_bios::vectors::SYSINFO;
    match forge_firmware::identify(&dump, known) {
        Ok(name) => println!("identified local dump: {name}"),
        Err(sha1) => println!("local dump sha1 (boundary watch ready): {sha1}"),
    }
    Ok(())
}

/// Minimal zero-dependency uncompressed PNG encoder (valid RFC 2083 + RFC 1950
/// stored-deflate blocks) for headless developer screenshots.
fn write_png_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return Err("invalid RGBA frame for PNG output".into());
    }
    let row_len = (width as usize) * 4;
    let mut raw = Vec::with_capacity((row_len + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0u8); // Filter type 0 (None)
        let s = y * row_len;
        raw.extend_from_slice(&rgba[s..s + row_len]);
    }

    // Wrap raw scanlines in zlib stored deflate blocks (max 65535 bytes per block).
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0usize;
    while pos < raw.len() {
        let take = (raw.len() - pos).min(65535);
        let is_last = pos + take == raw.len();
        zlib.push(u8::from(is_last));
        let len16 = take as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + take]);
        pos += take;
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_png_chunk(&mut png, *b"IHDR", &ihdr);
    push_png_chunk(&mut png, *b"IDAT", &zlib);
    push_png_chunk(&mut png, *b"IEND", &[]);

    std::fs::write(path, png).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

fn push_png_chunk(out: &mut Vec<u8>, tag: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&tag);
    out.extend_from_slice(data);
    let crc = crc32(&tag, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn crc32(tag: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in tag.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}
