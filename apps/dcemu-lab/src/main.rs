//! Unattended game sweep and screenshot lab for `dcemu`.
//!
//! Opens all game files strictly read-only, runs without any optional extras
//! enabled (Commandment 8), and integrates `forge-lab` / `forge-sweep` formats.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use dc_bus::config::PowerOn;
use dc_bus::traits::{DiscFormat, PvrFrame};
use dc_core::Machine;
use dc_core::identify::identify_path;

/// Git commit stamped at build time (used when publishing lab results).
pub const LAB_COMMIT: &str = env!("LAB_COMMIT");

const USAGE: &str = "\
usage:
  dcemu-lab identify GAME...
  dcemu-lab sweep GAME... [--frames N]
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args[0].as_str() {
        "identify" => cmd_identify(&args[1..]),
        "sweep" => cmd_sweep(&args[1..]),
        other => Err(format!("unknown subcommand '{other}'\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("dcemu-lab: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_identify(paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("identify requires at least one GAME path".into());
    }
    for raw in paths {
        let id = identify_path(Path::new(raw))?;
        println!("{}\t{}\t{}", id.id, id.product_number, id.title);
    }
    Ok(())
}

fn cmd_sweep(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("sweep requires at least one GAME path")?;
    let mut frames: u64 = 60;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--frames" {
            let val = args.get(i + 1).ok_or("--frames requires a value")?;
            frames = val.parse().map_err(|_| format!("invalid --frames '{val}'"))?;
            i += 2;
        } else {
            i += 1;
        }
    }
    let p = Path::new(path);
    let id = identify_path(p)?;
    let mut machine = Machine::new_software(PowerOn::default());
    if matches!(id.format, Some(DiscFormat::Elf | DiscFormat::Bin)) {
        let bytes = std::fs::read(p).map_err(|e| format!("failed to read {}: {e}", p.display()))?;
        machine.load_binary(&bytes, id.clone())?;
    } else {
        machine.load_disc_path(p)?;
    }
    for _ in 0..frames {
        machine.run_frame();
    }
    let mut frame = PvrFrame::default();
    machine.capture_frame(&mut frame);
    let report = serde_json::json!({
        "emulator": "dcemu",
        "system": "dreamcast",
        "commit": LAB_COMMIT,
        "id": id.id,
        "title": id.title,
        "frames": machine.frame_count,
        "width": frame.width,
        "height": frame.height,
        "outcome": format!("{:?}", forge_lab::report::Outcome::Running),
        "sweep_kind": format!("{:?}", forge_sweep::NotStarted::File),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    Ok(())
}
