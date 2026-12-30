//! Unattended batch runner and interactive session lab for `dcemu`.
//!
//! Built on `forge-lab`, `dc-core`, `dc-pvr`, `dc-pvr-vk`, and `jpeg-encoder`.
//! Opens all game media strictly read-only, runs hardware-accurate base
//! settings with zero extras enabled (Commandment 8), runs each swept title in
//! an isolated subprocess with a wall-clock timeout, refuses titles listed in
//! `forge_lab::data::BLOCKED`, and refuses to `pack` builds stamped with
//! `-dirty` by `build.rs`.
#![forbid(unsafe_code)]

mod games;
mod identify;
mod server;
mod session;
mod sweep;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dc_bus::config::{CpuMode, GpuMode};
use forge_lab::report::{Outcome, Who};

/// Git commit stamped at build time (used when publishing lab results).
pub const LAB_COMMIT: &str = env!("LAB_COMMIT");

const LONGEST_SECONDS: u64 = 3600;
const MAX_JOBS: u64 = 256;
const DEFAULT_OUT: &str = "local/lab";
const DEFAULT_SERVE_OUT: &str = "local/lab/serve";

const USAGE: &str = "\
usage:
  dcemu-lab identify GAME|FOLDER... [--count N]
      identify Dreamcast discs (.chd/.gdi/.cdi/.cue/.iso/.zip) and .elf/.bin files
  dcemu-lab list GAME|FOLDER...
      list retail releases present in games.tsv (id, release, name, path)
  dcemu-lab sweep GAME|FOLDER... [--jobs N] [--seconds N] [--again OUTCOME]
      [--count N] [--out DIR] [--cpu auto|jit|interpreter] [--gpu software|vulkan|auto]
      run each retail release in games.tsv in its own subprocess with a wall-clock
      timeout, measuring controls (control.jpg) and writing sweep.json and up to 2
      JPEG pictures per release (plus last.jpg).
      Defaults to --cpu auto --gpu software for portable CI safety.
  dcemu-lab summary [--out DIR]
      group sweep outcomes and failure causes by normalized signature
  dcemu-lab vouch FILE --by agent|person [--out DIR]
      note what was seen of this build's runs. FILE is JSON:
      {\"in-game\": [RUN...], \"playable\": {RUN: MOVIE}}. In game requires a proven
      directional control measurement and visual inspection of control.jpg.
  dcemu-lab pack FOLDER --database DIR [--out DIR]
      validate runs against games.tsv and DIR/titles.json and write a publishable
      batch JSON, pictures tar, and updated titles.json to new FOLDER (refuses -dirty)
  dcemu-lab serve GAME [--out DIR] [--cpu auto|jit|interpreter] [--gpu software|vulkan|auto]
      open GAME read-only and accept interactive commands on OUT/socket
  dcemu-lab ask SOCKET COMMAND...
      send semicolon-separated forge-lab commands to a running serve socket
  dcemu-lab reload GAME [--seconds N] [--frames N]
      run two headless consoles, reload state halfway, and verify frames match
  dcemu-lab help

OUTCOME: running relaunched exited fatal boot-error crashed hung
DIR defaults to local/lab (local/lab/serve for serve). Games are opened read-only.
";

#[derive(Debug)]
struct ParsedArgs {
    plain: Vec<String>,
    options: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

impl ParsedArgs {
    fn parse(args: &[String], known_opts: &[&str], known_flags: &[&str]) -> Result<Self, String> {
        let mut plain = Vec::new();
        let mut options = BTreeMap::new();
        let mut flags = BTreeSet::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.strip_prefix("--") {
                None => plain.push(arg.clone()),
                Some(name) if known_opts.contains(&name) => {
                    let value = iter.next().ok_or_else(|| format!("--{name} needs a value"))?;
                    options.insert(name.to_owned(), value.clone());
                }
                Some(name) if known_flags.contains(&name) => {
                    flags.insert(name.to_owned());
                }
                Some(name) => return Err(format!("unknown option --{name}")),
            }
        }
        Ok(Self { plain, options, flags })
    }

    fn number(&self, name: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
        let Some(raw) = self.options.get(name) else {
            return Ok(default);
        };
        raw.parse::<u64>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("--{name} must be an integer from {min} to {max}"))
    }

    fn optional_count(&self) -> Result<Option<usize>, String> {
        if !self.options.contains_key("count") {
            return Ok(None);
        }
        let n = self.number("count", 1, 1, 100_000)?;
        Ok(Some(usize::try_from(n).unwrap_or(usize::MAX)))
    }

    fn out(&self, default: &str) -> PathBuf {
        self.options.get("out").map_or_else(|| PathBuf::from(default), PathBuf::from)
    }

    fn one_path(&self) -> Result<&Path, String> {
        match self.plain.as_slice() {
            [one] => Ok(Path::new(one)),
            _ => Err("exactly one path is required".into()),
        }
    }

    fn session_config(&self) -> Result<session::SessionConfig, String> {
        let mut cfg = session::SessionConfig::default();
        if let Some(raw) = self.options.get("cpu") {
            cfg.cpu = match raw.to_ascii_lowercase().as_str() {
                "auto" | "automatic" => CpuMode::Automatic,
                "jit" => CpuMode::Jit,
                "interpreter" | "interp" => CpuMode::Interpreter,
                _ => return Err(format!("--cpu must be auto, jit, or interpreter (got '{raw}')")),
            };
        }
        if let Some(raw) = self.options.get("gpu") {
            cfg.gpu = match raw.to_ascii_lowercase().as_str() {
                "auto" | "automatic" => GpuMode::Automatic,
                "vulkan" | "vk" => GpuMode::Vulkan,
                "software" | "sw" | "cpu" => GpuMode::Software,
                _ => return Err(format!("--gpu must be software, vulkan, or auto (got '{raw}')")),
            };
        }
        Ok(cfg)
    }
}

fn cmd_identify(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["count"], &[])?;
    let count = parsed.optional_count()?;
    let files = identify::stratify_sample(identify::find_games(&parsed.plain)?, count);
    let mut errors = 0usize;
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match identify::identify_path(path) {
            Ok(ident) => {
                let product = ident.product_number.as_deref().unwrap_or("-");
                let area = if ident.area_symbols.is_empty() { "-" } else { &ident.area_symbols };
                let boot = if ident.boot_filename.is_empty() { "-" } else { &ident.boot_filename };
                println!(
                    "{}\t{}\t{product}\t{area}\t{boot}\t{}\t{name}",
                    ident.id, ident.release, ident.label
                );
            }
            Err(why) => {
                eprintln!("{name}: {why}");
                errors += 1;
            }
        }
    }
    if errors > 0 && errors == files.len() {
        return Err(format!("failed to identify all {errors} file(s)"));
    }
    Ok(())
}

fn cmd_sweep(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(
        args,
        &["jobs", "seconds", "again", "count", "out", "cpu", "gpu"],
        &["run-one"],
    )?;
    let seconds = parsed.number("seconds", 60, 1, LONGEST_SECONDS)?;
    let out = parsed.out(DEFAULT_OUT);
    let config = parsed.session_config()?;

    if parsed.flags.contains("run-one") {
        let game = parsed.one_path()?;
        let _ = sweep::run_one_with_commit(game, seconds, &out, LAB_COMMIT, config)?;
        return Ok(());
    }

    let jobs = usize::try_from(parsed.number("jobs", 4, 1, MAX_JOBS)?).unwrap_or(1);
    let count = parsed.optional_count()?;
    let again = parsed
        .options
        .get("again")
        .map(|name| {
            Outcome::ALL
                .into_iter()
                .find(|o| o.name() == name)
                .ok_or_else(|| format!("unknown outcome '{name}'"))
        })
        .transpose()?;
    sweep::sweep(&parsed.plain, jobs, seconds, again, count, &out, config)
}

fn cmd_summary(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["out"], &[])?;
    if !parsed.plain.is_empty() {
        return Err("summary takes no positional arguments, only --out DIR".into());
    }
    sweep::print_summary(&parsed.out(DEFAULT_OUT));
    Ok(())
}

fn cmd_list(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &[], &[])?;
    sweep::list_games(&parsed.plain)
}

fn cmd_vouch(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["by", "out"], &[])?;
    let file = parsed.one_path()?;
    let by = match parsed.options.get("by").map(String::as_str) {
        Some("agent") => Who::Agent,
        Some("person") => Who::Person,
        _ => return Err("--by agent or --by person is required".into()),
    };
    let out = parsed.out(DEFAULT_OUT);
    let _ = sweep::vouch_with_commit(file, by, &out, LAB_COMMIT)?;
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["database", "out"], &[])?;
    let to = parsed.one_path()?;
    let database = parsed.options.get("database").ok_or("--database DIR is required")?;
    let out = parsed.out(DEFAULT_OUT);
    let _ = sweep::pack_with_commit(to, Path::new(database), &out, LAB_COMMIT)?;
    Ok(())
}

fn cmd_serve(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["out", "cpu", "gpu"], &[])?;
    let game = parsed.one_path()?;
    let out = parsed.out(DEFAULT_SERVE_OUT);
    let config = parsed.session_config()?;
    server::serve(game, &out, config)
}

fn cmd_ask(args: &[String]) -> Result<(), String> {
    let Some((socket, rest)) = args.split_first() else {
        return Err("ask requires SOCKET COMMAND...".into());
    };
    if rest.is_empty() {
        return Err("ask requires at least one COMMAND".into());
    }
    let line = rest.join(" ");
    let reply = server::ask(Path::new(socket), &line)?;
    println!("{reply}");
    Ok(())
}

fn cmd_reload(args: &[String]) -> Result<(), String> {
    let parsed = ParsedArgs::parse(args, &["seconds", "frames"], &[])?;
    let game = parsed.one_path()?;
    let seconds = parsed.number("seconds", 2, 1, LONGEST_SECONDS)?;
    let frames = if parsed.options.contains_key("frames") {
        let n = parsed.number("frames", 2, 2, LONGEST_SECONDS * 60)?;
        Some(u32::try_from(n).unwrap_or(u32::MAX))
    } else {
        None
    };
    let checked = sweep::reload(game, seconds, frames)?;
    println!("{checked} frames matched after reload");
    Ok(())
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(());
    };
    match command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        "--version" | "-V" => {
            println!("dcemu-lab {} ({LAB_COMMIT})", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "identify" => cmd_identify(rest),
        "list" => cmd_list(rest),
        "sweep" => cmd_sweep(rest),
        "summary" => cmd_summary(rest),
        "vouch" => cmd_vouch(rest),
        "pack" => cmd_pack(rest),
        "serve" => cmd_serve(rest),
        "ask" => cmd_ask(rest),
        "reload" => cmd_reload(rest),
        other => Err(format!("unknown subcommand '{other}'\n{USAGE}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("dcemu-lab: {msg}");
            ExitCode::FAILURE
        }
    }
}
