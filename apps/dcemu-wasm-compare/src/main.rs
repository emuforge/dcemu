//! Headless programmatic WASM-path visual & performance compare lab for `dcemu`.
//!
//! Runs Dreamcast `.chd` / `.gdi` / `.cdi` titles with a shadow `TeePvrBackend`
//! that drives BOTH desktop `VulkanPvrBackend` (reference) and `PacketPvrBackend`
//! -> `"PVR2"` -> literal WGSL shaders from `apps/dcemu-wasm/dcemu-gpu.mjs` on
//! native `wgpu` (candidate), computing per-frame PSNR / MAE / divergent pixel
//! ratios and writing 3-panel visual diff triptych PNGs.
#![forbid(unsafe_code)]

mod wgpu_pvr2;

use std::any::Any;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use dc_bus::config::{CpuMode, GpuMode, PowerOn, PvrRenderConfig};
use dc_bus::extras::ExtraHooks;
use dc_bus::traits::{ControllerInput, MaplePort, PvrBackend, PvrFrame, controller_buttons};
use dc_core::Machine;
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_packet::PacketPvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
use forge_wasm_compare::{
    GameReport, compare_rgba, is_nearly_black, print_ranked_summary, resize_rgba,
    sanitize_filename, write_triptych_png,
};

use crate::wgpu_pvr2::{WgpuPvr2Runner, parse_pvr2};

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
    mjs_path: PathBuf,
    discs: Vec<PathBuf>,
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
    script: Vec<(u64, u16)>,
    psnr_threshold: f64,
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
    Run(Config),
    Help,
    Version,
}

const USAGE: &str = "\
usage: dcemu-wasm-compare [OPTIONS] <disc.chd ...>

options:
  --frames N           frames to run per disc (default: 600)
  --sample-every N     compare every Nth frame (default: 30)
  --sample-from N      first frame to compare (default: 1)
  --scale 1..8         internal render scale (default: 1)
  --gpu NAME           select wgpu adapter substring
  --mjs PATH           path to dcemu-gpu.mjs (default: apps/dcemu-wasm/dcemu-gpu.mjs)
  --out DIR            output directory for diff PNGs (default: target/wasm-compare)
  --script SPEC        button tap script (FRAME:BTN,...)
  --software-ref       compare against software PVR2 instead of Vulkan
  --interpreter        run SH-4 interpreter instead of JIT
  --bench-only         skip GPU compare and benchmark core + packet encoding
  --save-all           save diff PNGs for every sampled frame
  --no-start           disable periodic Start/A auto-press
  --force-d24          emulate depth24plus-stencil8 fallback
  --dump-pkt DIR       dump raw PVR2 packets into DIR
  --threshold DB       PSNR threshold for diff PNGs (default: 38.0)
  -h, --help           show this help message
  -V, --version        show version";

fn parse_args() -> Result<CliAction, String> {
    let mut cfg = Config {
        gpu: None,
        mjs_path: PathBuf::from("apps/dcemu-wasm/dcemu-gpu.mjs"),
        discs: Vec::new(),
        out_dir: PathBuf::from("target/wasm-compare"),
        frames: 600,
        sample_every: 30,
        sample_from: 1,
        scale: 1,
        software_ref: false,
        interpreter: false,
        bench_only: false,
        press_start: true,
        save_all: false,
        force_d24: false,
        dump_pkt: None,
        script: Vec::new(),
        psnr_threshold: 38.0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--gpu" => cfg.gpu = Some(args.next().ok_or("--gpu needs value")?),
            "--mjs" => cfg.mjs_path = PathBuf::from(args.next().ok_or("--mjs needs path")?),
            "--out" => cfg.out_dir = PathBuf::from(args.next().ok_or("--out needs dir")?),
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
                    .parse()
                    .map_err(|_| "bad --sample-every")?;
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
            "--threshold" => {
                cfg.psnr_threshold = args
                    .next()
                    .ok_or("--threshold needs float")?
                    .parse()
                    .map_err(|_| "bad --threshold")?;
            }
            s if s.starts_with('-') => return Err(format!("unknown flag {s}")),
            path => cfg.discs.push(PathBuf::from(path)),
        }
    }
    if cfg.discs.is_empty() {
        return Err(USAGE.into());
    }
    Ok(CliAction::Run(cfg))
}

fn compare_disc(disc_path: &Path, cfg: &Config, runner: &mut WgpuPvr2Runner) -> GameReport {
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
        return GameReport {
            name,
            ok: false,
            note: format!("load failed: {e}"),
            frames_compared: 0,
            min_psnr: 0.0,
            avg_psnr: 0.0,
            worst_frame: 0,
            worst_mae: 0.0,
            worst_bad_pct: 0.0,
            extra: String::new(),
        };
    }

    let mut ref_frame = PvrFrame::default();
    let mut pkt_buf = Vec::new();
    let mut frames_compared = 0usize;
    let mut psnr_sum = 0.0;
    let mut min_psnr = f64::INFINITY;
    let mut worst_frame = 0u64;
    let mut worst_mae = 0.0;
    let mut worst_bad_pct = 0.0;
    type WorstSnap = (u64, f64, u32, u32, Vec<u8>, Vec<u8>);
    let mut worst_snap: Option<WorstSnap> = None;
    let mut frames_3d = 0u64;
    let mut max_draws = 0u32;
    let mut max_modvols = 0u32;
    let mut total_uploads = 0usize;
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
                // Press Start early to dismiss title screens, then A to advance menus into gameplay.
                buttons = if f < 700 { controller_buttons::START } else { controller_buttons::A };
            }
        }
        machine.set_controller(MaplePort::A, ControllerInput { buttons, ..Default::default() });
        machine.run_frame();

        // Always drain packet every frame (just like the browser) so incremental texture
        // uploads stay in lockstep across every single frame!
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
                return GameReport {
                    name,
                    ok: false,
                    note: format!("frame {f} parse error: {e}"),
                    frames_compared,
                    min_psnr: if frames_compared > 0 { min_psnr } else { 0.0 },
                    avg_psnr: if frames_compared > 0 {
                        psnr_sum / frames_compared as f64
                    } else {
                        0.0
                    },
                    worst_frame,
                    worst_mae,
                    worst_bad_pct,
                    extra: String::new(),
                };
            }
        };
        total_uploads += parsed.tex_uploads.len();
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

        // Upload textures on every frame via runner.render when either uploading textures or sampling.
        let do_sample = f >= cfg.sample_from && ((f % cfg.sample_every == 0) || f == cfg.frames);
        if !do_sample && parsed.tex_uploads.is_empty() && !parsed.reset_tex_cache {
            continue;
        }
        let (cw, ch, cand_rgba) = match runner.render(&pkt_buf) {
            Ok(r) => r,
            Err(e) => {
                return GameReport {
                    name,
                    ok: false,
                    note: format!("frame {f} wgpu render error: {e}"),
                    frames_compared,
                    min_psnr: 0.0,
                    avg_psnr: 0.0,
                    worst_frame: f,
                    worst_mae: 0.0,
                    worst_bad_pct: 0.0,
                    extra: String::new(),
                };
            }
        };
        if !do_sample {
            continue;
        }

        machine.pvr.backend.read_display_rgba(&machine.pvr.vram, &mut ref_frame);
        if ref_frame.width == 0 || ref_frame.height == 0 {
            continue;
        }
        if is_nearly_black(&ref_frame.rgba) && is_nearly_black(&cand_rgba) {
            continue;
        }
        let cand_aligned = if cw != ref_frame.width || ch != ref_frame.height {
            resize_rgba(&cand_rgba, cw, ch, ref_frame.width, ref_frame.height)
        } else {
            cand_rgba
        };
        let m = compare_rgba(&ref_frame.rgba, &cand_aligned);
        if cfg.save_all {
            let _ = std::fs::create_dir_all(&cfg.out_dir);
            let out_png = cfg.out_dir.join(format!(
                "{}_f{f:04}_{:.1}dB.png",
                sanitize_filename(disc_path),
                m.psnr_db
            ));
            let _ = write_triptych_png(
                &out_png,
                ref_frame.width,
                ref_frame.height,
                &ref_frame.rgba,
                &cand_aligned,
            );
        }
        if let Some(ref pdir) = cfg.dump_pkt {
            let _ = std::fs::create_dir_all(pdir);
            let ppath = pdir.join(format!("{}_f{f:04}.pvr2", sanitize_filename(disc_path)));
            let _ = std::fs::write(&ppath, &pkt_buf);
        }
        if m.psnr_db < 60.0 {
            let mut sel_ops = 0u32;
            let mut trans_ops = 0u32;
            let mut trans_zwrite = 0u32;
            let mut trans_depth_modes = [0u32; 8];
            let mut flat_ops = 0u32;
            for i in 0..parsed.draw_op_count as usize {
                let b = i * 9;
                let pass = parsed.draw_ops[b];
                let flags = parsed.draw_ops[b + 4];
                let oit_meta = parsed.draw_ops[b + 6];
                let state = parsed.draw_ops[b + 7];
                if (flags & (1 << 12)) != 0 {
                    flat_ops += 1;
                }
                if pass == 3 {
                    trans_ops += 1;
                    if (oit_meta & 0xC0) != 0 {
                        sel_ops += 1;
                    }
                    if ((state >> 3) & 1) != 0 {
                        trans_zwrite += 1;
                    }
                    trans_depth_modes[(state & 7) as usize] += 1;
                }
            }
            let mut shown = 0;
            let mut first_diffs = String::new();
            for y in 0..ref_frame.height {
                for x in 0..ref_frame.width {
                    let o = ((y * ref_frame.width + x) * 4) as usize;
                    let dr = (i32::from(ref_frame.rgba[o]) - i32::from(cand_aligned[o])).abs();
                    let dg =
                        (i32::from(ref_frame.rgba[o + 1]) - i32::from(cand_aligned[o + 1])).abs();
                    let db =
                        (i32::from(ref_frame.rgba[o + 2]) - i32::from(cand_aligned[o + 2])).abs();
                    if dr.max(dg).max(db) > 12 {
                        if shown < 4 {
                            first_diffs.push_str(&format!(
                                " ({x},{y}) ref=[{},{},{}] cand=[{},{},{}]",
                                ref_frame.rgba[o],
                                ref_frame.rgba[o + 1],
                                ref_frame.rgba[o + 2],
                                cand_aligned[o],
                                cand_aligned[o + 1],
                                cand_aligned[o + 2],
                            ));
                        }
                        shown += 1;
                    }
                }
            }
            println!(
                "    diag f={f}: simple_shadow={} flat={flat_ops} trans={trans_ops} trans_zwrite={trans_zwrite} sel={sel_ops} tdepth={trans_depth_modes:?} diffs={shown}{first_diffs}",
                parsed.simple_shadow
            );
        }
        frames_compared += 1;
        psnr_sum += m.psnr_db;
        if m.psnr_db < min_psnr {
            min_psnr = m.psnr_db;
            worst_frame = f;
            worst_mae = m.mae;
            worst_bad_pct = m.bad_pixel_pct;
            worst_snap = Some((
                f,
                m.psnr_db,
                ref_frame.width,
                ref_frame.height,
                ref_frame.rgba.clone(),
                cand_aligned,
            ));
        }
        println!(
            "  [{name}] f={f:4} {} psnr={:5.2}dB mae={:4.2} bad={:5.2}% draws={:3} mod={:2} auto={} ups={}",
            if parsed.has_3d { "3D" } else { "2D" },
            m.psnr_db,
            m.mae,
            m.bad_pixel_pct,
            parsed.draw_op_count,
            parsed.mod_op_count,
            u8::from(parsed.autosort),
            parsed.tex_uploads.len(),
        );
    }

    let elapsed = t_start.elapsed().as_secs_f64();
    let ms_per_frame = (elapsed * 1000.0) / (cfg.frames as f64);

    if let Some((wf, wpsnr, w, h, ref_r, cand_r)) = worst_snap
        && wpsnr < cfg.psnr_threshold
    {
        let _ = std::fs::create_dir_all(&cfg.out_dir);
        let out_png =
            cfg.out_dir.join(format!("{}_f{wf}_{:.1}dB.png", sanitize_filename(disc_path), wpsnr));
        if let Err(e) = write_triptych_png(&out_png, w, h, &ref_r, &cand_r) {
            eprintln!("failed to write diff png: {e}");
        } else {
            println!("  -> wrote diff triptych: {}", out_png.display());
        }
    }

    GameReport {
        name,
        ok: true,
        note: if frames_compared == 0 { "all black/no 3D".into() } else { "ok".into() },
        frames_compared,
        min_psnr: if frames_compared > 0 { min_psnr } else { 0.0 },
        avg_psnr: if frames_compared > 0 { psnr_sum / frames_compared as f64 } else { 0.0 },
        worst_frame,
        worst_mae,
        worst_bad_pct,
        extra: format!(
            "3D={frames_3d} draws={max_draws} mod={max_modvols} oit={oit_frames}/pre={presort_frames} ups={total_uploads} {:.2}ms/f",
            ms_per_frame
        ),
    }
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(CliAction::Run(c)) => c,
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
    if cfg.bench_only {
        for disc in &cfg.discs {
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
    let mut runner = match WgpuPvr2Runner::new(&cfg.mjs_path, cfg.gpu.as_deref(), cfg.force_d24) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("init wgpu runner failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut reports = Vec::with_capacity(cfg.discs.len());
    for disc in &cfg.discs {
        println!("=== Comparing {} ===", disc.display());
        reports.push(compare_disc(disc, &cfg, &mut runner));
    }
    print_ranked_summary(&mut reports, "3D/Perf");
    ExitCode::SUCCESS
}
