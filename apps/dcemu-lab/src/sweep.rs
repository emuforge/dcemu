//! Unattended batch sweeping, summary reporting, batch packing, and savestate
//! reload determinism checking on top of `forge-lab`.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use forge_lab::batch::{self, Found, tenths};
use forge_lab::data::{self, Batch, Movie, Run, SHOWN};
use forge_lab::picture::{Control, Print};
use forge_lab::queue::{self, Ended};
use forge_lab::report::{Outcome, Stage, Who, signature, today};
use serde::{Deserialize, Serialize};

use crate::games::{self, Game};
use crate::identify::{self, TitleIdentity};
use crate::session::{DcSession, JPEG_QUALITY, SessionConfig, encode_jpeg_rgba};

/// Emulator id registered in `dcemu-compatibility/emulator.json`.
pub(crate) const EMULATOR_ID: &str = "dcemu";
/// Console system id registered in `dcemu-compatibility/emulator.json`.
pub(crate) const SYSTEM_ID: &str = "dreamcast";
/// Compatibility database repository (`owner/name`).
pub(crate) const COMPAT_REPO: &str = "emuforge/dcemu-compatibility";
/// Build commit stamped by `build.rs` (12 lowercase hex chars, or `...-dirty`).
pub(crate) const COMMIT: &str = env!("LAB_COMMIT");

/// Per-run record filename inside each run folder.
const RECORD_FILE: &str = "sweep.json";
/// How often to inspect the framebuffer during a sweep, in frames.
const LOOK_EVERY: u32 = 30;
/// Frames after the first picture before unattended presses begin.
const FIRST_PRESS: u32 = 240;
/// How often controls are measured from a saved state, in frames (10 s at 60 Hz).
const MEASURE_EVERY: u32 = 600;
/// How long each control-probing branch holds its input, in frames (1 s at 60 Hz).
const HOLD_FRAMES: u32 = 60;
/// Control input pairs probed in priority order (directions first, then action buttons).
const CONTROL_PAIRS: [(&[&str], &[&str]); 3] = [
    (&["left", "stick_left"], &["right", "stick_right"]),
    (&["up", "stick_up"], &["down", "stick_down"]),
    (&["a"], &["start"]),
];
/// Number of leading pairs in [`CONTROL_PAIRS`] that are directional inputs.
const DIRECTIONS: usize = 2;
/// Mean greyscale distance above which a picture counts as a new scene.
const NEW_SCENE: f64 = 12.0;
/// Maximum distinct scenes kept in memory before selecting `SHOWN` (2) JPEGs.
const SCENES_KEPT: usize = 24;
/// Subprocess wall-clock timeout multiplier per emulated second.
const LIMIT_MULTIPLIER: u64 = 16;

/// Per-run JSON record written beside a title's sweep pictures.
///
/// Never stores host file paths or game filenames.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    /// Canonical lowercase title id.
    pub id: String,
    /// Lowercase release token (e.g. `v1-001` or `0`).
    pub release: String,
    /// Display label from IP.BIN metadata.
    pub name: String,
    /// Lab build commit (`LAB_COMMIT`).
    pub commit: String,
    /// UTC date (`YYYY-MM-DD`).
    pub date: String,
    /// How the run ended.
    pub outcome: Outcome,
    /// Cause text (normalized via `signature` before publishing).
    pub why: String,
    /// Emulated seconds executed.
    pub seconds: f64,
    /// Emulated seconds until the first non-blank picture, if any.
    pub first_picture: Option<f64>,
    /// Number of distinct non-blank scenes seen.
    pub scenes: u32,
    /// Control proof measurement, if performed.
    #[serde(default)]
    pub control: Option<Control>,
    /// True when directional inputs proved control (required for `in-game` vouching).
    #[serde(default)]
    pub directions: bool,
    /// Who vouched for `in-game` or `playable`, if anyone.
    #[serde(default)]
    pub vouched: Option<Who>,
    /// Movie credit for `playable` runs, if any.
    #[serde(default)]
    pub movie: Option<Movie>,
    /// Peak AICA audio amplitude observed across the run (`Some(0)` = silence).
    /// Kept in local sweep records and never published in batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_peak: Option<u16>,
    /// Active CPU+GPU backend string (e.g. `jit-vulkan` or `jit-software`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Active Vulkan physical device name when hardware rendering was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_device: Option<String>,
    /// Wall-clock seconds taken by the sweep run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_seconds: Option<f64>,
    /// Average host emulation speed in emulated frames per wall-clock second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_fps: Option<f64>,
    /// 95th-percentile frame wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_frame_ms: Option<f64>,
    /// Maximum single frame wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frame_ms: Option<f64>,
    /// Final SH-4 PC at end of run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_pc: Option<String>,
    /// True if the SH-4 CPU was halted at the end of the run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub halted: bool,
    /// True if SH-4 MMU address translation was enabled at the end of the run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mmu_enabled: bool,
    /// Total HLE BIOS syscalls handled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syscalls: Option<u64>,
    /// Total PowerVR2 TA polygon packets submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ta_packets: Option<u64>,
    /// Total PowerVR2 YUV packets submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yuv_packets: Option<u64>,
    /// Total `STARTRENDER` passes triggered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renders: Option<u64>,
    /// Total SPG VBlanks crossed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vblanks: Option<u64>,
    /// Total Maple DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maple_dmas: Option<u64>,
    /// Total G1 GD-ROM DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g1_dmas: Option<u64>,
    /// Total G2 DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub g2_dmas: Option<u64>,
    /// Total SH-4 Ch2 DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ch2_dmas: Option<u64>,
    /// Total PVR DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvr_dmas: Option<u64>,
    /// Total Sort-DMAs executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_dmas: Option<u64>,
    /// Compiled SH-4 JIT blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jit_blocks: Option<u64>,
    /// SH-4 JIT interpreter fallbacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jit_fallbacks: Option<u64>,
    /// Emulated seconds of the last non-blank picture seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_picture: Option<f64>,
    /// True if a non-blank picture was shown earlier but the final frame was blank.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub went_black: bool,
    /// Trailing emulated seconds during which the framebuffer hash never changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_static_seconds: Option<f64>,
    /// Boot executable filename from IP.BIN (local triage metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_file: Option<String>,
    /// Area symbols from IP.BIN (local triage metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_symbols: Option<String>,
    /// Product number from IP.BIN (local triage metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_number: Option<String>,
    /// True when IP.BIN indicates a Windows CE executable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_wince: bool,
    /// Captured SH-4 SCIF serial console output (local triage metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scif_output: Option<String>,
}

impl Record {
    /// Creates an initial record marked `Crashed` before launching the child
    /// subprocess so an abrupt crash still leaves a valid record.
    pub(crate) fn new(commit: &str, identity: &TitleIdentity) -> Self {
        Self {
            id: identity.id.clone(),
            release: identity.release.clone(),
            name: identity.label.clone(),
            commit: commit.to_owned(),
            date: today(),
            outcome: Outcome::Crashed,
            why: String::new(),
            seconds: 0.0,
            first_picture: None,
            scenes: 0,
            control: None,
            directions: false,
            vouched: None,
            movie: None,
            audio_peak: None,
            backend: None,
            gpu_device: None,
            wall_seconds: None,
            avg_fps: None,
            p95_frame_ms: None,
            max_frame_ms: None,
            final_pc: None,
            halted: false,
            mmu_enabled: false,
            syscalls: None,
            ta_packets: None,
            yuv_packets: None,
            renders: None,
            vblanks: None,
            maple_dmas: None,
            g1_dmas: None,
            g2_dmas: None,
            ch2_dmas: None,
            pvr_dmas: None,
            sort_dmas: None,
            jit_blocks: None,
            jit_fallbacks: None,
            last_picture: None,
            went_black: false,
            tail_static_seconds: None,
            boot_file: (!identity.boot_filename.is_empty()).then(|| identity.boot_filename.clone()),
            area_symbols: (!identity.area_symbols.is_empty())
                .then(|| identity.area_symbols.clone()),
            product_number: identity.product_number.clone(),
            is_wince: identity.is_wince,
            scif_output: None,
        }
    }

    /// Creates an initial record from a curated `games.tsv` catalog entry and
    /// IP.BIN identity metadata.
    pub(crate) fn new_from_game(commit: &str, game: &Game, identity: &TitleIdentity) -> Self {
        let mut rec = Self::new(commit, identity);
        rec.id = game.id.to_owned();
        rec.release = game.release.to_owned();
        rec.name = game.name.to_owned();
        rec
    }

    /// Run output folder under `out` (`<id>-<release>`).
    pub(crate) fn folder(&self, out: &Path) -> PathBuf {
        out.join(format!("{}-{}", self.id, self.release))
    }

    /// Reads `sweep.json` from `folder`.
    pub(crate) fn read(folder: &Path) -> Result<Self, String> {
        let path = folder.join(RECORD_FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Writes `sweep.json` atomically into `folder` via a sibling temp file.
    pub(crate) fn write(&self, folder: &Path) -> Result<(), String> {
        let path = folder.join(RECORD_FILE);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(&path, text.as_bytes())
    }

    /// Computes the compatibility [`Stage`] backed by this record's evidence.
    pub(crate) fn stage(&self) -> Stage {
        match (&self.movie, self.control.filter(Control::proven), self.vouched) {
            (Some(_), _, Some(_)) => Stage::Playable,
            (_, Some(_), Some(_)) => Stage::InGame,
            (_, Some(_), None) => Stage::Responds,
            _ if self.first_picture.is_some() => Stage::Picture,
            _ => Stage::Nothing,
        }
    }

    /// Converts this local record into a publishable `forge_lab::data::Run`.
    pub(crate) fn to_run(&self) -> Run {
        let stage = self.stage();
        Run {
            title: self.id.clone(),
            release: self.release.clone(),
            backend: self.backend.clone().unwrap_or_else(|| "interpreter-software".into()),
            method: Who::Unattended,
            stage,
            outcome: self.outcome,
            reason: signature(&self.why),
            seconds: tenths(self.seconds),
            first_picture: self.first_picture.map(tenths),
            scenes: self.scenes,
            control: self.control,
            vouched: self.vouched.filter(|_| stage >= Stage::InGame),
            movie: self.movie.clone().filter(|_| stage == Stage::Playable),
            pictures: 0,
        }
    }
}

/// Refuses titles listed in `forge_lab::data::BLOCKED` for `system`.
pub(crate) fn check_not_blocked(system: &str, id: &str) -> Result<(), String> {
    if data::is_blocked(system, id) {
        Err(format!("title '{id}' is blocked for system '{system}' (forge_lab::data::BLOCKED)"))
    } else {
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .ok_or_else(|| format!("{}: missing file name", path.display()))?;
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Extracts a concise, path-free panic or error summary from a crashed child's
/// stderr log so `summary` groups crash root causes cleanly.
fn extract_crash_reason(stderr_path: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(stderr_path) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.contains("panicked at") {
            let next = lines.get(idx + 1).copied().unwrap_or("");
            let combined = if next.is_empty() || next.starts_with("note:") {
                (*line).to_owned()
            } else {
                format!("{line}: {next}")
            };
            return combined.chars().take(200).collect();
        }
    }
    for line in &lines {
        if let Some(rest) = line.strip_prefix("dcemu-lab: ") {
            return rest.chars().take(200).collect();
        }
    }
    lines.first().map(|l| l.chars().take(200).collect()).unwrap_or_default()
}

/// Returns existing JPEG scene files in `folder` (`scene00.jpg`, `scene01.jpg`, ...).
pub(crate) fn scene_files(folder: &Path) -> Vec<PathBuf> {
    (0..SCENES_KEPT)
        .map(|n| folder.join(format!("scene{n:02}.jpg")))
        .take_while(|p| p.is_file())
        .collect()
}

/// Reads every valid `sweep.json` record directly under `out`, sorted by
/// `(id, release)`.
pub(crate) fn all_records(out: &Path) -> Vec<(PathBuf, Record)> {
    let mut records = Vec::new();
    let Ok(entries) = std::fs::read_dir(out) else {
        return records;
    };
    for entry in entries.flatten() {
        let folder = entry.path();
        if folder.join(RECORD_FILE).is_file() {
            match Record::read(&folder) {
                Ok(record) => records.push((folder, record)),
                Err(why) => eprintln!("left out: {why}"),
            }
        }
    }
    records.sort_by(|(_, a), (_, b)| (&a.id, &a.release).cmp(&(&b.id, &b.release)));
    records
}

/// Unattended Dreamcast button schedule:
/// - First half: alternates Start and A every 100 frames to advance past
///   publisher logos, VMU prompts, intro FMVs, title screens, and menus
///   (without pressing B).
/// - Second half: holds right (`stick_right` + `right`) and taps A / X without
///   pressing Start (which pauses gameplay) or B (which backs out of menus).
pub(crate) fn unattended_buttons(since_first: u32, second_half: bool) -> Vec<String> {
    let Some(time) = since_first.checked_sub(FIRST_PRESS) else {
        return Vec::new();
    };
    let (turn, at) = (time / 100, time % 100);
    let mut out = Vec::new();
    if second_half {
        if (20..60).contains(&at) {
            out.push("stick_right".to_owned());
            out.push("right".to_owned());
        }
        if at < 10 {
            out.push("a".to_owned());
        } else if (50..60).contains(&at) {
            out.push("x".to_owned());
        }
    } else if at < 10 {
        if turn.is_multiple_of(2) {
            out.push("start".to_owned());
        } else {
            out.push("a".to_owned());
        }
    }
    out
}

/// Runs a single title inside the current process (`sweep --run-one`), writing
/// its `sweep.json` record, up to 2 JPEG pictures (`forge_lab::data::chosen`),
/// `control.jpg` (when controls are proven), and `last.jpg` into `folder`.
pub(crate) fn run_one_with_commit(
    game: &Path,
    seconds: u64,
    folder: &Path,
    commit: &str,
    config: SessionConfig,
) -> Result<Record, String> {
    let ident = identify::identify_path(game)?;
    let catalog = games::all(games::GAMES);
    let mut record = match catalog.get(ident.id.as_str()) {
        Some(entry) => Record::new_from_game(commit, entry, &ident),
        None => Record::new(commit, &ident),
    };
    check_not_blocked(SYSTEM_ID, &record.id)?;
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    for old in scene_files(folder) {
        std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    }
    for extra in ["last.jpg", "control.jpg"] {
        let p = folder.join(extra);
        if p.is_file() {
            let _ = std::fs::remove_file(&p);
        }
    }

    let mut session = match DcSession::open(game, ident, config) {
        Ok(session) => session,
        Err(why) => {
            record.outcome = Outcome::BootError;
            record.why = signature(&why);
            record.audio_peak = None;
            record.write(folder)?;
            return Ok(record);
        }
    };

    record.backend = Some(session.backend_label());
    record.gpu_device = session.gpu_device().map(ToOwned::to_owned);
    let rate = session.rate();
    let total_frames = ((seconds as f64) * rate).round().max(1.0) as u32;
    let final_probe_frame = total_frames.saturating_sub(HOLD_FRAMES);
    let mut best_pair = CONTROL_PAIRS.len() - 1;
    let mut seen: Vec<Print> = Vec::new();
    let mut scene_jpegs: Vec<Vec<u8>> = Vec::new();
    let mut first_frame: Option<u32> = None;
    let mut last_non_blank_frame: Option<u32> = None;
    let mut last_hash: Option<u64> = None;
    let mut static_frames: u32 = 0;
    let mut frame_ms_list: Vec<f64> = Vec::with_capacity(total_frames as usize);

    let wall_start = Instant::now();
    for frame in 1..=total_frames {
        let since = first_frame.map_or(0, |f| frame.saturating_sub(f));
        let held = unattended_buttons(since, frame > total_frames / 2);
        if held.is_empty() {
            session.clear_buttons();
        } else {
            let _ = session.set_buttons(&held);
        }
        let f_start = Instant::now();
        session.step_frame();
        frame_ms_list.push(f_start.elapsed().as_secs_f64() * 1000.0);
        record.seconds = f64::from(frame) / rate;

        if frame.is_multiple_of(LOOK_EVERY) || frame == total_frames {
            let pic_hash = session.picture_hash();
            if last_hash == Some(pic_hash) {
                static_frames = static_frames.saturating_add(LOOK_EVERY);
            } else {
                last_hash = Some(pic_hash);
                static_frames = 0;
            }
            if let Some(print) = session.print().filter(|p| !p.is_blank()) {
                if first_frame.is_none() {
                    first_frame = Some(frame);
                    record.first_picture = Some(record.seconds);
                }
                last_non_blank_frame = Some(frame);
                if seen.iter().all(|other| other.distance(&print) > NEW_SCENE) {
                    if scene_jpegs.len() < SCENES_KEPT
                        && let Ok(jpg) = session.encode_jpeg(JPEG_QUALITY)
                    {
                        scene_jpegs.push(jpg);
                    }
                    seen.push(print);
                }
            }
        }

        let probe_due = since >= FIRST_PRESS
            && frame + HOLD_FRAMES <= total_frames
            && (frame.is_multiple_of(MEASURE_EVERY) || frame == final_probe_frame);
        if probe_due {
            let (pw, ph, prgba) = {
                let (w, h, rgba) = session.capture();
                (w, h, rgba.to_vec())
            };
            if let Ok(Some((pair, control))) =
                session.measure_control(&CONTROL_PAIRS[..=best_pair], HOLD_FRAMES)
            {
                best_pair = pair;
                record.control = Some(control);
                record.directions = pair < DIRECTIONS;
                if pw > 0
                    && ph > 0
                    && let Ok(jpg) = encode_jpeg_rgba(pw, ph, &prgba, JPEG_QUALITY)
                {
                    let _ = std::fs::write(folder.join("control.jpg"), jpg);
                }
            }
        }
    }
    let wall_s = wall_start.elapsed().as_secs_f64().max(1e-6);

    let chosen_range = data::chosen(scene_jpegs.len());
    for (idx, jpg) in scene_jpegs[chosen_range].iter().enumerate() {
        let path = folder.join(format!("scene{idx:02}.jpg"));
        std::fs::write(&path, jpg).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if let Ok(jpg) = session.encode_jpeg(JPEG_QUALITY) {
        let _ = std::fs::write(folder.join("last.jpg"), jpg);
    }

    frame_ms_list.sort_by(f64::total_cmp);
    let p95_idx = ((frame_ms_list.len() * 95) / 100).min(frame_ms_list.len().saturating_sub(1));
    let p95_ms = frame_ms_list.get(p95_idx).copied().unwrap_or(0.0);
    let max_ms = frame_ms_list.last().copied().unwrap_or(0.0);
    let final_blank = session.print().is_none_or(|p| p.is_blank());
    let tel = session.telemetry();

    record.outcome = Outcome::Running;
    record.why.clear();
    record.scenes = u32::try_from(seen.len()).unwrap_or(u32::MAX);
    record.audio_peak = Some(session.audio_peak());
    record.wall_seconds = Some((wall_s * 100.0).round() / 100.0);
    record.avg_fps = Some(((f64::from(total_frames) / wall_s) * 10.0).round() / 10.0);
    record.p95_frame_ms = Some((p95_ms * 100.0).round() / 100.0);
    record.max_frame_ms = Some((max_ms * 100.0).round() / 100.0);
    record.final_pc = Some(format!("0x{:08X}", tel.final_pc));
    record.halted = tel.halted;
    record.mmu_enabled = tel.mmu_enabled;
    record.syscalls = Some(tel.syscalls);
    record.ta_packets = Some(tel.ta_packets);
    record.yuv_packets = Some(tel.yuv_packets);
    record.renders = Some(tel.renders);
    record.vblanks = Some(tel.vblanks);
    record.maple_dmas = Some(tel.maple_dmas);
    record.g1_dmas = Some(tel.g1_dmas);
    record.g2_dmas = Some(tel.g2_dmas);
    record.ch2_dmas = Some(tel.ch2_dmas);
    record.pvr_dmas = Some(tel.pvr_dmas);
    record.sort_dmas = Some(tel.sort_dmas);
    record.jit_blocks = tel.jit_blocks;
    record.jit_fallbacks = tel.jit_fallbacks;
    record.last_picture = last_non_blank_frame.map(|f| f64::from(f) / rate);
    record.went_black = first_frame.is_some() && final_blank;
    record.tail_static_seconds = Some(((f64::from(static_frames) / rate) * 10.0).round() / 10.0);
    if !tel.scif_output.is_empty() {
        record.scif_output = Some(tel.scif_output.chars().take(512).collect());
    }
    record.write(folder)?;
    Ok(record)
}

/// Runs a single title in an isolated child subprocess with a wall-clock limit.
fn sweep_subprocess(
    program: &Path,
    game: &Path,
    record: &Record,
    folder: &Path,
    seconds: u64,
    config: SessionConfig,
) -> Result<Record, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    for old in scene_files(folder) {
        std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    }
    let stderr_path = folder.join("stderr.log");
    let _ = std::fs::remove_file(&stderr_path);
    record.write(folder)?;

    let stderr_io = File::create(&stderr_path).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut command = Command::new(program);
    command
        .args(["sweep", "--run-one"])
        .arg(game)
        .args([
            "--seconds",
            &seconds.to_string(),
            "--cpu",
            config.cpu_arg(),
            "--gpu",
            config.gpu_arg(),
            "--out",
        ])
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_io);
    let limit = Duration::from_secs(60 + LIMIT_MULTIPLIER * seconds);
    let ended = queue::supervise(&mut command, limit).map_err(|e| e.to_string())?;

    let mut result = Record::read(folder)?;
    match ended {
        Ended::Done => {
            if std::fs::metadata(&stderr_path).is_ok_and(|m| m.len() == 0) {
                let _ = std::fs::remove_file(&stderr_path);
            }
            return Ok(result);
        }
        Ended::Crashed => {
            result.outcome = Outcome::Crashed;
            if result.why.is_empty() {
                result.why = extract_crash_reason(&stderr_path);
            }
        }
        Ended::TimedOut => {
            result.outcome = Outcome::Hung;
            if result.why.is_empty() {
                result.why = format!("timed out after {}s", limit.as_secs());
            }
        }
    }
    result.write(folder)?;
    Ok(result)
}

/// Discovers titles in `paths`, optionally taking a stratified A-Z sample of
/// `count` files, refuses blocked titles, and runs each eligible release in its
/// own subprocess using `forge_lab::queue::each`.
pub(crate) fn sweep(
    paths: &[String],
    jobs: usize,
    seconds: u64,
    again: Option<Outcome>,
    count: Option<usize>,
    out: &Path,
    config: SessionConfig,
) -> Result<(), String> {
    let all_files = identify::find_games(paths)?;
    let catalog = games::all(games::GAMES);
    println!("{} files to inspect", all_files.len());

    let mut work: BTreeMap<PathBuf, (PathBuf, Record)> = BTreeMap::new();
    let mut skipped: BTreeMap<&'static str, usize> = BTreeMap::new();
    for path in all_files {
        let ident = match identify::identify_path(&path) {
            Ok(ident) => ident,
            Err(_) => {
                *skipped.entry("unrecognized or unreadable").or_default() += 1;
                continue;
            }
        };
        let Some(game) = catalog.get(ident.id.as_str()) else {
            *skipped.entry("not in games.tsv").or_default() += 1;
            continue;
        };
        if check_not_blocked(SYSTEM_ID, game.id).is_err() {
            *skipped.entry("blocked by forge_lab::data::BLOCKED").or_default() += 1;
            continue;
        }
        let record = Record::new_from_game(COMMIT, game, &ident);
        let folder = record.folder(out);
        match work.entry(folder) {
            Entry::Vacant(entry) => {
                entry.insert((path, record));
            }
            Entry::Occupied(_) => {
                *skipped.entry("duplicate release").or_default() += 1;
            }
        }
    }
    for (why, count) in skipped {
        println!("skipped: {count:5}  {why}");
    }

    if let Some(n) = count
        && n < work.len()
    {
        let keys: Vec<PathBuf> = work.keys().cloned().collect();
        let sampled: BTreeSet<PathBuf> =
            identify::stratify_sample(keys, Some(n)).into_iter().collect();
        work.retain(|folder, _| sampled.contains(folder));
    }

    let total_found = work.len();
    work.retain(|folder, (_, record)| {
        let prev = Record::read(folder).ok();
        match again {
            Some(outcome) => prev.is_some_and(|r| r.outcome == outcome),
            None => prev.is_none_or(|r| r.commit != record.commit),
        }
    });

    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let to_run = work.len();
    let done = AtomicUsize::new(0);
    println!(
        "{to_run} of {total_found} releases to run, {jobs} worker(s), {seconds} s each (cpu={}, gpu={})",
        config.cpu_arg(),
        config.gpu_arg()
    );

    queue::each(work.into_iter().collect(), jobs, |(folder, (path, record))| {
        let idx = done.fetch_add(1, Ordering::Relaxed) + 1;
        match sweep_subprocess(&program, &path, &record, &folder, seconds, config) {
            Ok(done_rec) => {
                let mut flags = Vec::new();
                if done_rec.is_wince {
                    flags.push("WinCE");
                }
                if done_rec.outcome == Outcome::Running && done_rec.audio_peak == Some(0) {
                    flags.push("silent");
                }
                if done_rec.went_black {
                    flags.push("WENT-BLACK");
                }
                if done_rec.tail_static_seconds.is_some_and(|s| s >= 8.0) {
                    flags.push("STATIC-TAIL");
                }
                if done_rec.halted {
                    flags.push("HALTED");
                }
                let fps = done_rec.avg_fps.map_or_else(String::new, |f| format!(" {f:.1}fps"));
                let tag = if flags.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", flags.join(","))
                };
                let why_part = if done_rec.why.is_empty() {
                    String::new()
                } else {
                    format!(" {}", done_rec.why)
                };
                let stage = done_rec.stage().name();
                let ctrl = if done_rec.control.is_some_and(|c| c.proven()) {
                    if done_rec.directions { " dir-ok" } else { " btn-ok" }
                } else {
                    ""
                };
                println!(
                    "[{idx}/{to_run}] {} ({}): {} {stage}{ctrl} scenes={} renders={} sys={}{fps}{why_part}{tag}",
                    done_rec.name,
                    done_rec.release,
                    done_rec.outcome.name(),
                    done_rec.scenes,
                    done_rec.renders.unwrap_or(0),
                    done_rec.syscalls.unwrap_or(0),
                );
            }
            Err(why) => eprintln!("[{idx}/{to_run}] {}: {why}", folder.display()),
        }
    });

    print_summary(out);
    Ok(())
}

/// Aggregated summary of sweep records grouped by stage and normalized cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SummaryReport {
    /// Counts per compatibility stage (`Stage::ALL` order).
    pub stages: [(Stage, usize); 5],
    /// Total records summarized.
    pub total: usize,
    /// Records that showed at least one non-blank picture.
    pub with_picture: usize,
    /// Failure / pictureless buckets keyed by `(outcome_name, signature)` sorted
    /// by descending count.
    pub causes: Vec<((&'static str, String), Vec<String>)>,
    /// Running titles with non-zero `audio_peak`.
    pub audible: usize,
    /// Running titles with `audio_peak == Some(0)`.
    pub silent: Vec<String>,
    /// Titles that showed a picture earlier then ended black.
    pub went_black: usize,
    /// Titles that finished with `renders == 0`.
    pub zero_renders: usize,
    /// Windows CE titles summarized.
    pub wince_total: usize,
    /// Windows CE titles with a picture.
    pub wince_picture: usize,
}

/// Aggregates `records` into stage counts, `signature`-grouped failure causes,
/// and Dreamcast telemetry counters.
pub(crate) fn summarize_records(records: &[Record]) -> SummaryReport {
    let mut stages = [
        (Stage::Nothing, 0),
        (Stage::Picture, 0),
        (Stage::Responds, 0),
        (Stage::InGame, 0),
        (Stage::Playable, 0),
    ];
    let mut with_picture = 0usize;
    let mut cause_map: BTreeMap<(&'static str, String), Vec<String>> = BTreeMap::new();
    let mut audible = 0usize;
    let mut silent = Vec::new();
    let mut went_black = 0usize;
    let mut zero_renders = 0usize;
    let mut wince_total = 0usize;
    let mut wince_picture = 0usize;

    for rec in records {
        let stage = rec.stage();
        for (s, count) in &mut stages {
            if *s == stage {
                *count += 1;
            }
        }
        if rec.first_picture.is_some() {
            with_picture += 1;
        }
        if rec.went_black {
            went_black += 1;
        }
        if rec.outcome == Outcome::Running && rec.renders == Some(0) {
            zero_renders += 1;
        }
        if rec.is_wince {
            wince_total += 1;
            if rec.first_picture.is_some() {
                wince_picture += 1;
            }
        }
        match (rec.outcome, rec.first_picture) {
            (Outcome::Running, Some(_)) => {}
            (Outcome::Running, None) => {
                cause_map
                    .entry((rec.outcome.name(), "without a picture".to_owned()))
                    .or_default()
                    .push(rec.name.clone());
            }
            _ => {
                cause_map
                    .entry((rec.outcome.name(), signature(&rec.why)))
                    .or_default()
                    .push(rec.name.clone());
            }
        }
        if rec.outcome == Outcome::Running {
            match rec.audio_peak {
                Some(0) => silent.push(rec.name.clone()),
                Some(_) => audible += 1,
                None => {}
            }
        }
    }

    let mut causes: Vec<_> = cause_map.into_iter().collect();
    causes.sort_by(|(ka, va), (kb, vb)| vb.len().cmp(&va.len()).then_with(|| ka.cmp(kb)));

    SummaryReport {
        stages,
        total: records.len(),
        with_picture,
        causes,
        audible,
        silent,
        went_black,
        zero_renders,
        wince_total,
        wince_picture,
    }
}

/// Prints the summary report for all sweep records under `out`.
pub(crate) fn print_summary(out: &Path) {
    let records: Vec<Record> = all_records(out).into_iter().map(|(_, r)| r).collect();
    let report = summarize_records(&records);
    for (stage, count) in report.stages {
        println!("{count:5}  {}", stage.name());
    }
    println!(
        "{} releases in {}, {} with a picture (went_black={}, zero_renders={})",
        report.total,
        out.display(),
        report.with_picture,
        report.went_black,
        report.zero_renders,
    );
    if report.wince_total > 0 {
        println!("wince: {}/{} with a picture", report.wince_picture, report.wince_total);
    }
    for ((outcome, why), names) in &report.causes {
        let preview = names.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
        println!("{:5}  {outcome} {why} ({preview})", names.len());
    }
    if report.audible > 0 || !report.silent.is_empty() {
        if report.silent.is_empty() {
            println!("audio: {} audible, 0 silent", report.audible);
        } else {
            let preview = report.silent.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            println!(
                "audio: {} audible, {} silent ({preview})",
                report.audible,
                report.silent.len()
            );
        }
    }
}

/// Lists the files in `paths` that match `games.tsv`, printing `id`, `release`,
/// `name`, and `path` (tab-separated) to stdout and skipped counts to stderr.
pub(crate) fn list_games(paths: &[String]) -> Result<(), String> {
    let files = identify::find_games(paths)?;
    let catalog = games::all(games::GAMES);
    let mut skipped: BTreeMap<&'static str, usize> = BTreeMap::new();
    for path in files {
        let Ok(ident) = identify::identify_path(&path) else {
            *skipped.entry("cannot be read").or_default() += 1;
            continue;
        };
        let Some(game) = catalog.get(ident.id.as_str()) else {
            *skipped.entry("not in games.tsv").or_default() += 1;
            continue;
        };
        if check_not_blocked(SYSTEM_ID, game.id).is_err() {
            *skipped.entry("blocked by forge_lab::data::BLOCKED").or_default() += 1;
            continue;
        }
        println!("{}\t{}\t{}\t{}", game.id, game.release, game.name, path.display());
    }
    for (why, n) in skipped {
        eprintln!("left out: {n:5}  {why}");
    }
    Ok(())
}

/// JSON payload accepted by `dcemu-lab vouch FILE --by agent|person`.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct Seen {
    in_game: BTreeSet<String>,
    playable: BTreeMap<String, Movie>,
}

/// Records human or agent visual vouching for `in-game` or `playable` runs in `out`.
/// Validates every listed run before writing anything.
pub(crate) fn vouch_with_commit(
    file: &Path,
    by: Who,
    out: &Path,
    commit: &str,
) -> Result<(usize, usize), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let seen: Seen = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut records: BTreeMap<String, (PathBuf, Record)> = all_records(out)
        .into_iter()
        .filter(|(_, record)| record.commit == commit)
        .map(|(folder, record)| (format!("{}-{}", record.id, record.release), (folder, record)))
        .collect();

    let names: BTreeSet<&String> = seen.in_game.iter().chain(seen.playable.keys()).collect();
    for &name in &names {
        let (_, record) = records.get_mut(name).ok_or_else(|| format!("{name}: no such run"))?;
        record.movie = seen.playable.get(name).cloned();
        if record.movie.is_none() && !record.control.is_some_and(|c| c.proven()) {
            return Err(format!("{name}: nothing proves that its controls work"));
        }
        if record.movie.is_none() && !record.directions {
            return Err(format!("{name}: no direction did anything, as in a demo"));
        }
        record.vouched = Some(by);
    }
    for name in names {
        let (folder, record) = &records[name];
        record.write(folder)?;
    }
    println!("in game: {}, playable: {}", seen.in_game.len(), seen.playable.len());
    Ok((seen.in_game.len(), seen.playable.len()))
}

/// Packs current-commit runs from `out` into a new batch directory `to`,
/// merging any missing `games.tsv` titles into `titles.json`, validating
/// against `database_dir` (`emulator.json` and `titles.json`), and calling
/// `forge_lab::batch::write` (which refuses `-dirty` builds).
pub(crate) fn pack_with_commit(
    to: &Path,
    database_dir: &Path,
    out: &Path,
    commit: &str,
) -> Result<Batch, String> {
    let database = data::load(database_dir).map_err(|wrong| wrong.join("\n"))?;
    if (&*database.emulator.id, &*database.emulator.system) != (EMULATOR_ID, SYSTEM_ID) {
        return Err("the database is for another emulator or console".into());
    }

    let mut titles = database.titles;
    let catalog: BTreeMap<(&str, &str), Game> =
        games::all(games::GAMES).into_values().map(|g| ((g.id, g.release), g)).collect();

    let mut found = Vec::new();
    let mut skipped_other = 0usize;
    let mut gpu_name: Option<String> = None;

    for (folder, record) in all_records(out) {
        if record.commit != commit {
            skipped_other += 1;
            continue;
        }
        if check_not_blocked(SYSTEM_ID, &record.id).is_err() {
            continue;
        }
        let Some(game) = catalog.get(&(&*record.id, &*record.release)) else {
            skipped_other += 1;
            continue;
        };
        let title = titles.entry(record.id.clone()).or_insert_with(|| game.title());
        title.validate().map_err(|why| format!("titles.json: {}: {why}", title.id))?;

        if gpu_name.is_none()
            && let Some(dev) = record.gpu_device.as_deref()
            && !dev.trim().is_empty()
        {
            gpu_name = Some(dev.to_owned());
        }

        let pictures = if title.pictures {
            let all_pics = scene_files(&folder);
            let range = data::chosen(all_pics.len());
            all_pics[range].to_vec()
        } else {
            Vec::new()
        };
        if pictures.len() > SHOWN {
            return Err(format!("{}: more than {SHOWN} pictures", record.id));
        }
        found.push(Found { run: record.to_run(), pictures });
    }

    let refused: Vec<String> = titles
        .values()
        .filter_map(|t| t.validate().err().map(|why| format!("{}: {why} ({:?})", t.id, t.name)))
        .collect();
    if !refused.is_empty() {
        return Err(format!(
            "the database would refuse these titles; change games.tsv:\n{}",
            refused.join("\n")
        ));
    }

    let host = batch::host(gpu_name.as_deref().unwrap_or("not used"));
    let batch = batch::write(to, EMULATOR_ID, COMPAT_REPO, commit, host, found)?;
    let lines: Result<Vec<_>, _> = titles.values().map(serde_json::to_string).collect();
    let text = format!("[\n{}\n]\n", lines.map_err(|e| e.to_string())?.join(",\n"));
    let titles_path = to.join("titles.json");
    std::fs::write(&titles_path, text).map_err(|e| format!("{}: {e}", titles_path.display()))?;
    println!(
        "{}: {} runs, {:.1} MB of pictures, {} titles; {skipped_other} other-build/non-catalog record(s) skipped",
        to.join(&batch.id).display(),
        batch.runs.len(),
        batch.media.as_ref().map_or(0.0, |m| m.bytes as f64 / 1e6),
        titles.len()
    );
    Ok(batch)
}

/// Runs two headless `Machine` instances on `game`, saves state halfway from
/// the first, dirties and loads that state into the second, and verifies every
/// subsequent frame matches identically.
pub(crate) fn reload(
    game: &Path,
    seconds: u64,
    frames_override: Option<u32>,
) -> Result<u32, String> {
    let ident = identify::identify_path(game)?;
    check_not_blocked(SYSTEM_ID, &ident.id)?;
    let mut first = DcSession::open(game, ident.clone(), SessionConfig::deterministic())?;
    let mut second = DcSession::open(game, ident, SessionConfig::deterministic())?;

    let rate = first.rate();
    let total_frames =
        frames_override.unwrap_or_else(|| ((seconds as f64) * rate).round() as u32).max(2);
    let half = (total_frames / 2).max(1);
    let dirty = (half / 2).max(1);
    let verify_frames = (total_frames - half).max(1);

    for _ in 0..half {
        first.step_frame();
    }
    let state = first.save_state();

    for _ in 0..dirty {
        second.step_frame();
    }
    second.load_state(&state)?;

    for step in 0..verify_frames {
        first.step_frame();
        second.step_frame();
        let digest_a = first.frame_digest();
        let digest_b = second.frame_digest();
        if digest_a != digest_b {
            return Err(format!(
                "frame {} differed after reloading savestate from frame {half}",
                half + step + 1
            ));
        }
    }
    Ok(verify_frames)
}
