//! Headless Sega Dreamcast developer CLI (`dcemu-dev`).
//!
//! Subcommands:
//! - `info GAME` - prints canonical title identity for a Dreamcast disc or executable.
//! - `run GAME [--frames N]` - runs the software core headlessly for `N` frames.
//! - `reload GAME [--frames N]` - verifies savestate save/load determinism.
//! - `firmware` (only when built with `--features firmware`) - boundary comparison
//!   hook using `forge-firmware` against an owner's own local console dump.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use dc_bus::config::PowerOn;
use dc_bus::traits::{DiscFormat, PvrFrame};
use dc_core::Machine;
use dc_core::identify::identify_path;

const USAGE: &str = "\
usage:
  dcemu-dev info GAME
  dcemu-dev run GAME [--frames N]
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

fn parse_frames(rest: &[String], default: u64) -> Result<u64, String> {
    let mut frames = default;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--frames" {
            let val = rest.get(i + 1).ok_or("--frames requires a value")?;
            frames = val.parse().map_err(|_| format!("invalid --frames value '{val}'"))?;
            i += 2;
        } else {
            return Err(format!("unknown option '{}'", rest[i]));
        }
    }
    Ok(frames)
}

fn open_machine(path: &Path) -> Result<Machine, String> {
    let id = identify_path(path)?;
    let mut machine = Machine::new_software(PowerOn::default());
    if matches!(id.format, Some(DiscFormat::Elf | DiscFormat::Bin)) {
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        machine.load_binary(&bytes, id)?;
    } else {
        machine.gdrom.set_identity(id);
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
    if !id.area_symbols.is_empty() {
        println!("areas: {}", id.area_symbols);
    }
    Ok(())
}

fn cmd_run(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("run requires a GAME path")?;
    let frames = parse_frames(&args[1..], 60)?;
    let mut machine = open_machine(Path::new(path))?;
    for _ in 0..frames {
        machine.run_frame();
    }
    let mut frame = PvrFrame::default();
    machine.capture_frame(&mut frame);
    println!("ran {} frames ({}x{})", machine.frame_count, frame.width, frame.height);
    Ok(())
}

fn cmd_reload(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("reload requires a GAME path")?;
    let frames = parse_frames(&args[1..], 20)?;
    let half = frames / 2;

    let mut a = open_machine(Path::new(path))?;
    let mut b = open_machine(Path::new(path))?;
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
        .map_err(|e| format!("failed to read local dump {}: {e}", dump_path))?;
    let _known: &[forge_firmware::Known] = &[];
    let _ = dc_bios::vectors::SYSINFO;
    match forge_firmware::identify(&dump, _known) {
        Ok(name) => println!("identified local dump: {name}"),
        Err(sha1) => println!("local dump sha1 (boundary watch ready): {sha1}"),
    }
    Ok(())
}
