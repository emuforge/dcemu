//! Headless Sega Dreamcast session driver over `dc-core`.
//!
//! Opens optical discs (`.chd`, `.gdi`, `.cdi`, `.cue`, `.iso`, `.zip`) and
//! standalone `.elf`/`.bin` binaries strictly read-only, runs hardware-accurate
//! base settings with zero optional extras enabled (Commandment 8), computes
//! 32x24 [`Print`] fingerprints, encodes JPEGs with `jpeg-encoder`, tracks
//! AICA `audio_peak`, and supports savestate round-trips and control proving.

use std::path::Path;

use dc_bus::config::{CpuMode, DiscSpeed, GpuMode, PowerOn, PvrRenderConfig};
use dc_bus::traits::{
    ControllerInput, DiscFormat, MaplePort, PvrBackend, PvrFrame, controller_buttons,
};
use dc_core::Machine;
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
use forge_lab::picture::Control;
use forge_lab::picture::Print;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

use crate::identify::TitleIdentity;

/// Downsampled fingerprint dimensions matching `forge-lab`.
const PRINT_WIDTH: usize = 32;
const PRINT_HEIGHT: usize = 24;

/// Default JPEG quality for saved sweep and interactive screens.
pub(crate) const JPEG_QUALITY: u8 = 80;

/// Builds a Dreamcast [`ControllerInput`] with the named buttons or stick
/// directions engaged.
pub(crate) fn controller_input_for_buttons(names: &[String]) -> Result<ControllerInput, String> {
    let mut input = ControllerInput::default();
    for name in names {
        match name.to_ascii_lowercase().as_str() {
            "left" => input.buttons |= controller_buttons::LEFT,
            "right" => input.buttons |= controller_buttons::RIGHT,
            "down" => input.buttons |= controller_buttons::DOWN,
            "up" => input.buttons |= controller_buttons::UP,
            "a" => input.buttons |= controller_buttons::A,
            "b" => input.buttons |= controller_buttons::B,
            "x" => input.buttons |= controller_buttons::X,
            "y" => input.buttons |= controller_buttons::Y,
            "c" => input.buttons |= controller_buttons::C,
            "z" => input.buttons |= controller_buttons::Z,
            "d" => input.buttons |= controller_buttons::D,
            "start" => input.buttons |= controller_buttons::START,
            "l" | "lt" => input.l_trigger = 255,
            "r" | "rt" => input.r_trigger = 255,
            "stick_left" => input.stick_x = 0x00,
            "stick_right" => input.stick_x = 0xFF,
            "stick_up" => input.stick_y = 0x00,
            "stick_down" => input.stick_y = 0xFF,
            other => return Err(format!("unknown Dreamcast button '{other}'")),
        }
    }
    Ok(input)
}

/// Converts milliseconds into a whole frame count at `rate` Hz (minimum 1 when `ms > 0`).
#[cfg(any(unix, test))]
pub(crate) fn ms_to_frames(ms: u64, rate: f64) -> u32 {
    if ms == 0 {
        return 0;
    }
    ((ms as f64 * rate / 1000.0).round() as u32).max(1)
}

/// Fast non-cryptographic 64-bit hash for frame determinism comparisons.
pub(crate) fn hash_bytes(mut h: u64, data: &[u8]) -> u64 {
    let (words, rest) = data.as_chunks::<8>();
    for word in words {
        h = (h ^ u64::from_le_bytes(*word)).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
    }
    rest.iter().fold(h, |acc, &byte| (acc ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3))
}

/// Downsamples an RGBA8888 picture into a 32x24 [`Print`].
pub(crate) fn print_of_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Print> {
    if width < PRINT_WIDTH || height < PRINT_HEIGHT || rgba.len() != width * height * 4 {
        return None;
    }
    let mut small = Vec::with_capacity(PRINT_WIDTH * PRINT_HEIGHT * 4);
    for cell in 0..PRINT_WIDTH * PRINT_HEIGHT {
        let (col, row) = (cell % PRINT_WIDTH, cell / PRINT_WIDTH);
        let x_range = col * width / PRINT_WIDTH..(col + 1) * width / PRINT_WIDTH;
        let y_range = row * height / PRINT_HEIGHT..(row + 1) * height / PRINT_HEIGHT;
        let count = x_range.len() * y_range.len();
        let mut sum = [0usize; 3];
        for y in y_range {
            for x in x_range.clone() {
                let off = (y * width + x) * 4;
                sum[0] += usize::from(rgba[off]);
                sum[1] += usize::from(rgba[off + 1]);
                sum[2] += usize::from(rgba[off + 2]);
            }
        }
        small.push((sum[0] / count) as u8);
        small.push((sum[1] / count) as u8);
        small.push((sum[2] / count) as u8);
        small.push(0xFF);
    }
    Print::from_rgba(PRINT_WIDTH as u32, PRINT_HEIGHT as u32, &small)
}

/// Encodes an RGBA8888 framebuffer as a baseline RGB JPEG.
pub(crate) fn encode_jpeg_rgba(
    width: usize,
    height: usize,
    rgba: &[u8],
    quality: u8,
) -> Result<Vec<u8>, String> {
    let expected = width.saturating_mul(height).saturating_mul(4);
    if expected == 0 || rgba.len() != expected {
        return Err("picture dimensions do not match RGBA buffer".into());
    }
    let w = u16::try_from(width).map_err(|e| e.to_string())?;
    let h = u16::try_from(height).map_err(|e| e.to_string())?;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    let mut data = Vec::new();
    let mut encoder = Encoder::new(&mut data, quality);
    encoder.set_sampling_factor(SamplingFactor::R_4_4_4);
    encoder.encode(&rgb, w, h, ColorType::Rgb).map_err(|e| e.to_string())?;
    Ok(data)
}

/// Backend configuration for a [`DcSession`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionConfig {
    /// SH-4 CPU execution engine (`Automatic`, `Jit`, or `Interpreter`).
    pub cpu: CpuMode,
    /// PowerVR2 rendering backend (`Software` default for CI safety, or `Vulkan`/`Automatic`).
    pub gpu: GpuMode,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self { cpu: CpuMode::Automatic, gpu: GpuMode::Software }
    }
}

impl SessionConfig {
    /// Deterministic reference configuration (`Interpreter` + `Software`) used
    /// for savestate reload verification.
    pub(crate) const fn deterministic() -> Self {
        Self { cpu: CpuMode::Interpreter, gpu: GpuMode::Software }
    }

    /// CLI token for `--cpu`.
    pub(crate) const fn cpu_arg(self) -> &'static str {
        match self.cpu {
            CpuMode::Automatic => "auto",
            CpuMode::Jit => "jit",
            CpuMode::Interpreter => "interpreter",
        }
    }

    /// CLI token for `--gpu`.
    pub(crate) const fn gpu_arg(self) -> &'static str {
        match self.gpu {
            GpuMode::Automatic => "auto",
            GpuMode::Vulkan => "vulkan",
            GpuMode::Software => "software",
        }
    }
}

/// Runtime telemetry snapshot extracted from [`DcSession`] at the end of a sweep.
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionTelemetry {
    pub final_pc: u32,
    pub halted: bool,
    pub mmu_enabled: bool,
    pub syscalls: u64,
    pub ta_packets: u64,
    pub yuv_packets: u64,
    pub renders: u64,
    pub vblanks: u64,
    pub maple_dmas: u64,
    pub g1_dmas: u64,
    pub g2_dmas: u64,
    pub ch2_dmas: u64,
    pub pvr_dmas: u64,
    pub sort_dmas: u64,
    pub jit_blocks: Option<u64>,
    pub jit_fallbacks: Option<u64>,
    pub scif_output: String,
}

/// Minimum changed pixels required for a control measurement (matching `forge-sweep`).
const CHANGED_PIXELS: usize = 32;
/// Maximum changed pixels fed to `Print::from_rgba` (stride-sampled above this for speed).
const MAX_CHANGED_SAMPLE: usize = 4096;

/// Compares six captured RGBA8888 frames (`[idle1, idle2, a1, a2, b1, b2]`)
/// over pixels that differ across any of them, matching `forge-sweep`.
pub(crate) fn compare_control_frames(frames: [&(usize, usize, Vec<u8>); 6]) -> Option<Control> {
    let shape = |f: &&(usize, usize, Vec<u8>)| (f.0, f.1, f.2.len());
    let expected = shape(&frames[0]);
    if expected.0 == 0 || expected.1 == 0 || frames.iter().any(|f| shape(f) != expected) {
        return None;
    }
    let pixel_count = expected.0.checked_mul(expected.1)?;
    if expected.2 != pixel_count.checked_mul(4)? {
        return None;
    }
    let px = frames.map(|f| f.2.as_chunks::<4>().0);
    let mut changed: Vec<usize> = Vec::new();
    for i in 0..pixel_count {
        let base = px[0][i];
        if px[1..].iter().any(|p| p[i][0] != base[0] || p[i][1] != base[1] || p[i][2] != base[2]) {
            changed.push(i);
        }
    }
    if changed.len() < CHANGED_PIXELS {
        return None;
    }
    let sampled: Vec<usize> = if changed.len() > MAX_CHANGED_SAMPLE {
        let step = changed.len() / MAX_CHANGED_SAMPLE;
        changed.into_iter().step_by(step.max(1)).take(MAX_CHANGED_SAMPLE).collect()
    } else {
        changed
    };
    let width = u32::try_from(sampled.len()).ok()?;
    let make_print = |pixels: &[[u8; 4]]| {
        let mut rgba = Vec::with_capacity(sampled.len() * 4);
        for &i in &sampled {
            rgba.extend_from_slice(&[pixels[i][0], pixels[i][1], pixels[i][2], 0xFF]);
        }
        Print::from_rgba(width, 1, &rgba)
    };
    let prints = px.into_iter().map(make_print).collect::<Option<Vec<_>>>()?;
    Control::measure(&prints[..2], &prints[2..4], &prints[4..])
}

/// A live headless Sega Dreamcast console running one title with zero extras enabled.
pub(crate) struct DcSession {
    machine: Machine,
    /// Canonical identity of the loaded title.
    #[cfg(any(unix, test))]
    pub identity: TitleIdentity,
    gpu_device: Option<String>,
    pad_a: ControllerInput,
    frame_buf: PvrFrame,
    audio_scratch: Vec<i16>,
    #[cfg(any(unix, test))]
    frames: u64,
    audio_peak: u16,
    last_audio_hash: u64,
}

impl DcSession {
    /// Opens a Dreamcast disc image or executable strictly read-only and boots
    /// it in a headless [`Machine`] with base hardware settings (no extras).
    pub(crate) fn open(
        path: &Path,
        identity: TitleIdentity,
        config: SessionConfig,
    ) -> Result<Self, String> {
        let (mut machine, gpu_device) = Self::new_base_machine(&identity, config)?;
        if matches!(identity.format, Some(DiscFormat::Elf | DiscFormat::Bin)) {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            let disc_id = dc_core::identify::identify_path(path)?;
            machine.load_binary(&bytes, disc_id)?;
        } else {
            machine.load_disc_path(path)?;
        }
        Ok(Self::finish(machine, identity, gpu_device))
    }

    /// Creates a headless session directly from an in-memory binary executable.
    #[cfg(test)]
    pub(crate) fn from_binary(bytes: &[u8], identity: TitleIdentity) -> Result<Self, String> {
        let (mut machine, gpu_device) =
            Self::new_base_machine(&identity, SessionConfig::deterministic())?;
        let disc_id = dc_bus::traits::DiscIdentity {
            id: identity.id.clone(),
            title: identity.label.clone(),
            format: Some(DiscFormat::Bin),
            ..dc_bus::traits::DiscIdentity::default()
        };
        machine.load_binary(bytes, disc_id)?;
        Ok(Self::finish(machine, identity, gpu_device))
    }

    fn new_base_machine(
        identity: &TitleIdentity,
        config: SessionConfig,
    ) -> Result<(Machine, Option<String>), String> {
        let power_on = PowerOn {
            cpu: config.cpu,
            gpu: config.gpu,
            region: identity.dc_region,
            disc_speed: DiscSpeed::Console,
            render: PvrRenderConfig::default(),
            ..PowerOn::default()
        };
        let (backend, gpu_device): (Box<dyn PvrBackend>, Option<String>) = match config.gpu {
            GpuMode::Software => (Box::new(SoftwarePvrBackend::new()), None),
            GpuMode::Vulkan => {
                let vk = VulkanPvrBackend::try_new(power_on.render)?;
                let name = vk.device_name().to_owned();
                (Box::new(vk), Some(name))
            }
            GpuMode::Automatic => match VulkanPvrBackend::try_new(power_on.render) {
                Ok(vk) => {
                    let name = vk.device_name().to_owned();
                    (Box::new(vk), Some(name))
                }
                Err(_) => (Box::new(SoftwarePvrBackend::new()), None),
            },
        };
        Ok((Machine::new(power_on, backend), gpu_device))
    }

    fn finish(
        machine: Machine,
        #[cfg(any(unix, test))] identity: TitleIdentity,
        #[cfg(not(any(unix, test)))] _identity: TitleIdentity,
        gpu_device: Option<String>,
    ) -> Self {
        Self {
            machine,
            #[cfg(any(unix, test))]
            identity,
            gpu_device,
            pad_a: ControllerInput::default(),
            frame_buf: PvrFrame::default(),
            audio_scratch: Vec::with_capacity(2048),
            #[cfg(any(unix, test))]
            frames: 0,
            audio_peak: 0,
            last_audio_hash: 1,
        }
    }

    /// Active Vulkan physical device name, if hardware rendering is active.
    #[must_use]
    pub(crate) fn gpu_device(&self) -> Option<&str> {
        self.gpu_device.as_deref()
    }

    /// Active video frame rate in Hz (~59.94 NTSC/PAL60, 50.0 PAL).
    #[must_use]
    pub(crate) const fn rate(&self) -> f64 {
        self.machine.frame_rate()
    }

    /// Total frames stepped in this session.
    #[cfg(any(unix, test))]
    #[must_use]
    pub(crate) const fn frames(&self) -> u64 {
        self.frames
    }

    /// Peak AICA audio sample amplitude observed across the session so far.
    #[must_use]
    pub(crate) const fn audio_peak(&self) -> u16 {
        self.audio_peak
    }

    /// Short backend descriptor string for `sweep.json` and `forge-lab` runs.
    #[must_use]
    pub(crate) fn backend_label(&self) -> String {
        let cpu = self.machine.cpu_backend_name().to_ascii_lowercase();
        let gpu = self.machine.gpu_backend_name().to_ascii_lowercase();
        format!("{cpu}-{gpu}")
    }

    /// Snapshot of SH-4, HOLLY, PVR2, and HLE BIOS telemetry.
    #[must_use]
    pub(crate) fn telemetry(&self) -> SessionTelemetry {
        let jit = self.machine.jit_stats();
        SessionTelemetry {
            final_pc: self.machine.cpu.pc,
            halted: self.machine.cpu.halted,
            mmu_enabled: self.machine.cpu.mmu.enabled(),
            syscalls: self.machine.bios.syscalls_handled,
            ta_packets: self.machine.telemetry.ta_packets,
            yuv_packets: self.machine.telemetry.yuv_packets,
            renders: self.machine.telemetry.start_renders,
            vblanks: self.machine.telemetry.vblanks,
            maple_dmas: self.machine.telemetry.maple_dmas,
            g1_dmas: self.machine.telemetry.g1_dmas,
            g2_dmas: self.machine.telemetry.g2_dmas,
            ch2_dmas: self.machine.telemetry.ch2_dmas,
            pvr_dmas: self.machine.telemetry.pvr_dmas,
            sort_dmas: self.machine.telemetry.sort_dmas,
            jit_blocks: jit.map(|s| s.blocks_compiled),
            jit_fallbacks: jit.map(|s| s.interp_fallbacks),
            scif_output: self.machine.telemetry.scif_output.trim().to_owned(),
        }
    }

    /// Applies Dreamcast controller button state on Maple port A.
    pub(crate) fn set_buttons(&mut self, names: &[String]) -> Result<(), String> {
        self.pad_a = controller_input_for_buttons(names)?;
        self.machine.set_controller(MaplePort::A, self.pad_a);
        Ok(())
    }

    /// Releases all buttons and centers the stick on Maple port A.
    pub(crate) fn clear_buttons(&mut self) {
        self.pad_a = ControllerInput::default();
        self.machine.set_controller(MaplePort::A, self.pad_a);
    }

    /// Runs one video frame and records AICA audio peak and hash.
    pub(crate) fn step_frame(&mut self) {
        self.machine.set_controller(MaplePort::A, self.pad_a);
        self.machine.run_frame();
        #[cfg(any(unix, test))]
        {
            self.frames += 1;
        }
        self.audio_scratch.clear();
        self.machine.drain_audio(&mut self.audio_scratch);
        let mut h = 1u64;
        for &sample in &self.audio_scratch {
            self.audio_peak = self.audio_peak.max(sample.unsigned_abs());
            h = hash_bytes(h, &sample.to_le_bytes());
        }
        self.last_audio_hash = h;
    }

    /// Captures and returns the latest 1x RGBA8888 framebuffer.
    pub(crate) fn capture(&mut self) -> (usize, usize, &[u8]) {
        self.machine.capture_frame(&mut self.frame_buf);
        (self.frame_buf.width as usize, self.frame_buf.height as usize, &self.frame_buf.rgba)
    }

    /// Fast 64-bit hash of the current RGBA framebuffer bytes.
    #[must_use]
    pub(crate) fn picture_hash(&mut self) -> u64 {
        let (_, _, rgba) = self.capture();
        hash_bytes(1, rgba)
    }

    /// Computes a 32x24 [`Print`] of the current video frame.
    pub(crate) fn print(&mut self) -> Option<Print> {
        let (w, h, rgba) = self.capture();
        print_of_rgba(w, h, rgba)
    }

    /// Encodes the current video frame as JPEG bytes (or a 640x480 black JPEG
    /// when scanout has not yet produced an active frame).
    pub(crate) fn encode_jpeg(&mut self, quality: u8) -> Result<Vec<u8>, String> {
        let (w, h, rgba) = self.capture();
        if w == 0 || h == 0 || rgba.is_empty() {
            let blank = vec![0u8; 640 * 480 * 4];
            return encode_jpeg_rgba(640, 480, &blank, quality);
        }
        encode_jpeg_rgba(w, h, rgba, quality)
    }

    /// Captures a complete versioned `forge-state` blob.
    pub(crate) fn save_state(&mut self) -> Vec<u8> {
        self.machine.save_state()
    }

    /// Restores console state from `bytes` produced by [`Self::save_state`].
    pub(crate) fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.machine.load_state(bytes)
    }

    /// Computes a 5-component determinism digest for `reload`: 16 MiB Main RAM,
    /// 8 MiB VRAM, 1x picture readout, AICA audio stream, and full savestate.
    pub(crate) fn frame_digest(&mut self) -> [u64; 5] {
        let ram = hash_bytes(1, &self.machine.ram);
        let vram = hash_bytes(1, &self.machine.pvr.vram);
        let (_, _, rgba) = self.capture();
        let pic = hash_bytes(1, rgba);
        let audio = self.last_audio_hash;
        let state_bytes = self.machine.save_state();
        let state = hash_bytes(1, &state_bytes);
        [ram, vram, pic, audio, state]
    }

    fn run_control_branch(
        &mut self,
        saved: &[u8],
        held: &[&str],
        frames: u32,
    ) -> Result<(usize, usize, Vec<u8>), String> {
        self.load_state(saved)?;
        if held.is_empty() {
            self.clear_buttons();
        } else {
            let owned: Vec<String> = held.iter().map(|s| (*s).to_owned()).collect();
            self.set_buttons(&owned)?;
        }
        for _ in 0..frames {
            self.step_frame();
        }
        let (w, h, rgba) = self.capture();
        Ok((w, h, rgba.to_vec()))
    }

    /// Probes `pairs` in order from a saved snapshot using `forge-sweep`'s
    /// changed-pixel `Control::measure` algorithm, restoring state afterward.
    pub(crate) fn measure_control(
        &mut self,
        pairs: &[(&[&str], &[&str])],
        hold_frames: u32,
    ) -> Result<Option<(usize, Control)>, String> {
        let frames = hold_frames.max(1);
        let saved = self.save_state();
        #[cfg(any(unix, test))]
        let saved_frames = self.frames;
        let saved_peak = self.audio_peak;
        let saved_pad = self.pad_a;

        let result = (|| -> Result<Option<(usize, Control)>, String> {
            let idle1 = self.run_control_branch(&saved, &[], frames)?;
            let mut idle2: Option<(usize, usize, Vec<u8>)> = None;
            for (idx, &(one, other)) in pairs.iter().enumerate() {
                let a1 = self.run_control_branch(&saved, one, frames)?;
                let b1 = self.run_control_branch(&saved, other, frames)?;
                if compare_control_frames([&idle1, &idle1, &a1, &a1, &b1, &b1])
                    .is_none_or(|c| !c.proven())
                {
                    continue;
                }
                if idle2.is_none() {
                    idle2 = Some(self.run_control_branch(&saved, &[], frames)?);
                }
                let a2 = self.run_control_branch(&saved, one, frames)?;
                let b2 = self.run_control_branch(&saved, other, frames)?;
                if let Some(control) =
                    compare_control_frames([&idle1, idle2.as_ref().unwrap(), &a1, &a2, &b1, &b2])
                        .filter(Control::proven)
                {
                    return Ok(Some((idx, control)));
                }
            }
            Ok(None)
        })();

        let restore = self.load_state(&saved);
        self.pad_a = saved_pad;
        self.machine.set_controller(MaplePort::A, self.pad_a);
        #[cfg(any(unix, test))]
        {
            self.frames = saved_frames;
        }
        self.audio_peak = saved_peak;
        restore?;
        result
    }

    #[cfg(any(unix, test))]
    fn run_prove_branch(
        &mut self,
        saved: &[u8],
        held: &[String],
        frames: u32,
    ) -> Result<Option<Print>, String> {
        self.load_state(saved)?;
        if held.is_empty() {
            self.clear_buttons();
        } else {
            self.set_buttons(held)?;
        }
        for _ in 0..frames {
            self.step_frame();
        }
        Ok(self.print())
    }

    /// Measures whether controller input changes the picture from the current
    /// state using [`Control::measure`], then restores the original state.
    #[cfg(any(unix, test))]
    pub(crate) fn prove(&mut self, ms: u64) -> Result<Option<Control>, String> {
        let frames = ms_to_frames(ms, self.rate()).max(1);
        let saved = self.save_state();
        let saved_frames = self.frames;
        let saved_peak = self.audio_peak;

        let left = ["left".to_owned(), "stick_left".to_owned()];
        let right = ["right".to_owned(), "stick_right".to_owned()];
        let result = (|| -> Result<Option<Control>, String> {
            let idle1 = self.run_prove_branch(&saved, &[], frames)?;
            let idle2 = self.run_prove_branch(&saved, &[], frames)?;
            let left1 = self.run_prove_branch(&saved, &left, frames)?;
            let left2 = self.run_prove_branch(&saved, &left, frames)?;
            let right1 = self.run_prove_branch(&saved, &right, frames)?;
            let right2 = self.run_prove_branch(&saved, &right, frames)?;
            match (idle1, idle2, left1, left2, right1, right2) {
                (Some(i1), Some(i2), Some(l1), Some(l2), Some(r1), Some(r2)) => {
                    Ok(Control::measure(&[i1, i2], &[l1, l2], &[r1, r2]))
                }
                _ => Ok(None),
            }
        })();

        let restore = self.load_state(&saved);
        self.clear_buttons();
        self.frames = saved_frames;
        self.audio_peak = saved_peak;
        restore?;
        result
    }
}
