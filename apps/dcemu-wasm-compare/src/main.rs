//! Headless programmatic WASM-path visual & performance compare lab for `dcemu`.
//!
//! Runs Dreamcast `.chd` / `.gdi` / `.cdi` / `.cue` titles (or sweeps whole
//! directories with `forge_wasm_compare::discover_roms`) using a shadow
//! `TeePvrBackend` driving BOTH desktop `VulkanPvrBackend` (reference) and
//! `PacketPvrBackend` -> `"PVR2"` -> literal browser shaders from
//! `apps/dcemu-wasm/dcemu-gpu.mjs`:
//! - **WebGPU** (`WGSL_*`) on native `wgpu` (`WgpuPvr2Runner`)
//! - **WebGL2** (`GLSL_*` ES 3.00) on native headless EGL/GLES3 (`Gl2Pvr2Runner`, Linux)
//!
//! Evaluates 1x frames with `forge_wasm_compare::compare_rgba_interior_3x3`
//! (3x3 edge-jitter-filtered interior-pixel oracle) + PSNR/MAE, supports
//! `O(log2(N))` draw-op bisection (`bisect_first_divergence`), and writes
//! 3-panel visual diff triptych PNGs for divergent frames.

#[cfg(target_os = "linux")]
mod gl2_pvr2;
mod wgpu_pvr2;

use std::any::Any;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use dc_bus::config::{CpuMode, GpuMode, PowerOn, PvrRenderConfig};
use dc_bus::extras::ExtraHooks;
use dc_bus::traits::{ControllerInput, MaplePort, PvrBackend, PvrFrame, controller_buttons};
use dc_core::Machine;
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_packet::PacketPvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
use forge_wasm_compare::{
    GameReport, MemDiffStats, bisect_first_divergence, compare_rgba, compare_rgba_interior_3x3,
    discover_roms, is_nearly_black, print_ranked_summary, resize_rgba, sanitize_filename,
    write_triptych_png,
};

#[cfg(target_os = "linux")]
use crate::gl2_pvr2::Gl2Pvr2Runner;
use crate::wgpu_pvr2::{WgpuPvr2Runner, parse_pvr2};

const DC_EXTS: &[&str] = &[".chd", ".gdi", ".cdi", ".cue"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendMode {
    WebGpu,
    WebGl2,
    Both,
}

impl BackendMode {
    const fn uses_webgpu(self) -> bool {
        matches!(self, Self::WebGpu | Self::Both)
    }

    const fn uses_webgl2(self) -> bool {
        matches!(self, Self::WebGl2 | Self::Both)
    }
}

struct TeePvrBackend {
    ref_backend: Box<dyn PvrBackend>,
    pkt_backend: PacketPvrBackend,
}

impl TeePvrBackend {
    fn new(config: PvrRenderConfig, use_software_ref: bool) -> Self {
        let ref_backend: Box<dyn PvrBackend> = if use_software_ref {
            Box::new(SoftwarePvrBackend::new())
        } else {
            match VulkanPvrBackend::try_new(config) {
                Ok(vk) => Box::new(vk),
                Err(e) => {
                    eprintln!("dcemu-wasm-compare: Vulkan unavailable ({e}), using software ref");
                    Box::new(SoftwarePvrBackend::new())
                }
            }
        };
        Self { ref_backend, pkt_backend: PacketPvrBackend::new(config) }
    }
}

impl PvrBackend for TeePvrBackend {
    fn name(&self) -> &'static str {
        "Tee(Ref+PVR2)"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.ref_backend.set_config(config);
        self.pkt_backend.set_config(config);
    }

    fn config(&self) -> PvrRenderConfig {
        self.ref_backend.config()
    }

    fn on_vram_write(&mut self, offset: u32, len: u32) {
        self.ref_backend.on_vram_write(offset, len);
        self.pkt_backend.on_vram_write(offset, len);
    }

    fn submit_ta_packet(&mut self, packet: &[u8; 32], vram: &[u8]) {
        self.ref_backend.submit_ta_packet(packet, vram);
        self.pkt_backend.submit_ta_packet(packet, vram);
    }

    fn start_render(&mut self, vram: &mut [u8], palette: &[u32; 1024]) {
        let mut none = ExtraHooks::default();
        self.start_render_with_extras(vram, palette, &mut none);
    }

    fn start_render_with_extras(
        &mut self,
        vram: &mut [u8],
        palette: &[u32; 1024],
        extras: &mut ExtraHooks,
    ) {
        self.ref_backend.start_render_with_extras(vram, palette, extras);
        self.pkt_backend.start_render_with_extras(vram, palette, extras);
    }

    fn sync_regs(&mut self, regs: &[u32; 128], fog_table: &[u32; 128]) {
        self.ref_backend.sync_regs(regs, fog_table);
        self.pkt_backend.sync_regs(regs, fog_table);
    }

    fn list_init(&mut self) {
        self.ref_backend.list_init();
        self.pkt_backend.list_init();
    }

    fn ta_soft_reset(&mut self) {
        self.ref_backend.ta_soft_reset();
        self.pkt_backend.ta_soft_reset();
    }

    fn list_continue(&mut self) {
        self.ref_backend.list_continue();
        self.pkt_backend.list_continue();
    }

    fn notify_palette_write(&mut self) {
        self.ref_backend.notify_palette_write();
        self.pkt_backend.notify_palette_write();
    }

    fn invalidate_caches(&mut self) {
        self.ref_backend.invalidate_caches();
        self.pkt_backend.invalidate_caches();
    }

    fn restore_ta_state(&mut self, snapshot: &dyn Any) {
        self.ref_backend.restore_ta_state(snapshot);
        self.pkt_backend.restore_ta_state(snapshot);
    }

    fn flush_vram_writeback(&mut self, vram: &mut [u8]) {
        self.ref_backend.flush_vram_writeback(vram);
        self.pkt_backend.flush_vram_writeback(vram);
    }

    fn flush_vram_writeback_if_overlapping(&mut self, offset32: u32, len: u32, vram: &mut [u8]) {
        self.ref_backend.flush_vram_writeback_if_overlapping(offset32, len, vram);
        self.pkt_backend.flush_vram_writeback_if_overlapping(offset32, len, vram);
    }

    fn flush_vram_writeback_if_overlapping_64(&mut self, addr64: u32, len: u32, vram: &mut [u8]) {
        self.ref_backend.flush_vram_writeback_if_overlapping_64(addr64, len, vram);
        self.pkt_backend.flush_vram_writeback_if_overlapping_64(addr64, len, vram);
    }

    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame) {
        self.ref_backend.read_display_rgba(vram, out);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Config {
    gpu: Option<String>,
    backend: BackendMode,
    mjs_path: PathBuf,
    inputs: Vec<PathBuf>,
    out_dir: PathBuf,
    frames: u64,
    sample_every: u64,
    sample_from: u64,
    scale: u8,
    software_ref: bool,
    interpreter: bool,
    bench_only: bool,
    press_start: bool,
    save_all: bool,
    force_d24: bool,
    dump_pkt: Option<PathBuf>,
    state_path: Option<PathBuf>,
    script: Vec<(u64, u16)>,
    psnr_threshold: f64,
    rgb_tol: u8,
    bisect: bool,
    bisect_min_px: u32,
    dedupe_region: bool,
    limit: Option<usize>,
    offset: usize,
    stride: usize,
    threads: usize,
    quiet: bool,
}

fn parse_script(spec: &str) -> Result<Vec<(u64, u16)>, String> {
    let mut out = Vec::new();
    for item in spec.split(',').filter(|s| !s.is_empty()) {
        let (f_s, b_s) =
            item.split_once(':').ok_or_else(|| format!("bad --script item `{item}`"))?;
        let f: u64 = f_s.parse().map_err(|_| format!("bad frame `{f_s}`"))?;
        let btn = match b_s.to_ascii_uppercase().as_str() {
            "START" => controller_buttons::START,
            "A" => controller_buttons::A,
            "B" => controller_buttons::B,
            "X" => controller_buttons::X,
            "Y" => controller_buttons::Y,
            "UP" => controller_buttons::UP,
            "DOWN" => controller_buttons::DOWN,
            "LEFT" => controller_buttons::LEFT,
            "RIGHT" => controller_buttons::RIGHT,
            _ => return Err(format!("unknown button `{b_s}`")),
        };
        out.push((f, btn));
    }
    Ok(out)
}

enum CliAction {
    Run(Box<Config>),
    Help,
    Version,
}

const USAGE: &str = "\
usage: dcemu-wasm-compare [OPTIONS] <disc_or_dir ...>

options:
  --backend MODE       webgpu | webgl2 | both (default: webgpu)
  --frames N           frames to run per disc (default: 600)
  --sample-every N     compare every Nth frame (default: 60)
  --sample-from N      first frame to compare (default: 180)
  --scale 1..8         internal render scale (default: 1)
  --gpu NAME           select wgpu adapter substring
  --mjs PATH           path to dcemu-gpu.mjs (default: apps/dcemu-wasm/dcemu-gpu.mjs)
  --out DIR            output directory for diff PNGs (default: target/wasm-compare)
  --state PATH         load a dcemu savestate before running
  --script SPEC        button tap script (FRAME:BTN,...)
  --software-ref       compare against software PVR2 instead of Vulkan
  --interpreter        run SH-4 interpreter instead of JIT
  --bench-only         skip GPU compare and benchmark core + packet encoding
  --save-all           save diff PNGs for every sampled frame
  --no-start           disable periodic Start/A auto-press
  --force-d24          emulate depth24plus-stencil8 fallback on WebGPU
  --dump-pkt DIR       dump raw PVR2 packets into DIR
  --threshold DB       PSNR threshold for diff PNGs (default: 38.0)
  --rgb-tol N          per-channel RGB tolerance for 3x3 interior oracle (default: 16)
  --bisect             binary-search offending draw op when WebGPU vs WebGL2 diverges
  --bisect-min-px N    minimum interior bad pixels to trigger bisect (default: 25)
  --dedupe-region      keep one canonical retail dump per title when scanning dirs
  --limit N            cap number of discovered discs
  --offset N           skip first N discovered discs
  --stride N           take every Nth discovered disc (default: 1)
  --threads N          parallel disc harvest threads (default: 4 for multi-disc, 1 for single)
  --quiet              suppress per-frame logs, print per-game summary only
  -h, --help           show this help message
  -V, --version        show version";

fn parse_args() -> Result<CliAction, String> {
    let mut cfg = Config {
        gpu: None,
        backend: BackendMode::WebGpu,
        mjs_path: PathBuf::from("apps/dcemu-wasm/dcemu-gpu.mjs"),
        inputs: Vec::new(),
        out_dir: PathBuf::from("target/wasm-compare"),
        frames: 600,
        sample_every: 60,
        sample_from: 180,
        scale: 1,
        software_ref: false,
        interpreter: false,
        bench_only: false,
        press_start: true,
        save_all: false,
        force_d24: false,
        dump_pkt: None,
        state_path: None,
        script: Vec::new(),
        psnr_threshold: 38.0,
        rgb_tol: 16,
        bisect: false,
        bisect_min_px: 25,
        dedupe_region: false,
        limit: None,
        offset: 0,
        stride: 1,
        threads: 0,
        quiet: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--backend" => {
                let s = args.next().ok_or("--backend needs webgpu|webgl2|both")?;
                cfg.backend = match s.to_ascii_lowercase().as_str() {
                    "webgpu" | "wgpu" => BackendMode::WebGpu,
                    "webgl2" | "gl2" | "gl" => BackendMode::WebGl2,
                    "both" | "all" => BackendMode::Both,
                    _ => return Err(format!("unknown --backend `{s}`")),
                };
            }
            "--gpu" => cfg.gpu = Some(args.next().ok_or("--gpu needs value")?),
            "--mjs" => cfg.mjs_path = PathBuf::from(args.next().ok_or("--mjs needs path")?),
            "--out" => cfg.out_dir = PathBuf::from(args.next().ok_or("--out needs dir")?),
            "--state" => {
                cfg.state_path = Some(PathBuf::from(args.next().ok_or("--state needs path")?))
            }
            "--frames" => {
                cfg.frames = args
                    .next()
                    .ok_or("--frames needs number")?
                    .parse()
                    .map_err(|_| "bad --frames")?;
            }
            "--sample-every" => {
                cfg.sample_every = args
                    .next()
                    .ok_or("--sample-every needs number")?
                    .parse::<u64>()
                    .map_err(|_| "bad --sample-every")?
                    .max(1);
            }
            "--sample-from" => {
                cfg.sample_from = args
                    .next()
                    .ok_or("--sample-from needs number")?
                    .parse()
                    .map_err(|_| "bad --sample-from")?;
            }
            "--script" => {
                let s = args.next().ok_or("--script needs spec")?;
                cfg.script = parse_script(&s)?;
                cfg.press_start = false;
            }
            "--force-d24" => cfg.force_d24 = true,
            "--dump-pkt" => {
                cfg.dump_pkt = Some(PathBuf::from(args.next().ok_or("--dump-pkt needs dir")?))
            }
            "--scale" => {
                cfg.scale =
                    args.next().ok_or("--scale needs 1..8")?.parse().map_err(|_| "bad --scale")?;
            }
            "--software-ref" => cfg.software_ref = true,
            "--interpreter" => cfg.interpreter = true,
            "--bench-only" => cfg.bench_only = true,
            "--save-all" => cfg.save_all = true,
            "--no-start" => cfg.press_start = false,
            "--dedupe-region" => cfg.dedupe_region = true,
            "--bisect" => cfg.bisect = true,
            "--quiet" => cfg.quiet = true,
            "--rgb-tol" => {
                cfg.rgb_tol = args
                    .next()
                    .ok_or("--rgb-tol needs 0..255")?
                    .parse()
                    .map_err(|_| "bad --rgb-tol")?;
            }
            "--bisect-min-px" => {
                cfg.bisect_min_px = args
                    .next()
                    .ok_or("--bisect-min-px needs number")?
                    .parse()
                    .map_err(|_| "bad --bisect-min-px")?;
            }
            "--limit" => {
                cfg.limit = Some(
                    args.next()
                        .ok_or("--limit needs number")?
                        .parse()
                        .map_err(|_| "bad --limit")?,
                );
            }
            "--offset" => {
                cfg.offset = args
                    .next()
                    .ok_or("--offset needs number")?
                    .parse()
                    .map_err(|_| "bad --offset")?;
            }
            "--stride" => {
                cfg.stride = args
                    .next()
                    .ok_or("--stride needs number")?
                    .parse::<usize>()
                    .map_err(|_| "bad --stride")?
                    .max(1);
            }
            "--threads" => {
                cfg.threads = args
                    .next()
                    .ok_or("--threads needs number")?
                    .parse()
                    .map_err(|_| "bad --threads")?;
            }
            "--threshold" => {
                cfg.psnr_threshold = args
                    .next()
                    .ok_or("--threshold needs float")?
                    .parse()
                    .map_err(|_| "bad --threshold")?;
            }
            s if s.starts_with('-') => return Err(format!("unknown flag {s}")),
            path => cfg.inputs.push(PathBuf::from(path)),
        }
    }
    if cfg.inputs.is_empty() {
        return Err(USAGE.into());
    }
    Ok(CliAction::Run(Box::new(cfg)))
}

struct CapturedStep {
    frame: u64,
    pkt_buf: Vec<u8>,
    ref_frame: Option<(u32, u32, Vec<u8>)>,
}

struct DiscCapture {
    disc_path: PathBuf,
    name: String,
    err: Option<String>,
    steps: Vec<CapturedStep>,
    frames_3d: u64,
    max_draws: u32,
    max_modvols: u32,
    oit_frames: u64,
    presort_frames: u64,
    ms_per_frame: f64,
}

fn harvest_disc(disc_path: &Path, cfg: &Config) -> DiscCapture {
    let name = disc_path
        .file_stem()
        .map_or_else(|| "disc".to_owned(), |s| s.to_string_lossy().into_owned());
    let render_cfg = PvrRenderConfig {
        render_scale: cfg.scale,
        per_pixel_oit: true,
        ..PvrRenderConfig::default()
    };
    let power_on = PowerOn {
        gpu: if cfg.software_ref { GpuMode::Software } else { GpuMode::Vulkan },
        cpu: if cfg.interpreter { CpuMode::Interpreter } else { CpuMode::Automatic },
        render: render_cfg,
        ..PowerOn::default()
    };
    let tee = TeePvrBackend::new(render_cfg, cfg.software_ref);
    let mut machine = Machine::new(power_on, Box::new(tee));
    if let Err(e) = machine.load_disc_opened(disc_path) {
        return DiscCapture {
            disc_path: disc_path.to_path_buf(),
            name,
            err: Some(format!("load failed: {e}")),
            steps: Vec::new(),
            frames_3d: 0,
            max_draws: 0,
            max_modvols: 0,
            oit_frames: 0,
            presort_frames: 0,
            ms_per_frame: 0.0,
        };
    }
    if let Some(ref st_path) = cfg.state_path {
        match std::fs::read(st_path) {
            Ok(bytes) => {
                if let Err(e) = machine.load_state(&bytes) {
                    return DiscCapture {
                        disc_path: disc_path.to_path_buf(),
                        name,
                        err: Some(format!("load_state failed: {e}")),
                        steps: Vec::new(),
                        frames_3d: 0,
                        max_draws: 0,
                        max_modvols: 0,
                        oit_frames: 0,
                        presort_frames: 0,
                        ms_per_frame: 0.0,
                    };
                }
            }
            Err(e) => {
                return DiscCapture {
                    disc_path: disc_path.to_path_buf(),
                    name,
                    err: Some(format!("read state failed: {e}")),
                    steps: Vec::new(),
                    frames_3d: 0,
                    max_draws: 0,
                    max_modvols: 0,
                    oit_frames: 0,
                    presort_frames: 0,
                    ms_per_frame: 0.0,
                };
            }
        }
    }

    let mut ref_frame = PvrFrame::default();
    let mut pkt_buf = Vec::new();
    let mut steps = Vec::new();
    let mut frames_3d = 0u64;
    let mut max_draws = 0u32;
    let mut max_modvols = 0u32;
    let mut oit_frames = 0u64;
    let mut presort_frames = 0u64;

    let t_start = Instant::now();
    for f in 1..=cfg.frames {
        let mut buttons = 0u16;
        if !cfg.script.is_empty() {
            for &(sf, sb) in &cfg.script {
                if f >= sf && f < sf + 6 {
                    buttons |= sb;
                }
            }
        } else if cfg.press_start && f >= 200 {
            let phase = (f - 200) % 90;
            if phase < 5 {
                buttons = if f < 550 { controller_buttons::START } else { controller_buttons::A };
            }
        }
        machine.set_controller(MaplePort::A, ControllerInput { buttons, ..Default::default() });
        machine.run_frame();

        let pkt_dims = {
            let tee = machine
                .pvr
                .backend
                .as_any_mut()
                .downcast_mut::<TeePvrBackend>()
                .expect("TeePvrBackend");
            tee.pkt_backend.write_gpu_packet(&machine.pvr.vram, &mut pkt_buf)
        };
        let Some((_pw, _ph)) = pkt_dims else {
            continue;
        };
        let parsed = match parse_pvr2(&pkt_buf) {
            Ok(p) => p,
            Err(e) => {
                return DiscCapture {
                    disc_path: disc_path.to_path_buf(),
                    name,
                    err: Some(format!("frame {f} parse error: {e}")),
                    steps,
                    frames_3d,
                    max_draws,
                    max_modvols,
                    oit_frames,
                    presort_frames,
                    ms_per_frame: 0.0,
                };
            }
        };
        if parsed.has_3d {
            frames_3d += 1;
            max_draws = max_draws.max(parsed.draw_op_count);
            max_modvols = max_modvols.max(parsed.mod_op_count);
            if parsed.autosort {
                oit_frames += 1;
            } else {
                presort_frames += 1;
            }
        }

        let do_sample = f >= cfg.sample_from && ((f % cfg.sample_every == 0) || f == cfg.frames);
        let need_tex_sync = !parsed.tex_uploads.is_empty() || parsed.reset_tex_cache;
        if !do_sample && !need_tex_sync {
            continue;
        }
        let captured_ref = if do_sample {
            machine.pvr.backend.read_display_rgba(&machine.pvr.vram, &mut ref_frame);
            if ref_frame.width > 0 && ref_frame.height > 0 {
                Some((ref_frame.width, ref_frame.height, ref_frame.rgba.clone()))
            } else {
                None
            }
        } else {
            None
        };
        steps.push(CapturedStep { frame: f, pkt_buf: pkt_buf.clone(), ref_frame: captured_ref });
    }

    let elapsed = t_start.elapsed().as_secs_f64();
    let ms_per_frame = (elapsed * 1000.0) / (cfg.frames.max(1) as f64);

    DiscCapture {
        disc_path: disc_path.to_path_buf(),
        name,
        err: None,
        steps,
        frames_3d,
        max_draws,
        max_modvols,
        oit_frames,
        presort_frames,
        ms_per_frame,
    }
}

fn describe_draw_op(pkt_buf: &[u8], op_idx: usize) -> String {
    let Ok(p) = parse_pvr2(pkt_buf) else {
        return format!("op[{op_idx}] (parse failed)");
    };
    if op_idx >= p.draw_op_count as usize {
        return format!("op[{op_idx}] (out of range {})", p.draw_op_count);
    }
    let b = op_idx * 9;
    let pass = p.draw_ops[b];
    let first = p.draw_ops[b + 1];
    let count = p.draw_ops[b + 2];
    let tex = p.draw_ops[b + 3];
    let flags = p.draw_ops[b + 4];
    let clip = p.draw_ops[b + 5];
    let oit = p.draw_ops[b + 6];
    let state = p.draw_ops[b + 7];
    let pass_name = match pass {
        0 => "BG",
        1 => "OPAQUE",
        2 => "PT",
        3 => "TRANS",
        4 => "TWO_VOL",
        _ => "?",
    };
    format!(
        "op[{op_idx}] {pass_name} idx={first}+{count} tex={tex} flags=0x{flags:08X}(tex={} off={} flat={} shad={} fog={} clip={} vol1={}) oit=0x{oit:08X}(src={} dst={} sel={}) state=0x{state:02X}(depth={} zw={} cull={} bil={} shadAff={}) clipRect=0x{clip:08X}",
        flags & 1,
        (flags >> 1) & 1,
        (flags >> 12) & 1,
        (flags >> 13) & 3,
        (flags >> 15) & 3,
        (flags >> 17) & 3,
        (flags >> 19) & 1,
        oit & 7,
        (oit >> 3) & 7,
        (oit >> 6) & 3,
        state & 7,
        (state >> 3) & 1,
        (state >> 4) & 3,
        (state >> 6) & 1,
        (state >> 7) & 1,
    )
}

fn interior_bad_pct(s: &MemDiffStats) -> f64 {
    if s.total_pixels == 0 {
        0.0
    } else {
        (s.interior_bad_rgb as f64) * 100.0 / (s.total_pixels as f64)
    }
}

type WorstSnap = (u64, f64, u32, u32, Vec<u8>, Vec<u8>);

#[derive(Default)]
struct BackendEval {
    frames_compared: usize,
    psnr_sum: f64,
    min_psnr: f64,
    worst_frame: u64,
    worst_mae: f64,
    worst_bad_pct: f64,
    worst_interior: MemDiffStats,
    worst_snap: Option<WorstSnap>,
}

impl BackendEval {
    fn new() -> Self {
        Self { min_psnr: f64::INFINITY, ..Self::default() }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        tag: &str,
        disc_path: &Path,
        name: &str,
        frame: u64,
        has_3d: bool,
        draws: u32,
        modvols: u32,
        autosort: bool,
        uploads: usize,
        ref_w: u32,
        ref_h: u32,
        ref_rgba: &[u8],
        cand_w: u32,
        cand_h: u32,
        cand_rgba: Vec<u8>,
        cfg: &Config,
    ) {
        if is_nearly_black(ref_rgba) && is_nearly_black(&cand_rgba) {
            return;
        }
        let cand_aligned = if cand_w != ref_w || cand_h != ref_h {
            resize_rgba(&cand_rgba, cand_w, cand_h, ref_w, ref_h)
        } else {
            cand_rgba
        };
        let m = compare_rgba(ref_rgba, &cand_aligned);
        let interior =
            compare_rgba_interior_3x3(ref_rgba, &cand_aligned, ref_w, ref_h, cfg.rgb_tol);
        if cfg.save_all {
            let _ = std::fs::create_dir_all(&cfg.out_dir);
            let out_png = cfg.out_dir.join(format!(
                "{}_{tag}_f{frame:04}_{:.1}dB_int{}.png",
                sanitize_filename(disc_path),
                m.psnr_db,
                interior.interior_bad_rgb,
            ));
            let _ = write_triptych_png(&out_png, ref_w, ref_h, ref_rgba, &cand_aligned);
        }
        self.frames_compared += 1;
        self.psnr_sum += m.psnr_db;
        let worse_interior = interior.interior_bad_rgb > self.worst_interior.interior_bad_rgb
            || (interior.interior_bad_rgb == self.worst_interior.interior_bad_rgb
                && m.psnr_db < self.min_psnr);
        if m.psnr_db < self.min_psnr {
            self.min_psnr = m.psnr_db;
        }
        if worse_interior || self.worst_snap.is_none() {
            self.worst_frame = frame;
            self.worst_mae = m.mae;
            self.worst_bad_pct = m.bad_pixel_pct;
            self.worst_interior = interior;
            self.worst_snap =
                Some((frame, m.psnr_db, ref_w, ref_h, ref_rgba.to_vec(), cand_aligned));
        }
        if !cfg.quiet {
            println!(
                "  [{name}][{tag}] f={frame:4} {} psnr={:5.2}dB int_bad={:6} ({:5.2}%) maxE={:3} draws={:3} mod={:2} auto={} ups={}",
                if has_3d { "3D" } else { "2D" },
                m.psnr_db,
                interior.interior_bad_rgb,
                interior_bad_pct(&interior),
                interior.max_rgb_err,
                draws,
                modvols,
                u8::from(autosort),
                uploads,
            );
        }
    }

    fn flush_worst_png(&self, tag: &str, disc_path: &Path, cfg: &Config) {
        if let Some((wf, wpsnr, w, h, ref_r, cand_r)) = &self.worst_snap
            && (self.worst_interior.interior_bad_rgb >= cfg.bisect_min_px
                || *wpsnr < cfg.psnr_threshold)
        {
            let _ = std::fs::create_dir_all(&cfg.out_dir);
            let out_png = cfg.out_dir.join(format!(
                "{}_{tag}_f{wf}_{:.1}dB_int{}.png",
                sanitize_filename(disc_path),
                wpsnr,
                self.worst_interior.interior_bad_rgb,
            ));
            if let Err(e) = write_triptych_png(&out_png, *w, *h, ref_r, cand_r) {
                eprintln!("failed to write diff png: {e}");
            } else if !cfg.quiet {
                println!("  -> wrote diff triptych: {}", out_png.display());
            }
        }
    }
}

struct ReplayOutcome {
    wg_report: Option<GameReport>,
    gl_report: Option<GameReport>,
    wg_int_bad: u32,
    gl_int_bad: u32,
    wg_vs_gl_bad: u32,
}

fn replay_capture(
    cap: &DiscCapture,
    cfg: &Config,
    wgpu_runner: &mut Option<WgpuPvr2Runner>,
    #[cfg(target_os = "linux")] gl2_runner: &mut Option<Gl2Pvr2Runner>,
) -> ReplayOutcome {
    if let Some(ref err) = cap.err {
        let mk_err = || GameReport {
            name: cap.name.clone(),
            ok: false,
            note: err.clone(),
            frames_compared: 0,
            min_psnr: 0.0,
            avg_psnr: 0.0,
            worst_frame: 0,
            worst_mae: 0.0,
            worst_bad_pct: 0.0,
            extra: String::new(),
        };
        return ReplayOutcome {
            wg_report: cfg.backend.uses_webgpu().then(mk_err),
            gl_report: cfg.backend.uses_webgl2().then(mk_err),
            wg_int_bad: 0,
            gl_int_bad: 0,
            wg_vs_gl_bad: 0,
        };
    }

    let mut wg_eval = BackendEval::new();
    let mut gl_eval = BackendEval::new();
    let mut wg_vs_gl_worst = 0u32;
    let mut bisect_note = String::new();

    for step in &cap.steps {
        let parsed = match parse_pvr2(&step.pkt_buf) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if let Some(ref pdir) = cfg.dump_pkt
            && step.ref_frame.is_some()
        {
            let _ = std::fs::create_dir_all(pdir);
            let ppath =
                pdir.join(format!("{}_f{:04}.pvr2", sanitize_filename(&cap.disc_path), step.frame));
            let _ = std::fs::write(&ppath, &step.pkt_buf);
        }

        let wg_out = if let Some(runner) = wgpu_runner.as_mut() {
            match runner.render(&step.pkt_buf) {
                Ok(out) => Some(out),
                Err(e) => {
                    eprintln!("[{}][WebGPU] f={} render error: {e}", cap.name, step.frame);
                    None
                }
            }
        } else {
            None
        };

        #[cfg(target_os = "linux")]
        let gl_out = if let Some(runner) = gl2_runner.as_mut() {
            match runner.render(&step.pkt_buf) {
                Ok(out) => Some(out),
                Err(e) => {
                    eprintln!("[{}][WebGL2] f={} render error: {e}", cap.name, step.frame);
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let gl_out: Option<(u32, u32, Vec<u8>)> = None;

        let Some((rw, rh, ref ref_rgba)) = step.ref_frame else {
            continue;
        };

        if let (Some((ww, wh, wr)), Some((gw, gh, gr))) = (&wg_out, &gl_out)
            && *ww == *gw
            && *wh == *gh
            && !(is_nearly_black(wr) && is_nearly_black(gr))
        {
            let diff = compare_rgba_interior_3x3(wr, gr, *ww, *wh, cfg.rgb_tol);
            if diff.interior_bad_rgb > wg_vs_gl_worst {
                wg_vs_gl_worst = diff.interior_bad_rgb;
            }
            if cfg.bisect
                && bisect_note.is_empty()
                && diff.interior_bad_rgb >= cfg.bisect_min_px
                && parsed.draw_op_count > 0
            {
                #[cfg(target_os = "linux")]
                if let (Some(wr_r), Some(gr_r)) = (wgpu_runner.as_mut(), gl2_runner.as_mut()) {
                    let pkt = &step.pkt_buf;
                    let tol = cfg.rgb_tol;
                    if let Ok(Some(res)) = bisect_first_divergence(
                        parsed.draw_op_count as usize,
                        cfg.bisect_min_px,
                        |prefix| -> Result<u32, String> {
                            let (w1, h1, img1) = wr_r.render_prefix(pkt, Some(prefix))?;
                            let (w2, h2, img2) = gr_r.render_prefix(pkt, Some(prefix))?;
                            if w1 != w2 || h1 != h2 {
                                return Ok(w1 * h1);
                            }
                            Ok(compare_rgba_interior_3x3(&img1, &img2, w1, h1, tol)
                                .interior_bad_rgb)
                        },
                    ) {
                        bisect_note = format!(
                            "f={} bisect {} (bad {}->{} / {})",
                            step.frame,
                            describe_draw_op(pkt, res.draw_idx),
                            res.bad_before,
                            res.bad_after,
                            res.full_frame_bad
                        );
                        println!("  [{}] BISECT WG-vs-GL2: {bisect_note}", cap.name);
                    }
                }
            }
        }

        if let Some((cw, ch, cand)) = wg_out {
            wg_eval.record(
                "wgpu",
                &cap.disc_path,
                &cap.name,
                step.frame,
                parsed.has_3d,
                parsed.draw_op_count,
                parsed.mod_op_count,
                parsed.autosort,
                parsed.tex_uploads.len(),
                rw,
                rh,
                ref_rgba,
                cw,
                ch,
                cand,
                cfg,
            );
        }
        if let Some((cw, ch, cand)) = gl_out {
            gl_eval.record(
                "gl2",
                &cap.disc_path,
                &cap.name,
                step.frame,
                parsed.has_3d,
                parsed.draw_op_count,
                parsed.mod_op_count,
                parsed.autosort,
                parsed.tex_uploads.len(),
                rw,
                rh,
                ref_rgba,
                cw,
                ch,
                cand,
                cfg,
            );
        }
    }

    wg_eval.flush_worst_png("wgpu", &cap.disc_path, cfg);
    gl_eval.flush_worst_png("gl2", &cap.disc_path, cfg);

    let make_report = |ev: &BackendEval, tag: &str| GameReport {
        name: format!("{} [{tag}]", cap.name),
        ok: true,
        note: if ev.frames_compared == 0 {
            "all black/no 3D".into()
        } else if ev.worst_interior.interior_bad_rgb == 0 {
            "exact-interior".into()
        } else {
            format!(
                "int={} ({:.2}%) maxE={}{}",
                ev.worst_interior.interior_bad_rgb,
                interior_bad_pct(&ev.worst_interior),
                ev.worst_interior.max_rgb_err,
                ev.worst_interior
                    .first_bad_xy
                    .map_or(String::new(), |(x, y)| format!(" @({x},{y})"))
            )
        },
        frames_compared: ev.frames_compared,
        min_psnr: if ev.frames_compared > 0 { ev.min_psnr } else { 0.0 },
        avg_psnr: if ev.frames_compared > 0 {
            ev.psnr_sum / ev.frames_compared as f64
        } else {
            0.0
        },
        worst_frame: ev.worst_frame,
        worst_mae: ev.worst_mae,
        worst_bad_pct: ev.worst_bad_pct,
        extra: format!(
            "3D={} d={} m={} oit={}/{} {:.1}ms/f",
            cap.frames_3d,
            cap.max_draws,
            cap.max_modvols,
            cap.oit_frames,
            cap.presort_frames,
            cap.ms_per_frame
        ),
    };

    ReplayOutcome {
        wg_report: cfg.backend.uses_webgpu().then(|| make_report(&wg_eval, "WGPU")),
        gl_report: cfg.backend.uses_webgl2().then(|| make_report(&gl_eval, "GL2")),
        wg_int_bad: wg_eval.worst_interior.interior_bad_rgb,
        gl_int_bad: gl_eval.worst_interior.interior_bad_rgb,
        wg_vs_gl_bad: wg_vs_gl_worst,
    }
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(CliAction::Run(c)) => *c,
        Ok(CliAction::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Version) => {
            println!("dcemu-wasm-compare {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let mut discs = discover_roms(&cfg.inputs, DC_EXTS, cfg.dedupe_region);
    if cfg.offset > 0 {
        discs = discs.into_iter().skip(cfg.offset).collect();
    }
    if cfg.stride > 1 {
        discs = discs.into_iter().step_by(cfg.stride).collect();
    }
    if let Some(lim) = cfg.limit {
        discs.truncate(lim);
    }
    if discs.is_empty() {
        eprintln!("dcemu-wasm-compare: no Dreamcast discs found in {:?}", cfg.inputs);
        return ExitCode::FAILURE;
    }

    if cfg.bench_only {
        for disc in &discs {
            let render_cfg = PvrRenderConfig::default();
            let power_on = PowerOn {
                gpu: GpuMode::Software,
                cpu: if cfg.interpreter { CpuMode::Interpreter } else { CpuMode::Automatic },
                render: render_cfg,
                ..PowerOn::default()
            };
            let mut machine = Machine::new(power_on, Box::new(PacketPvrBackend::new(render_cfg)));
            if let Err(e) = machine.load_disc_opened(disc) {
                eprintln!("load failed: {e}");
                return ExitCode::FAILURE;
            }
            if let Some(ref st_path) = cfg.state_path {
                let bytes = match std::fs::read(st_path) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("read state failed: {e}");
                        return ExitCode::FAILURE;
                    }
                };
                if let Err(e) = machine.load_state(&bytes) {
                    eprintln!("load_state failed: {e}");
                    return ExitCode::FAILURE;
                }
            }
            let mut pkt_buf = Vec::new();
            let mut audio_buf = Vec::new();
            let t0 = Instant::now();
            for f in 1..=cfg.frames {
                let mut buttons = 0u16;
                if cfg.press_start && f >= 200 {
                    let phase = (f - 200) % 120;
                    if phase < 6 {
                        buttons = controller_buttons::START;
                    } else if (60..66).contains(&phase) {
                        buttons = controller_buttons::A;
                    }
                }
                machine.set_controller(
                    MaplePort::A,
                    ControllerInput { buttons, ..Default::default() },
                );
                machine.run_frame();
                audio_buf.clear();
                machine.drain_audio(&mut audio_buf);
                if let Some(pkt) =
                    machine.pvr.backend.as_any_mut().downcast_mut::<PacketPvrBackend>()
                {
                    let _ = pkt.write_gpu_packet(&machine.pvr.vram, &mut pkt_buf);
                }
            }
            let dt = t0.elapsed().as_secs_f64();
            println!(
                "BENCH {} ({}f): {:.2} ms/f ({:.1} fps)",
                disc.display(),
                cfg.frames,
                dt * 1000.0 / cfg.frames as f64,
                cfg.frames as f64 / dt,
            );
        }
        return ExitCode::SUCCESS;
    }

    let mut wgpu_runner = if cfg.backend.uses_webgpu() {
        match WgpuPvr2Runner::new(&cfg.mjs_path, cfg.gpu.as_deref(), cfg.force_d24) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("init wgpu runner failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    #[cfg(target_os = "linux")]
    let mut gl2_runner = if cfg.backend.uses_webgl2() {
        match Gl2Pvr2Runner::new(&cfg.mjs_path) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("init webgl2 (EGL/GLES3) runner failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    if cfg.backend.uses_webgl2() {
        eprintln!("--backend webgl2/both requires Linux headless EGL/GLES3");
        return ExitCode::FAILURE;
    }

    let threads = if cfg.threads > 0 {
        cfg.threads
    } else if discs.len() > 1 {
        4.min(discs.len())
    } else {
        1
    };

    eprintln!(
        "dcemu-wasm-compare: sweeping {} disc(s) ({}f, sample every {}f from f={}, tol={}, threads={})",
        discs.len(),
        cfg.frames,
        cfg.sample_every,
        cfg.sample_from,
        cfg.rgb_tol,
        threads,
    );

    let t_sweep = Instant::now();
    let mut wg_reports = Vec::new();
    let mut gl_reports = Vec::new();
    let mut wg_clean = 0usize;
    let mut wg_div = 0usize;
    let mut gl_clean = 0usize;
    let mut gl_div = 0usize;
    let mut wg_vs_gl_div = 0usize;

    let total = discs.len();
    let next_idx = AtomicUsize::new(0);
    let (tx, rx) = mpsc::sync_channel::<DiscCapture>(threads.max(2));

    std::thread::scope(|s| {
        for _ in 0..threads {
            let tx = tx.clone();
            let discs = &discs;
            let cfg = &cfg;
            let next_idx = &next_idx;
            s.spawn(move || {
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= discs.len() {
                        break;
                    }
                    let cap = harvest_disc(&discs[i], cfg);
                    if tx.send(cap).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        for (done, cap) in rx.into_iter().enumerate() {
            if !cfg.quiet {
                println!("=== [{}/{}] {} ===", done + 1, total, cap.name);
            }
            let out = replay_capture(
                &cap,
                &cfg,
                &mut wgpu_runner,
                #[cfg(target_os = "linux")]
                &mut gl2_runner,
            );
            if let Some(r) = out.wg_report {
                if r.frames_compared > 0 {
                    if out.wg_int_bad < cfg.bisect_min_px {
                        wg_clean += 1;
                    } else {
                        wg_div += 1;
                    }
                }
                if cfg.quiet {
                    println!(
                        "  [{:3}/{:3}] WGPU {:40} min={:5.1}dB {} ({})",
                        done + 1,
                        total,
                        cap.name.chars().take(40).collect::<String>(),
                        r.min_psnr,
                        r.note,
                        r.extra
                    );
                }
                wg_reports.push(r);
            }
            if let Some(r) = out.gl_report {
                if r.frames_compared > 0 {
                    if out.gl_int_bad < cfg.bisect_min_px {
                        gl_clean += 1;
                    } else {
                        gl_div += 1;
                    }
                }
                if cfg.quiet {
                    println!(
                        "  [{:3}/{:3}] GL2  {:40} min={:5.1}dB {} ({})",
                        done + 1,
                        total,
                        cap.name.chars().take(40).collect::<String>(),
                        r.min_psnr,
                        r.note,
                        r.extra
                    );
                }
                gl_reports.push(r);
            }
            if out.wg_vs_gl_bad >= cfg.bisect_min_px {
                wg_vs_gl_div += 1;
            }
        }
    });

    if !wg_reports.is_empty() {
        println!("\n=== WebGPU (WGSL) vs Desktop Reference ===");
        print_ranked_summary(&mut wg_reports, "3D/Perf");
        println!(
            "WebGPU interior summary (<{} bad px @ tol={}): clean={wg_clean} divergent={wg_div}",
            cfg.bisect_min_px, cfg.rgb_tol
        );
    }
    if !gl_reports.is_empty() {
        println!("\n=== WebGL2 (GLSL ES 3.00) vs Desktop Reference ===");
        print_ranked_summary(&mut gl_reports, "3D/Perf");
        println!(
            "WebGL2 interior summary (<{} bad px @ tol={}): clean={gl_clean} divergent={gl_div}",
            cfg.bisect_min_px, cfg.rgb_tol
        );
    }
    if cfg.backend == BackendMode::Both {
        println!(
            "WebGPU vs WebGL2 interior divergences (>={} bad px): {wg_vs_gl_div}",
            cfg.bisect_min_px
        );
    }
    println!("Total sweep time: {:.1}s", t_sweep.elapsed().as_secs_f64());
    ExitCode::SUCCESS
}
