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

#[cfg(feature = "firmware")]
mod compare;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dc_bus::IrqController;
use dc_bus::config::{CpuMode, GpuMode, PowerOn};
use dc_bus::traits::{
    ControllerInput, DiscFormat, MaplePort, PvrBackend, PvrFrame, controller_buttons,
};
use dc_core::Machine;
use dc_core::identify::identify_path;
use dc_hdpacks::HdPacks;
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
use dc_texupscale::{TexUpscaleMode, TexUpscaler};
use dc_vmu_overlay::{VmuOverlay, VmuOverlayMode};
use dc_widescreen::{Widescreen, WidescreenMode};

const USAGE: &str = "\
usage:
  dcemu-dev info GAME
  dcemu-dev run GAME [--frames N] [--cpu auto|jit|interp] [--gpu auto|vk|sw]
                     [--scale 1|2|3|4|6|8] [--fxaa] [--af 1|2|4|8|16]
                     [--widescreen off|16:9|21:9]
                     [--vmu-overlay off|top-right|bottom-right|top-left|bottom-left]
                     [--texupscale off|2x|4x]
                     [--hdpacks DIR] [--dump-textures DIR]
                     [--tap BTN:FRAME[,BTN:FRAME...]]
                     [--screenshot-at F[,F...]] [--screenshot-dir DIR]
                     [--dump-wav PATH] [--trace-audio]
                     [--trace-syscalls] [--trace-pvr]
                     [--load-state PATH] [--save-state PATH]
  dcemu-dev reload GAME [--frames N] [--cpu auto|jit|interp] [--gpu auto|vk|sw]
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
        #[cfg(feature = "firmware")]
        "compare" => cmd_compare(&args[1..]),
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
    cpu: CpuMode,
    gpu: GpuMode,
    cable: dc_bus::config::CableType,
    scale: u8,
    fxaa: bool,
    anisotropy: u8,
    widescreen: WidescreenMode,
    vmu_overlay: VmuOverlayMode,
    texupscale: TexUpscaleMode,
    hdpacks_dir: Option<PathBuf>,
    dump_textures_dir: Option<PathBuf>,
    screenshot_at: Vec<u64>,
    screenshot_dir: Option<PathBuf>,
    dump_wav: Option<PathBuf>,
    trace_audio: bool,
    taps: Vec<(u16, u64)>,
    trace_syscalls: bool,
    trace_pvr: bool,
    #[cfg(feature = "firmware")]
    firmware_path: Option<PathBuf>,
    load_state: Option<PathBuf>,
    save_state: Option<PathBuf>,
}

fn parse_run_opts(rest: &[String], default_frames: u64) -> Result<RunOpts, String> {
    let mut opts = RunOpts {
        frames: default_frames,
        cpu: CpuMode::Automatic,
        gpu: GpuMode::Automatic,
        cable: dc_bus::config::CableType::Auto,
        scale: 1,
        fxaa: false,
        anisotropy: 1,
        widescreen: WidescreenMode::Off,
        vmu_overlay: VmuOverlayMode::Off,
        texupscale: TexUpscaleMode::Off,
        hdpacks_dir: None,
        dump_textures_dir: None,
        screenshot_at: Vec::new(),
        screenshot_dir: None,
        dump_wav: None,
        trace_audio: false,
        taps: Vec::new(),
        trace_syscalls: false,
        trace_pvr: false,
        #[cfg(feature = "firmware")]
        firmware_path: None,
        load_state: None,
        save_state: None,
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--frames" => {
                let val = rest.get(i + 1).ok_or("--frames requires a value")?;
                opts.frames = val.parse().map_err(|_| format!("invalid --frames '{val}'"))?;
                i += 2;
            }
            "--cpu" => {
                let val = rest.get(i + 1).ok_or("--cpu requires a value")?;
                opts.cpu = match val.as_str() {
                    "auto" => CpuMode::Automatic,
                    "jit" => CpuMode::Jit,
                    "interp" | "interpreter" => CpuMode::Interpreter,
                    _ => return Err(format!("invalid --cpu '{val}' (expected auto|jit|interp)")),
                };
                i += 2;
            }
            "--gpu" => {
                let val = rest.get(i + 1).ok_or("--gpu requires a value")?;
                opts.gpu = match val.as_str() {
                    "auto" => GpuMode::Automatic,
                    "vk" | "vulkan" => GpuMode::Vulkan,
                    "sw" | "software" => GpuMode::Software,
                    _ => return Err(format!("invalid --gpu '{val}' (expected auto|vk|sw)")),
                };
                i += 2;
            }
            "--cable" => {
                let val = rest.get(i + 1).ok_or("--cable requires a value")?;
                opts.cable = match val.to_ascii_lowercase().as_str() {
                    "auto" => dc_bus::config::CableType::Auto,
                    "vga" => dc_bus::config::CableType::Vga,
                    "rgb" => dc_bus::config::CableType::Rgb,
                    "composite" | "av" => dc_bus::config::CableType::Composite,
                    _ => {
                        return Err(format!(
                            "invalid --cable '{val}' (expected auto|vga|rgb|composite)"
                        ));
                    }
                };
                i += 2;
            }
            "--scale" => {
                let val = rest.get(i + 1).ok_or("--scale requires a value")?;
                let s: u8 = val.parse().map_err(|_| format!("invalid --scale '{val}'"))?;
                if !matches!(s, 1 | 2 | 3 | 4 | 6 | 8) {
                    return Err(format!("invalid --scale '{val}' (expected 1|2|3|4|6|8)"));
                }
                opts.scale = s;
                i += 2;
            }
            "--fxaa" => {
                opts.fxaa = true;
                i += 1;
            }
            "--af" => {
                let val = rest.get(i + 1).ok_or("--af requires a value")?;
                let a: u8 = val.parse().map_err(|_| format!("invalid --af '{val}'"))?;
                if !matches!(a, 1 | 2 | 4 | 8 | 16) {
                    return Err(format!("invalid --af '{val}' (expected 1|2|4|8|16)"));
                }
                opts.anisotropy = a;
                i += 2;
            }
            "--widescreen" => {
                let val = rest.get(i + 1).ok_or("--widescreen requires a value")?;
                opts.widescreen = match val.as_str() {
                    "off" => WidescreenMode::Off,
                    "16:9" | "16x9" => WidescreenMode::Aspect16x9,
                    "21:9" | "21x9" => WidescreenMode::Aspect21x9,
                    _ => return Err(format!("invalid --widescreen '{val}' (off|16:9|21:9)")),
                };
                i += 2;
            }
            "--vmu-overlay" => {
                let val = rest.get(i + 1).ok_or("--vmu-overlay requires a value")?;
                opts.vmu_overlay = match val.as_str() {
                    "off" => VmuOverlayMode::Off,
                    "top-right" => VmuOverlayMode::TopRight,
                    "bottom-right" => VmuOverlayMode::BottomRight,
                    "top-left" => VmuOverlayMode::TopLeft,
                    "bottom-left" => VmuOverlayMode::BottomLeft,
                    _ => return Err(format!("invalid --vmu-overlay '{val}'")),
                };
                i += 2;
            }
            "--texupscale" => {
                let val = rest.get(i + 1).ok_or("--texupscale requires a value")?;
                opts.texupscale = match val.as_str() {
                    "off" => TexUpscaleMode::Off,
                    "2x" | "epx2x" => TexUpscaleMode::Scale2x,
                    "4x" | "epx4x" => TexUpscaleMode::Scale4x,
                    _ => {
                        return Err(format!("invalid --texupscale '{val}' (off|2x|4x)"));
                    }
                };
                i += 2;
            }
            "--hdpacks" => {
                let val = rest.get(i + 1).ok_or("--hdpacks requires a directory")?;
                opts.hdpacks_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--dump-textures" => {
                let val = rest.get(i + 1).ok_or("--dump-textures requires a directory")?;
                opts.dump_textures_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--tap" => {
                let val = rest.get(i + 1).ok_or("--tap requires BTN:FRAME")?;
                for part in val.split(',') {
                    let (btn_s, frame_s) = part
                        .trim()
                        .split_once(':')
                        .ok_or_else(|| format!("invalid --tap '{part}' (expected BTN:FRAME)"))?;
                    let mask = match btn_s.to_ascii_uppercase().as_str() {
                        "START" => controller_buttons::START,
                        "A" => controller_buttons::A,
                        "B" => controller_buttons::B,
                        "X" => controller_buttons::X,
                        "Y" => controller_buttons::Y,
                        "UP" => controller_buttons::UP,
                        "DOWN" => controller_buttons::DOWN,
                        "LEFT" => controller_buttons::LEFT,
                        "RIGHT" => controller_buttons::RIGHT,
                        _ => return Err(format!("unknown button '{btn_s}' in --tap")),
                    };
                    let f: u64 = frame_s
                        .parse()
                        .map_err(|_| format!("invalid frame '{frame_s}' in --tap"))?;
                    opts.taps.push((mask, f));
                }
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
            "--trace-pvr" => {
                opts.trace_pvr = true;
                i += 1;
            }
            "--dump-wav" => {
                let val = rest.get(i + 1).ok_or("--dump-wav requires a path")?;
                opts.dump_wav = Some(PathBuf::from(val));
                i += 2;
            }
            "--trace-audio" => {
                opts.trace_audio = true;
                i += 1;
            }
            #[cfg(feature = "firmware")]
            "--firmware" => {
                let val = rest.get(i + 1).ok_or("--firmware requires a path")?;
                opts.firmware_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--load-state" => {
                let val = rest.get(i + 1).ok_or("--load-state requires a path")?;
                opts.load_state = Some(PathBuf::from(val));
                i += 2;
            }
            "--save-state" => {
                let val = rest.get(i + 1).ok_or("--save-state requires a path")?;
                opts.save_state = Some(PathBuf::from(val));
                i += 2;
            }
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok(opts)
}

fn open_machine(path: &Path, opts: &RunOpts) -> Result<Machine, String> {
    let id = identify_path(path)?;
    let mut power_on =
        PowerOn { cpu: opts.cpu, gpu: opts.gpu, cable: opts.cable, ..PowerOn::default() };
    power_on.render.render_scale = opts.scale;
    power_on.render.fxaa = opts.fxaa;
    power_on.render.anisotropy = opts.anisotropy;

    let backend: Box<dyn PvrBackend> = match opts.gpu {
        GpuMode::Software => Box::new(SoftwarePvrBackend::new()),
        GpuMode::Vulkan => Box::new(VulkanPvrBackend::try_new(power_on.render)?),
        GpuMode::Automatic => match VulkanPvrBackend::try_new(power_on.render) {
            Ok(vk) => Box::new(vk),
            Err(err) => {
                eprintln!("dcemu-dev: Vulkan unavailable ({err}), using software renderer");
                Box::new(SoftwarePvrBackend::new())
            }
        },
    };

    let mut machine = Machine::new(power_on, backend);
    if opts.widescreen != WidescreenMode::Off {
        machine.extras.widescreen = Some(Box::new(Widescreen::new(opts.widescreen)));
    }
    if opts.vmu_overlay != VmuOverlayMode::Off {
        machine.extras.vmu_overlay = Some(Box::new(VmuOverlay::new(opts.vmu_overlay)));
    }
    if opts.texupscale != TexUpscaleMode::Off {
        machine.extras.tex_upscale = Some(Box::new(TexUpscaler::new(opts.texupscale)));
    }
    if opts.hdpacks_dir.is_some() || opts.dump_textures_dir.is_some() {
        let packs = HdPacks::new(true, opts.hdpacks_dir.clone())
            .with_dump_dir(opts.dump_textures_dir.clone());
        machine.extras.hd_packs = Some(Box::new(packs));
    }

    #[cfg(feature = "firmware")]
    if let Some(fw) = opts.firmware_path.as_deref() {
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
    let mut machine = open_machine(path, &opts)?;
    machine.bios.record_boundary_events = opts.trace_syscalls;

    if let Some(state_path) = opts.load_state.as_deref() {
        let raw = std::fs::read(state_path)
            .map_err(|e| format!("failed to read state {}: {e}", state_path.display()))?;
        let slice = if raw.starts_with(b"DCEM") {
            &raw[..]
        } else if let Some(off) = raw.windows(4).position(|w| w == b"DCEM") {
            &raw[off..]
        } else {
            return Err(format!("no DCEM state payload found in {}", state_path.display()));
        };
        machine.load_state(slice)?;
    }

    if let Some(dir) = opts.screenshot_dir.as_ref() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("frame");
    let mut frame = PvrFrame::default();
    let mut wav_pcm: Vec<i16> = Vec::new();
    let mut frame_pcm: Vec<i16> = Vec::with_capacity(2048);
    let start_t = std::time::Instant::now();

    for f in 1..=opts.frames {
        if !opts.taps.is_empty() {
            let mut buttons = 0u16;
            for &(mask, start_f) in &opts.taps {
                if f >= start_f && f < start_f + 10 {
                    buttons |= mask;
                }
            }
            machine.set_controller(MaplePort::A, ControllerInput { buttons, ..Default::default() });
        }
        machine.run_frame();
        frame_pcm.clear();
        machine.drain_audio(&mut frame_pcm);
        if opts.dump_wav.is_some() {
            wav_pcm.extend_from_slice(&frame_pcm);
        }
        if opts.trace_audio && f % 30 == 0 {
            let peak = frame_pcm.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
            let pairs = frame_pcm.as_chunks::<2>().0;
            let max_jump = pairs
                .iter()
                .zip(pairs.iter().skip(1))
                .map(|(a, b)| {
                    (i32::from(b[0]) - i32::from(a[0]))
                        .abs()
                        .max((i32::from(b[1]) - i32::from(a[1])).abs())
                })
                .max()
                .unwrap_or(0);
            let active: Vec<String> = machine
                .aica
                .channels()
                .iter()
                .enumerate()
                .filter(|(_, ch)| ch.active)
                .map(|(i, ch)| {
                    format!(
                        "ch{i}(pcms={} lp={} sa=0x{:X} pos={}/{} tl=0x{:02X} eg=0x{:03X} sdl={} pan=0x{:02X} oct={} fns={})",
                        ch.pcms,
                        u8::from(ch.lpctl),
                        ch.sa,
                        ch.sample_pos,
                        ch.lea,
                        ch.tl,
                        ch.eg_level >> 16,
                        ch.disdl,
                        ch.dipan,
                        ch.oct,
                        ch.fns,
                    )
                })
                .collect();
            eprintln!(
                "audio f={f:4} arm_rst={} arm_pc=0x{:06X} cdda={} pk={peak:5} jump={max_jump:5} n={} active={}",
                u8::from(machine.aica.arm_reset),
                machine.aica.arm7.gprs[15],
                u8::from(machine.gdrom.is_cdda_playing()),
                frame_pcm.len(),
                if active.is_empty() { "(none)".to_owned() } else { active.join(" ") }
            );
        }
        if opts.trace_audio && f == opts.frames {
            let non_zero_ram = machine.aica.wave_ram.iter().filter(|&&b| b != 0).count();
            eprintln!(
                "aica summary: wave_ram_non_zero={non_zero_ram}/{}",
                machine.aica.wave_ram.len()
            );
        }
        if opts.trace_pvr && f % 30 == 0 {
            let vk_has_3d = machine
                .pvr
                .backend
                .as_any_mut()
                .downcast_mut::<VulkanPvrBackend>()
                .map(|vk| vk.has_3d_frame());
            let r = &machine.pvr.regs;
            let reg = |off: u32| r[(off as usize) >> 2];
            let s = &machine.pvr.scene;
            eprintln!(
                "pvr f={f:4} rnd={} ta={} yuv={} verts={} tris={} opq={} trn={} pt={} ta_isp=0x{:06X} param=0x{:06X} fbw1=0x{:06X} fbr1=0x{:06X} fbr_ctrl=0x{:08X} vo=0x{:08X} yuv_b=0x{:06X} yuv_c=0x{:08X} txt=0x{:08X} bg_d=0x{:08X}({:.7}) vk3d={:?} clip=({:?},{:?}) bg={:?}",
                machine.telemetry.start_renders,
                machine.telemetry.ta_packets,
                machine.telemetry.yuv_packets,
                s.vertices.len(),
                s.total_triangles(),
                s.opaque.len(),
                s.translucent.len(),
                s.punch_through.len(),
                reg(dc_pvr::reg_offset::TA_ISP_BASE),
                reg(dc_pvr::reg_offset::PARAM_BASE),
                reg(dc_pvr::reg_offset::FB_W_SOF1),
                reg(dc_pvr::reg_offset::FB_R_SOF1),
                reg(dc_pvr::reg_offset::FB_R_CTRL),
                reg(dc_pvr::reg_offset::VO_CONTROL),
                reg(dc_pvr::reg_offset::TA_YUV_TEX_BASE),
                reg(dc_pvr::reg_offset::TA_YUV_TEX_CTRL),
                reg(dc_pvr::reg_offset::TEXT_CONTROL),
                reg(dc_pvr::reg_offset::ISP_BACKGND_D),
                s.background.depth,
                vk_has_3d,
                s.clip_x,
                s.clip_y,
                s.background.clear_color,
            );
            if f == opts.frames {
                for (label, list) in
                    [("opq", &s.opaque), ("trn", &s.translucent), ("pt", &s.punch_through)]
                {
                    for (gi, g) in list.iter().filter(|g| g.index_count > 0).take(5).enumerate() {
                        eprintln!(
                            "  {label}[{gi}] idx={}..+{} isp=0x{:08X} tsp=0x{:08X} tcw=0x{:08X} tex={} depth={:?} cull={:?} blend=({:?},{:?}) clip={:?} tile={:?}",
                            g.index_start,
                            g.index_count,
                            g.params.isp.raw,
                            g.params.tsp.raw,
                            g.params.tcw.raw,
                            g.params.isp.texture,
                            g.params.isp.depth_mode,
                            g.params.isp.culling_mode,
                            g.params.tsp.src_blend,
                            g.params.tsp.dst_blend,
                            g.params.user_clip_mode,
                            g.params.user_clip_rect,
                        );
                        for &vi in s.indices.iter().skip(g.index_start as usize).take(3) {
                            if let Some(v) = s.vertices.get(vi as usize) {
                                eprintln!(
                                    "    v[{vi}] pos=({:.1},{:.1},{:.7}[0x{:08X}]) uv=({:.3},{:.3}) col={:?}",
                                    v.x,
                                    v.y,
                                    v.inv_w,
                                    v.inv_w.to_bits(),
                                    v.u,
                                    v.v,
                                    v.base_color
                                );
                            }
                        }
                    }
                }
            }
        }
        if opts.screenshot_at.contains(&f)
            && let Some(dir) = opts.screenshot_dir.as_ref()
        {
            machine.capture_frame(&mut frame);
            let out_path = dir.join(format!("{stem}_f{f:04}.png"));
            write_png_rgba(&out_path, frame.width, frame.height, &frame.rgba)?;
        }
    }
    if let Some(wav_path) = opts.dump_wav.as_deref() {
        write_wav_stereo_i16(wav_path, 44_100, &wav_pcm)?;
    }
    if let Some(save_path) = opts.save_state.as_deref() {
        let bytes = machine.save_state();
        std::fs::write(save_path, bytes)
            .map_err(|e| format!("failed to write state {}: {e}", save_path.display()))?;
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
        "ran {} frames in {:.2}s ({:.1} fps) | cpu={} gpu={} res={}x{} non_black={:.2}%",
        machine.frame_count,
        elapsed,
        (machine.frame_count as f64) / elapsed.max(1e-6),
        machine.cpu_backend_name(),
        machine.gpu_backend_name(),
        frame.width,
        frame.height,
        ratio
    );
    if let Some(js) = machine.jit_stats() {
        println!(
            "jit: blocks={} live={} hits={} misses={} fallbacks={} smc={} dma_inv={} evictions={}",
            js.blocks_compiled,
            js.blocks_live,
            js.cache_hits,
            js.cache_misses,
            js.interp_fallbacks,
            js.smc_invalidations,
            js.dma_invalidations,
            js.part_evictions
        );
    }
    println!(
        "cpu: pc=0x{:08X} sr=0x{:08X} pr=0x{:08X} sp=0x{:08X} cycles={} halted={} mmu={} expevt=0x{:03X} intevt=0x{:03X}",
        machine.cpu.pc,
        machine.cpu.sr,
        machine.cpu.pr,
        machine.cpu.r[15],
        machine.cpu.cycles,
        machine.cpu.halted,
        machine.cpu.mmu.enabled(),
        machine.cpu.onchip.expevt,
        machine.cpu.onchip.intevt,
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
        let evs = &machine.bios.boundary_events;
        let n = evs.len();
        let ranges = if n <= 40 { [0..n, 0..0] } else { [0..15, (n - 25)..n] };
        println!("syscalls logged ({n}):");
        for (ri, range) in ranges.into_iter().enumerate() {
            if range.is_empty() {
                continue;
            }
            if ri > 0 {
                println!("  ... ({} omitted) ...", n - 40);
            }
            for i in range {
                let ev = &evs[i];
                println!(
                    "  [{i:4}] {:?} pc=0x{:08X} pr=0x{:08X} args=[0x{:X},0x{:X},0x{:X},0x{:X}] -> r0=0x{:X}",
                    ev.syscall,
                    ev.pc,
                    ev.pr,
                    ev.args[0],
                    ev.args[1],
                    ev.args[2],
                    ev.args[3],
                    ev.result
                );
            }
        }
    }
    Ok(())
}

fn cmd_reload(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("reload requires a GAME path")?;
    let opts = parse_run_opts(&args[1..], 20)?;
    let frames = opts.frames;
    let half = frames / 2;

    let mut a = open_machine(Path::new(path), &opts)?;
    let mut b = open_machine(Path::new(path), &opts)?;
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
    let _ = dc_bios::vectors::SYSINFO;
    match forge_firmware::identify(&dump, compare::KNOWN_DUMPS) {
        Ok(name) => println!("identified local dump: {name}"),
        Err(sha1) => println!("local dump sha1 (boundary watch ready): {sha1}"),
    }
    Ok(())
}

#[cfg(feature = "firmware")]
fn cmd_compare(args: &[String]) -> Result<(), String> {
    let game_str = args.first().ok_or("compare requires a GAME path")?;
    let rest = &args[1..];
    let mut firmware_path: Option<PathBuf> = None;
    let mut cmp = compare::CompareArgs {
        boot_frames: 900,
        frames: 120,
        detail: 0,
        only: None,
        follow: 5,
        budget: 10,
        taps: Vec::new(),
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--firmware" => {
                let val = rest.get(i + 1).ok_or("--firmware requires a path")?;
                firmware_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--boot-frames" => {
                let val = rest.get(i + 1).ok_or("--boot-frames requires a value")?;
                cmp.boot_frames =
                    val.parse().map_err(|_| format!("invalid --boot-frames '{val}'"))?;
                i += 2;
            }
            "--frames" | "--plays" => {
                let val = rest.get(i + 1).ok_or("--frames requires a value")?;
                cmp.frames = val.parse().map_err(|_| format!("invalid --frames '{val}'"))?;
                i += 2;
            }
            "--detail" => {
                let val = rest.get(i + 1).ok_or("--detail requires a value")?;
                cmp.detail = val.parse().map_err(|_| format!("invalid --detail '{val}'"))?;
                i += 2;
            }
            "--only" => {
                let val = rest.get(i + 1).ok_or("--only requires a hex entry")?;
                let hex = val.trim_start_matches("0x").trim_start_matches("0X");
                cmp.only = Some(
                    u32::from_str_radix(hex, 16)
                        .map_err(|_| format!("invalid --only hex '{val}'"))?,
                );
                i += 2;
            }
            "--follow" => {
                let val = rest.get(i + 1).ok_or("--follow requires a value")?;
                cmp.follow = val.parse().map_err(|_| format!("invalid --follow '{val}'"))?;
                i += 2;
            }
            "--budget" => {
                let val = rest.get(i + 1).ok_or("--budget requires a value")?;
                cmp.budget = val.parse().map_err(|_| format!("invalid --budget '{val}'"))?;
                i += 2;
            }
            "--tap" => {
                let val = rest.get(i + 1).ok_or("--tap requires BTN:FRAME")?;
                for part in val.split(',') {
                    let (btn_s, frame_s) = part
                        .trim()
                        .split_once(':')
                        .ok_or_else(|| format!("invalid --tap '{part}' (expected BTN:FRAME)"))?;
                    let mask = match btn_s.to_ascii_uppercase().as_str() {
                        "START" => controller_buttons::START,
                        "A" => controller_buttons::A,
                        "B" => controller_buttons::B,
                        "X" => controller_buttons::X,
                        "Y" => controller_buttons::Y,
                        "UP" => controller_buttons::UP,
                        "DOWN" => controller_buttons::DOWN,
                        "LEFT" => controller_buttons::LEFT,
                        "RIGHT" => controller_buttons::RIGHT,
                        _ => return Err(format!("unknown button '{btn_s}' in --tap")),
                    };
                    let f: u64 = frame_s
                        .parse()
                        .map_err(|_| format!("invalid frame '{frame_s}' in --tap"))?;
                    cmp.taps.push((mask, f));
                }
                i += 2;
            }
            other => return Err(format!("unknown compare option '{other}'")),
        }
    }
    let fw = firmware_path.ok_or("compare requires --firmware PATH")?;
    compare::run(Path::new(game_str), &fw, &cmp)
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

fn write_wav_stereo_i16(path: &Path, sample_rate: u32, pcm: &[i16]) -> Result<(), String> {
    let data_bytes = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data_bytes)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 4).to_le_bytes()); // byte rate
    out.extend_from_slice(&4u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).map_err(|e| format!("failed to write {}: {e}", path.display()))
}
