//! Sega Dreamcast standalone app and `forge-app` live core (`Pace::Own`)
//! adapter.
//!
//! Exposes [`EMULATOR`], [`CORE`], [`ASSETS`], [`DESKTOP`], [`load_path`], and
//! [`identify_for_c`] so the standalone binary (`src/main.rs`), the `forge-c`
//! shared library (`apps/dcemu-core`), the libretro dual-export library
//! (`apps/dcemu-libretro`), and multi-core front ends share one implementation.
#![forbid(unsafe_code)]

#[cfg(unix)]
use std::collections::VecDeque;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dc_bus::clock::AUDIO_HZ;
use dc_bus::config::{
    Broadcast, CableType, CpuMode, DeinterlaceMode, DiscSpeed, GpuMode, Language, PowerOn,
    PvrRenderConfig, Region, TextureFilter,
};
use dc_bus::map::{AICA_RAM_SIZE, BIOS_SIZE, FLASH_SIZE, MAIN_RAM_SIZE, VRAM_SIZE};
use dc_bus::traits::{
    BiosInterface, ControllerInput, DiscFormat, DiscIdentity, GdromDrive, MapleBusInterface,
    MaplePort, PvrBackend, PvrFrame, RumbleState, VMU_FLASH_SIZE, controller_buttons,
};
use dc_core::Machine;
use dc_core::identify::{identify_binary_bytes, identify_path};
#[cfg(feature = "hdpacks")]
use dc_hdpacks::HdPacks;
use dc_pvr::SoftwarePvrBackend;
use dc_pvr_vk::VulkanPvrBackend;
#[cfg(unix)]
use dc_pvr_vk::{DmabufFrame, SharedBufferExport, SharedFrame};
#[cfg(feature = "texupscale")]
use dc_texupscale::{TexUpscaleMode, TexUpscaler};
#[cfg(feature = "vmu_overlay")]
use dc_vmu_overlay::{VmuOverlay, VmuOverlayMode};
#[cfg(feature = "widescreen")]
use dc_widescreen::{Widescreen, WidescreenMode};
use forge_app::desktop;
use forge_app::screen::Screen;
#[cfg(unix)]
use forge_app::screen::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, DmabufPicture, SharedBuffer, SharedPicture,
};
use forge_app::standalone::{
    Axis, Button, Console, Core, Emulator, Input, Memory, Opens, PLAYERS, Pace, Setting, SoundFeed,
    Start, Values, Waker,
};

/// Embedded brand-free Dreamcast controller diagram SVG.
const CONTROLLER_SVG: &str = include_str!("../../../assets/controller/dcemu-controller.svg");
/// Embedded Dreamcast controller hotspot layout TOML.
const CONTROLLER_LAYOUT: &str = include_str!("../../../assets/controller/dcemu-layout.toml");
/// Embedded emulator icon PNG bytes.
const ICON_PNG: &[u8] = include_bytes!("../../../packaging/linux/dcemu.png");
/// Embedded Linux Freedesktop `.desktop` entry.
const DESKTOP_ENTRY: &str = include_str!("../../../packaging/linux/dcemu.desktop");

/// Setting index: graphics renderer (`Automatic`, `Vulkan`, `Software`).
pub const SETTING_GPU: usize = 0;
/// Setting index: internal render resolution (`1x`, `2x`, `3x`, `4x`, `6x`, `8x`).
pub const SETTING_RENDER_SCALE: usize = 1;
/// Setting index: FXAA anti-aliasing (`Off`, `On`).
pub const SETTING_FXAA: usize = 2;
/// Setting index: anisotropic texture filtering (`Off`, `2x`, `4x`, `8x`, `16x`).
pub const SETTING_ANISOTROPY: usize = 3;
/// Setting index: texture filtering override (`Native`, `Bilinear`, `Nearest`).
pub const SETTING_TEXTURE_FILTER: usize = 4;
/// Setting index: interlaced deinterlacing (`Bob`, `Blend`, `Weave`).
pub const SETTING_DEINTERLACE: usize = 5;
/// Setting index: video cable type (`VGA (480p)`, `RGB`, `Composite`).
pub const SETTING_CABLE: usize = 6;
/// Setting index: broadcast standard (`Auto`, `NTSC`, `PAL`, `PAL60`).
pub const SETTING_BROADCAST: usize = 7;
/// Setting index: console region (`Auto`, `Japan`, `USA`, `Europe`).
pub const SETTING_REGION: usize = 8;
/// Setting index: system language (`Japanese`..`Italian`).
pub const SETTING_LANGUAGE: usize = 9;
/// Setting index: GD-ROM drive speed (`Console`, `Fast`).
pub const SETTING_DISC_SPEED: usize = 10;
/// Setting index: CPU execution engine (`Automatic`, `JIT`, `Interpreter`).
pub const SETTING_CPU: usize = 11;
/// Setting index: Port A VMU presence (`Off`, `On`, default `On`).
pub const SETTING_PORT_A_VMU: usize = 12;
/// Setting index: Port B VMU presence (`Off`, `On`, default `Off`).
pub const SETTING_PORT_B_VMU: usize = 13;

/// Base setting count before optional extras.
const BASE_SETTINGS_COUNT: usize = 14;

/// Dreamcast standard controller buttons (11 digital controls + analog L/R triggers).
pub static BUTTONS: [Button; 11] = [
    Button { name: "up", pad: "up" },
    Button { name: "down", pad: "down" },
    Button { name: "left", pad: "left" },
    Button { name: "right", pad: "right" },
    Button { name: "a", pad: "south" },
    Button { name: "b", pad: "east" },
    Button { name: "x", pad: "west" },
    Button { name: "y", pad: "north" },
    Button { name: "start", pad: "start" },
    Button { name: "l", pad: "l2" },
    Button { name: "r", pad: "r2" },
];

/// Dreamcast analog thumbstick axes (2 axes).
pub static AXES: [Axis; 2] = [
    Axis { names: ["stick_left", "stick_right"], pad: "left_x", keys: i16::MAX },
    Axis { names: ["stick_down", "stick_up"], pad: "left_y", keys: i16::MAX },
];

/// Indices into [`BUTTONS`] for the analog L and R triggers (`l` = 9, `r` = 10).
pub static ANALOG: [usize; 2] = [9, 10];

const fn setting(
    name: &'static str,
    label: &'static str,
    values: Values,
    default: i32,
    at_reset: bool,
    on_controls: bool,
    per_game: bool,
) -> Setting {
    Setting { name, label, values, default, at_reset, on_controls, excludes: "", per_game }
}

/// Flat settings list ordered from most-used player options to least-used
/// machine options (Commandment 5). Default-built extras appear at the end and
/// default to `0` (`Off`) for zero runtime overhead until enabled.
pub static SETTINGS: &[Setting] = &[
    setting(
        "gpu",
        "Renderer",
        Values::Choice(&["Automatic", "Vulkan", "Software"]),
        0,
        true,
        false,
        false,
    ),
    setting(
        "render_scale",
        "Internal resolution",
        Values::Choice(&["1x", "2x", "3x", "4x", "6x", "8x"]),
        0,
        false,
        false,
        true,
    ),
    setting("fxaa", "FXAA anti-aliasing", Values::Toggle, 0, false, false, true),
    setting(
        "anisotropy",
        "Anisotropic filtering",
        Values::Choice(&["Off", "2x", "4x", "8x", "16x"]),
        0,
        false,
        false,
        true,
    ),
    setting(
        "texture_filter",
        "Texture filtering",
        Values::Choice(&["Native", "Bilinear", "Nearest"]),
        0,
        false,
        false,
        true,
    ),
    setting(
        "deinterlace",
        "Deinterlacing",
        Values::Choice(&["Bob", "Blend", "Weave"]),
        0,
        false,
        false,
        true,
    ),
    setting(
        "cable",
        "Video cable",
        Values::Choice(&["VGA (480p)", "RGB", "Composite"]),
        0,
        true,
        false,
        true,
    ),
    setting(
        "broadcast",
        "Broadcast",
        Values::Choice(&["Auto", "NTSC", "PAL", "PAL60"]),
        0,
        true,
        false,
        false,
    ),
    setting(
        "region",
        "Region",
        Values::Choice(&["Auto", "Japan", "USA", "Europe"]),
        0,
        true,
        false,
        false,
    ),
    setting(
        "language",
        "Language",
        Values::Choice(&["Japanese", "English", "German", "French", "Spanish", "Italian"]),
        1,
        true,
        false,
        false,
    ),
    setting(
        "disc_speed",
        "Disc speed",
        Values::Choice(&["Console", "Fast"]),
        0,
        false,
        false,
        false,
    ),
    setting(
        "cpu",
        "CPU",
        Values::Choice(&["Automatic", "JIT", "Interpreter"]),
        0,
        true,
        false,
        false,
    ),
    setting("port_a_vmu", "Port A VMU", Values::Toggle, 1, true, true, false),
    setting("port_b_vmu", "Port B VMU", Values::Toggle, 0, true, true, false),
    #[cfg(feature = "widescreen")]
    setting(
        dc_widescreen::SETTING_NAME,
        dc_widescreen::SETTING_LABEL,
        Values::Choice(dc_widescreen::CHOICES),
        0,
        false,
        false,
        true,
    ),
    #[cfg(feature = "vmu_overlay")]
    setting(
        dc_vmu_overlay::SETTING_NAME,
        dc_vmu_overlay::SETTING_LABEL,
        Values::Choice(dc_vmu_overlay::CHOICES),
        0,
        false,
        false,
        true,
    ),
    #[cfg(feature = "texupscale")]
    setting(
        dc_texupscale::SETTING_NAME,
        dc_texupscale::SETTING_LABEL,
        Values::Choice(dc_texupscale::CHOICES),
        0,
        false,
        false,
        true,
    ),
    #[cfg(feature = "hdpacks")]
    setting(
        dc_hdpacks::SETTING_NAME,
        dc_hdpacks::SETTING_LABEL,
        Values::Toggle,
        0,
        false,
        false,
        true,
    ),
];

/// Dreamcast memory regions exposed to tools and scripts.
pub static MEMORY: [Memory; 5] = [
    Memory { name: "main_ram", size: MAIN_RAM_SIZE as u64, about: "Main System SDRAM (16 MiB)" },
    Memory { name: "vram", size: VRAM_SIZE as u64, about: "PowerVR2 Video RAM (8 MiB)" },
    Memory { name: "aica_ram", size: AICA_RAM_SIZE as u64, about: "Yamaha AICA Wave RAM (2 MiB)" },
    Memory { name: "flash_rom", size: FLASH_SIZE as u64, about: "System FlashROM (128 KiB)" },
    Memory { name: "bios_rom", size: BIOS_SIZE as u64, about: "Built-in HLE BIOS ROM (2 MiB)" },
];

/// Emulator descriptor for `forge-app`.
pub static EMULATOR: Emulator = Emulator {
    name: "dcemu",
    version: env!("CARGO_PKG_VERSION"),
    commit: option_env!("EMUFORGE_BUILD_COMMIT"),
    files: &["gdi", "cdi", "chd", "cue", "iso", "zip", "elf", "bin"],
    buttons: &BUTTONS,
    own_screen: false,
    settings: SETTINGS,
    help: "Sega Dreamcast emulator (.gdi, .cdi, .chd, .cue, .iso, .zip, .elf, .bin). Built-in HLE BIOS; no ROM needed.\n",
    load: load_bytes,
};

/// Core descriptor combining [`EMULATOR`] with path-based disc/binary loading.
pub static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Paths(load_path) };

/// Desktop integration metadata (app id, icon PNG, `.desktop` entry).
pub static DESKTOP: desktop::App =
    desktop::App { id: "dcemu", icon: Some(ICON_PNG), entry: Some(DESKTOP_ENTRY) };

/// Integrator assets and canonical identifier exported through `forge-c` v0.2.
pub static ASSETS: forge_c::Assets = forge_c::Assets {
    system_id: "dreamcast",
    system_name: "Sega Dreamcast",
    controller_svg: Some(CONTROLLER_SVG),
    controller_layout: Some(CONTROLLER_LAYOUT),
    icon_png: Some(ICON_PNG),
    license: "MPL-2.0",
    repository: "emuforge/dcemu",
    identify: Some(identify_for_c),
};

/// Canonical game identification callback for `forge-c`'s `emuforge_identify`.
///
/// # Errors
/// Returns an error if `path` cannot be identified as a Dreamcast disc or binary.
pub fn identify_for_c(path: &Path) -> Result<forge_c::Identity, String> {
    let info = identify_path(path)?;
    Ok(forge_c::Identity {
        id: info.id,
        label: (!info.title.is_empty()).then_some(info.title),
        serial: (!info.product_number.is_empty()).then_some(info.product_number),
        region: (!info.area_symbols.is_empty()).then_some(info.area_symbols),
        version: (!info.version.is_empty()).then_some(info.version),
        header_skip: 0,
    })
}

fn power_on_from_start(start: &Start) -> PowerOn {
    let get = |idx: usize, fallback: i32| start.settings().get(idx).copied().unwrap_or(fallback);
    let gpu = match get(SETTING_GPU, 0) {
        1 => GpuMode::Vulkan,
        2 => GpuMode::Software,
        _ => GpuMode::Automatic,
    };
    let render_scale = match get(SETTING_RENDER_SCALE, 0) {
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 6,
        5 => 8,
        _ => 1,
    };
    let anisotropy = match get(SETTING_ANISOTROPY, 0) {
        1 => 2,
        2 => 4,
        3 => 8,
        4 => 16,
        _ => 1,
    };
    let texture_filter = match get(SETTING_TEXTURE_FILTER, 0) {
        1 => TextureFilter::Bilinear,
        2 => TextureFilter::Nearest,
        _ => TextureFilter::Native,
    };
    let deinterlace = match get(SETTING_DEINTERLACE, 0) {
        1 => DeinterlaceMode::Blend,
        2 => DeinterlaceMode::Weave,
        _ => DeinterlaceMode::Bob,
    };
    let cable = match get(SETTING_CABLE, 0) {
        1 => CableType::Rgb,
        2 => CableType::Composite,
        _ => CableType::Vga,
    };
    let broadcast = match get(SETTING_BROADCAST, 0) {
        1 => Broadcast::Ntsc,
        2 => Broadcast::Pal,
        3 => Broadcast::Pal60,
        _ => Broadcast::Auto,
    };
    let region = match get(SETTING_REGION, 0) {
        1 => Region::Japan,
        2 => Region::Usa,
        3 => Region::Europe,
        _ => Region::Auto,
    };
    let language = match get(SETTING_LANGUAGE, 1) {
        0 => Language::Japanese,
        2 => Language::German,
        3 => Language::French,
        4 => Language::Spanish,
        5 => Language::Italian,
        _ => Language::English,
    };
    let disc_speed =
        if get(SETTING_DISC_SPEED, 0) == 1 { DiscSpeed::Fast } else { DiscSpeed::Console };
    let cpu = match get(SETTING_CPU, 0) {
        1 => CpuMode::Jit,
        2 => CpuMode::Interpreter,
        _ => CpuMode::Automatic,
    };
    PowerOn {
        gpu,
        cpu,
        region,
        broadcast,
        cable,
        language,
        disc_speed,
        port_a_vmu: get(SETTING_PORT_A_VMU, 1) != 0,
        port_b_vmu: get(SETTING_PORT_B_VMU, 0) != 0,
        rumble_pack: true,
        render: PvrRenderConfig {
            render_scale,
            fxaa: get(SETTING_FXAA, 0) != 0,
            anisotropy,
            texture_filter,
            deinterlace,
            per_pixel_oit: true,
        },
    }
}

fn build_backend(power_on: PowerOn) -> Box<dyn PvrBackend> {
    match power_on.gpu {
        GpuMode::Software => Box::new(SoftwarePvrBackend::new()),
        GpuMode::Vulkan | GpuMode::Automatic => match VulkanPvrBackend::try_new(power_on.render) {
            Ok(vk) => Box::new(vk),
            Err(err) => {
                log::warn!("Vulkan PowerVR2 backend unavailable ({err}), using software renderer");
                Box::new(SoftwarePvrBackend::new())
            }
        },
    }
}

fn setting_index_by_name(name: &str) -> Option<usize> {
    SETTINGS.iter().position(|s| s.name == name)
}

fn apply_extra_setting(
    machine: &mut Machine,
    setting: usize,
    value: i32,
    hdpacks_dir: Option<&Path>,
) {
    if setting < BASE_SETTINGS_COUNT {
        return;
    }
    let Some(meta) = SETTINGS.get(setting) else {
        return;
    };
    #[cfg(feature = "widescreen")]
    if meta.name == dc_widescreen::SETTING_NAME {
        let mode = WidescreenMode::from_setting(value);
        machine.extras.widescreen =
            if mode == WidescreenMode::Off { None } else { Some(Box::new(Widescreen::new(mode))) };
        return;
    }
    #[cfg(feature = "vmu_overlay")]
    if meta.name == dc_vmu_overlay::SETTING_NAME {
        let mode = VmuOverlayMode::from_setting(value);
        machine.extras.vmu_overlay =
            if mode == VmuOverlayMode::Off { None } else { Some(Box::new(VmuOverlay::new(mode))) };
        return;
    }
    #[cfg(feature = "texupscale")]
    if meta.name == dc_texupscale::SETTING_NAME {
        let mode = TexUpscaleMode::from_setting(value);
        machine.extras.tex_upscale =
            if mode == TexUpscaleMode::Off { None } else { Some(Box::new(TexUpscaler::new(mode))) };
        return;
    }
    #[cfg(feature = "hdpacks")]
    if meta.name == dc_hdpacks::SETTING_NAME {
        machine.extras.hd_packs = if value == 0 {
            None
        } else {
            Some(Box::new(HdPacks::new(true, hdpacks_dir.map(Path::to_path_buf))))
        };
        return;
    }
    let _ = (machine, meta, value, hdpacks_dir);
}

fn input_to_controller(input: Input) -> ControllerInput {
    let mut buttons = 0u16;
    let b = input.buttons;
    if (b & (1 << 0)) != 0 {
        buttons |= controller_buttons::UP;
    }
    if (b & (1 << 1)) != 0 {
        buttons |= controller_buttons::DOWN;
    }
    if (b & (1 << 2)) != 0 {
        buttons |= controller_buttons::LEFT;
    }
    if (b & (1 << 3)) != 0 {
        buttons |= controller_buttons::RIGHT;
    }
    if (b & (1 << 4)) != 0 {
        buttons |= controller_buttons::A;
    }
    if (b & (1 << 5)) != 0 {
        buttons |= controller_buttons::B;
    }
    if (b & (1 << 6)) != 0 {
        buttons |= controller_buttons::X;
    }
    if (b & (1 << 7)) != 0 {
        buttons |= controller_buttons::Y;
    }
    if (b & (1 << 8)) != 0 {
        buttons |= controller_buttons::START;
    }
    let axis_to_u8 = |v: i16, invert: bool| -> u8 {
        let scaled = if invert { -i32::from(v) } else { i32::from(v) };
        (((scaled + 32768) * 255) / 65535).clamp(0, 255) as u8
    };
    let l_trigger = if input.pressure[0] > 0 {
        input.pressure[0]
    } else if (b & (1 << 9)) != 0 {
        255
    } else {
        0
    };
    let r_trigger = if input.pressure[1] > 0 {
        input.pressure[1]
    } else if (b & (1 << 10)) != 0 {
        255
    } else {
        0
    };
    ControllerInput {
        buttons,
        l_trigger,
        r_trigger,
        stick_x: axis_to_u8(input.axes[0], false),
        stick_y: axis_to_u8(input.axes[1], true),
        stick2_x: 128,
        stick2_y: 128,
    }
}

/// Loads a Dreamcast binary from raw bytes (`Emulator::load` fallback).
///
/// # Errors
/// Returns an error if the bytes cannot be loaded into Dreamcast Main RAM.
pub fn load_bytes(bytes: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
    let id = identify_binary_bytes(bytes, "Dreamcast", DiscFormat::Bin);
    let power_on = power_on_from_start(start);
    let hdpacks_dir = start.data_dir().join("hdpacks").join(&id.id);
    let mut machine = Machine::new(power_on, build_backend(power_on));
    for idx in BASE_SETTINGS_COUNT..SETTINGS.len() {
        if let Some(&val) = start.settings().get(idx) {
            apply_extra_setting(&mut machine, idx, val, Some(&hdpacks_dir));
        }
    }
    machine.load_binary(bytes, id.clone())?;
    Ok(Box::new(DcConsole::spawn(machine, id, start, hdpacks_dir)))
}

/// Loads a Dreamcast disc image or binary from `path` (`Opens::Paths`).
///
/// # Errors
/// Returns an error if the path cannot be opened or identified.
pub fn load_path(path: &Path, start: &Start) -> Result<Box<dyn Console>, String> {
    let id = identify_path(path)?;
    let power_on = power_on_from_start(start);
    let mut machine = Machine::new(power_on, build_backend(power_on));
    if matches!(id.format, Some(DiscFormat::Elf | DiscFormat::Bin)) {
        let hdpacks_dir = start.data_dir().join("hdpacks").join(&id.id);
        for idx in BASE_SETTINGS_COUNT..SETTINGS.len() {
            if let Some(&val) = start.settings().get(idx) {
                apply_extra_setting(&mut machine, idx, val, Some(&hdpacks_dir));
            }
        }
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        machine.load_binary(&bytes, id.clone())?;
        Ok(Box::new(DcConsole::spawn(machine, id, start, hdpacks_dir)))
    } else {
        let disc_id = machine.load_disc_path(path)?;
        let hdpacks_dir = start.data_dir().join("hdpacks").join(&disc_id.id);
        for idx in BASE_SETTINGS_COUNT..SETTINGS.len() {
            if let Some(&val) = start.settings().get(idx) {
                apply_extra_setting(&mut machine, idx, val, Some(&hdpacks_dir));
            }
        }
        Ok(Box::new(DcConsole::spawn(machine, disc_id, start, hdpacks_dir)))
    }
}

struct GateState {
    running: bool,
    quit: bool,
    paused_ack: bool,
}

struct FrameInbox {
    ready: bool,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    #[cfg(unix)]
    new_buffers: Vec<SharedBufferExport>,
    #[cfg(unix)]
    pending_shared: Vec<SharedFrame>,
    #[cfg(unix)]
    released_ids: Vec<u32>,
    #[cfg(unix)]
    pending_dmabuf: Vec<DmabufFrame>,
    #[cfg(unix)]
    dmabuf_released_ids: Vec<u32>,
}

type MachineCommand = Box<dyn FnOnce(&mut Machine) + Send>;

struct SharedState {
    gate: Mutex<GateState>,
    cvar: Condvar,
    input: Mutex<[ControllerInput; PLAYERS]>,
    rumble: Mutex<[RumbleState; PLAYERS]>,
    frame: Mutex<FrameInbox>,
    sound_feed: Mutex<Option<SoundFeed>>,
    machine_cmd: Mutex<Option<MachineCommand>>,
    cmd_done: Condvar,
    dmabuf_enabled: AtomicBool,
    sharing_enabled: AtomicBool,
    waker: Waker,
}

/// Live (`Pace::Own`) Sega Dreamcast console adapter for `forge-app`,
/// `forge-c`, and `forge-libretro`.
pub struct DcConsole {
    identity: DiscIdentity,
    hdpacks_dir: PathBuf,
    frame_rate: f64,
    preferred_aspect: Option<f64>,
    last_size: (u32, u32),
    present_rgba: Vec<u8>,
    vmu_a_copy: Option<Vec<u8>>,
    vmu_b_copy: Option<Vec<u8>>,
    #[cfg(unix)]
    vk_sharing_ids: Option<([u8; 16], [u8; 16])>,
    #[cfg(unix)]
    sharing_probed: bool,
    #[cfg(unix)]
    dmabuf_probed: bool,
    #[cfg(unix)]
    held_shared_id: Option<u32>,
    #[cfg(unix)]
    dmabuf_in_flight: VecDeque<(u32, std::os::fd::OwnedFd)>,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl DcConsole {
    fn spawn(
        mut machine: Machine,
        identity: DiscIdentity,
        start: &Start,
        hdpacks_dir: PathBuf,
    ) -> Self {
        let frame_rate = machine.frame_rate();
        let preferred_aspect = machine.preferred_aspect();
        #[cfg(unix)]
        let vk_sharing_ids = machine
            .pvr
            .backend
            .as_any_mut()
            .downcast_mut::<VulkanPvrBackend>()
            .and_then(|vk| vk.sharing_ids());

        // Load persistent VMU flash images from forge-app cards storage.
        if let Ok(Some(bytes)) = start.card(0) {
            machine.maple.load_vmu_flash(MaplePort::A, &bytes);
        }
        if let Ok(Some(bytes)) = start.card(1) {
            machine.maple.load_vmu_flash(MaplePort::B, &bytes);
        }
        let vmu_a_copy = machine.maple.vmu_flash(MaplePort::A).map(|s| s.to_vec());
        let vmu_b_copy = machine.maple.vmu_flash(MaplePort::B).map(|s| s.to_vec());

        let shared = Arc::new(SharedState {
            gate: Mutex::new(GateState { running: true, quit: false, paused_ack: false }),
            cvar: Condvar::new(),
            input: Mutex::new([ControllerInput::default(); PLAYERS]),
            rumble: Mutex::new([RumbleState::default(); PLAYERS]),
            frame: Mutex::new(FrameInbox {
                ready: false,
                width: 640,
                height: 480,
                rgba: Vec::new(),
                #[cfg(unix)]
                new_buffers: Vec::new(),
                #[cfg(unix)]
                pending_shared: Vec::new(),
                #[cfg(unix)]
                released_ids: Vec::new(),
                #[cfg(unix)]
                pending_dmabuf: Vec::new(),
                #[cfg(unix)]
                dmabuf_released_ids: Vec::new(),
            }),
            sound_feed: Mutex::new(None),
            machine_cmd: Mutex::new(None),
            cmd_done: Condvar::new(),
            dmabuf_enabled: AtomicBool::new(false),
            sharing_enabled: AtomicBool::new(false),
            waker: start.waker().clone(),
        });

        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("dcemu-core".into())
            .spawn(move || worker_loop(machine, worker_shared))
            .expect("failed to spawn dcemu-core worker thread");

        Self {
            identity,
            hdpacks_dir,
            frame_rate,
            preferred_aspect,
            last_size: (640, 480),
            present_rgba: Vec::new(),
            vmu_a_copy,
            vmu_b_copy,
            #[cfg(unix)]
            vk_sharing_ids,
            #[cfg(unix)]
            sharing_probed: false,
            #[cfg(unix)]
            dmabuf_probed: false,
            #[cfg(unix)]
            held_shared_id: None,
            #[cfg(unix)]
            dmabuf_in_flight: VecDeque::new(),
            shared,
            worker: Some(worker),
        }
    }

    fn with_machine<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Machine) -> R + Send + 'static,
    ) -> R {
        let out: Arc<Mutex<Option<R>>> = Arc::new(Mutex::new(None));
        let out_clone = Arc::clone(&out);
        let boxed: Box<dyn FnOnce(&mut Machine) + Send> = Box::new(move |m| {
            let r = f(m);
            *out_clone.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        });
        {
            let mut slot = self.shared.machine_cmd.lock().unwrap_or_else(PoisonError::into_inner);
            *slot = Some(boxed);
            self.shared.cvar.notify_all();
            while slot.is_some() {
                slot = self.shared.cmd_done.wait(slot).unwrap_or_else(PoisonError::into_inner);
            }
        }
        let mut guard = out.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take().expect("worker command completed without result")
    }
}

impl Drop for DcConsole {
    fn drop(&mut self) {
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
            gate.quit = true;
            gate.running = false;
            self.shared.cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(mut machine: Machine, shared: Arc<SharedState>) {
    let mut frame_buf = PvrFrame::default();
    let mut audio_buf = Vec::with_capacity(2048);
    let mut next_deadline = Instant::now();

    loop {
        // Handle synchronous host commands (save/load/reset/memory/settings).
        {
            let mut cmd_slot = shared.machine_cmd.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(cmd) = cmd_slot.take() {
                cmd(&mut machine);
                shared.cmd_done.notify_all();
            }
        }

        let running = {
            let mut gate = shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
            if gate.quit {
                break;
            }
            if !gate.running {
                gate.paused_ack = true;
                let has_cmd =
                    shared.machine_cmd.lock().unwrap_or_else(PoisonError::into_inner).is_some();
                if has_cmd {
                    continue;
                }
                gate = shared.cvar.wait(gate).unwrap_or_else(PoisonError::into_inner);
                next_deadline = Instant::now();
                if gate.quit {
                    break;
                }
            }
            gate.paused_ack = !gate.running;
            gate.running
        };
        if !running {
            continue;
        }

        // Apply latest controller inputs.
        {
            let inputs = *shared.input.lock().unwrap_or_else(PoisonError::into_inner);
            machine.set_controller(MaplePort::A, inputs[0]);
            machine.set_controller(MaplePort::B, inputs[1]);
            machine.set_controller(MaplePort::C, inputs[2]);
            machine.set_controller(MaplePort::D, inputs[3]);
        }

        // Step one full Dreamcast video frame.
        machine.run_frame();

        // Publish rumble state.
        {
            let mut r = shared.rumble.lock().unwrap_or_else(PoisonError::into_inner);
            r[0] = machine.rumble(MaplePort::A);
            r[1] = machine.rumble(MaplePort::B);
            r[2] = machine.rumble(MaplePort::C);
            r[3] = machine.rumble(MaplePort::D);
        }

        // Push audio to SoundFeed when connected.
        audio_buf.clear();
        machine.drain_audio(&mut audio_buf);
        if !audio_buf.is_empty()
            && let Some(feed) =
                shared.sound_feed.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
        {
            feed.push(&audio_buf);
        }

        // Publish display frame (DMA-BUF / SharedBuffer on Unix when enabled and
        // no CPU-side VMU LCD overlay needs compositing; else RGBA CPU copy).
        let needs_cpu_overlay =
            machine.extras.vmu_overlay.as_ref().is_some_and(|overlay| overlay.enabled());
        let mut used_shared = false;
        #[cfg(unix)]
        if !needs_cpu_overlay {
            if shared.dmabuf_enabled.load(Ordering::Acquire) {
                let released = {
                    let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                    std::mem::take(&mut f.dmabuf_released_ids)
                };
                if let Some(vk) =
                    machine.pvr.backend.as_any_mut().downcast_mut::<VulkanPvrBackend>()
                {
                    if !vk.has_3d_frame() {
                        let _ = vk.upload_2d_vram_display(&machine.pvr.vram);
                    }
                    if let Ok(Some(dmabuf)) = vk.present_dmabuf(released) {
                        let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                        f.pending_dmabuf.push(dmabuf);
                        used_shared = true;
                    }
                }
            } else if shared.sharing_enabled.load(Ordering::Acquire) {
                let released = {
                    let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                    std::mem::take(&mut f.released_ids)
                };
                if let Some(vk) =
                    machine.pvr.backend.as_any_mut().downcast_mut::<VulkanPvrBackend>()
                {
                    if !vk.has_3d_frame() {
                        let _ = vk.upload_2d_vram_display(&machine.pvr.vram);
                    }
                    if let Ok(Some(present)) = vk.present_shared(released) {
                        let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                        f.new_buffers.extend(present.new_buffers);
                        f.pending_shared.push(present.frame);
                        used_shared = true;
                    }
                }
            }
        }
        let _ = needs_cpu_overlay;
        if !used_shared {
            machine.capture_frame(&mut frame_buf);
            let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
            f.width = frame_buf.width;
            f.height = frame_buf.height;
            std::mem::swap(&mut f.rgba, &mut frame_buf.rgba);
            f.ready = true;
        }
        shared.waker.wake();

        // Wall-clock pacing fallback (audio pacing integrates via SoundFeed::on_drained).
        let frame_dur = Duration::from_secs_f64(1.0 / machine.frame_rate());
        next_deadline += frame_dur;
        let now = Instant::now();
        if next_deadline > now {
            thread::sleep(next_deadline - now);
        } else if now - next_deadline > frame_dur * 2 {
            next_deadline = now;
        }
    }
}

impl Console for DcConsole {
    fn data(&self) -> Vec<u8> {
        self.identity.id.as_bytes().to_vec()
    }

    fn game_id(&self) -> Option<String> {
        Some(self.identity.id.clone())
    }

    fn title(&self) -> Option<String> {
        (!self.identity.title.is_empty()).then(|| self.identity.title.clone())
    }

    fn about(&self) -> (&'static str, String) {
        if !self.identity.product_number.is_empty() {
            ("Serial", self.identity.product_number.clone())
        } else {
            let short = self.identity.id.len().min(12);
            ("Dream", self.identity.id[..short].to_owned())
        }
    }

    fn axes(&self) -> &'static [Axis] {
        &AXES
    }

    fn analog(&self) -> &'static [usize] {
        &ANALOG
    }

    fn rumbles(&self) -> bool {
        true
    }

    fn motors(&self, player: usize) -> [f32; 2] {
        let r = self.shared.rumble.lock().unwrap_or_else(PoisonError::into_inner);
        let state = r.get(player).copied().unwrap_or_default();
        [state.low, state.high]
    }

    fn plug(&mut self, player: usize, plugged: bool) {
        let port = match player {
            0 => MaplePort::A,
            1 => MaplePort::B,
            2 => MaplePort::C,
            3 => MaplePort::D,
            _ => return,
        };
        self.with_machine(move |m| m.maple.set_plugged(port, plugged));
    }

    fn pace(&self) -> Pace {
        Pace::Own
    }

    fn run(&mut self, running: bool) {
        let mut gate = self.shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.running = running;
        self.shared.cvar.notify_all();
    }

    fn sound_feed(&mut self, feed: SoundFeed) {
        *self.shared.sound_feed.lock().unwrap_or_else(PoisonError::into_inner) = Some(feed);
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let mut dst = self.shared.input.lock().unwrap_or_else(PoisonError::into_inner);
        for (slot, &inp) in dst.iter_mut().zip(input.iter()) {
            *slot = input_to_controller(inp);
        }
        Ok(())
    }

    fn reset(&mut self) -> bool {
        self.with_machine(|m| m.reset());
        true
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        #[cfg(unix)]
        if screen.accepts_dmabuf() && !self.dmabuf_probed {
            self.dmabuf_probed = true;
            if self.vk_sharing_ids.is_some() {
                self.shared.dmabuf_enabled.store(true, Ordering::Release);
            }
        }
        #[cfg(unix)]
        if let Some(app) = screen.sharing()
            && !self.sharing_probed
            && !self.shared.dmabuf_enabled.load(Ordering::Acquire)
        {
            self.sharing_probed = true;
            if let Some((dev, drv)) = self.vk_sharing_ids
                && app.accepts(dev, drv)
            {
                self.shared.sharing_enabled.store(true, Ordering::Release);
            }
        }

        #[cfg(unix)]
        let (new_bufs, shared_q, dmabuf_q, shown_cpu) = {
            let mut f = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
            let new_bufs = std::mem::take(&mut f.new_buffers);
            let shared_q = std::mem::take(&mut f.pending_shared);
            let dmabuf_q = std::mem::take(&mut f.pending_dmabuf);
            let shown_cpu = if !f.ready {
                None
            } else {
                let sz = (f.width, f.height);
                std::mem::swap(&mut f.rgba, &mut self.present_rgba);
                f.ready = false;
                Some(sz)
            };
            (new_bufs, shared_q, dmabuf_q, shown_cpu)
        };
        #[cfg(not(unix))]
        let shown_cpu = {
            let mut f = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
            if !f.ready {
                None
            } else {
                let sz = (f.width, f.height);
                std::mem::swap(&mut f.rgba, &mut self.present_rgba);
                f.ready = false;
                Some(sz)
            }
        };

        #[cfg(unix)]
        if !dmabuf_q.is_empty() && screen.accepts_dmabuf() {
            let async_ring = screen.accepts_dmabuf_ring();
            let mut released = Vec::new();
            for pic in dmabuf_q {
                let dmabuf_pic = DmabufPicture {
                    fd: pic.fd.as_raw_fd(),
                    size: pic.size,
                    offset: pic.offset,
                    stride: pic.stride,
                    drm_format: DRM_FORMAT_ABGR8888,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                };
                let ok = if async_ring {
                    let res = screen.dmabuf_push(u64::from(pic.id), dmabuf_pic);
                    if res.is_ok() {
                        self.last_size = pic.size;
                        self.dmabuf_in_flight.push_back((pic.id, pic.fd));
                        while self.dmabuf_in_flight.len() > 2 {
                            if let Some((old_id, _)) = self.dmabuf_in_flight.pop_front() {
                                screen.dmabuf_wait(u64::from(old_id));
                                released.push(old_id);
                            }
                        }
                    } else {
                        released.push(pic.id);
                    }
                    res
                } else {
                    let res = screen.dmabuf(dmabuf_pic);
                    if res.is_ok() {
                        self.last_size = pic.size;
                    }
                    released.push(pic.id);
                    res
                };
                if ok.is_err() {
                    self.shared.dmabuf_enabled.store(false, Ordering::Release);
                    break;
                }
            }
            if !released.is_empty() {
                let mut f = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                f.dmabuf_released_ids.extend(released);
            }
        }

        #[cfg(unix)]
        if (!new_bufs.is_empty() || !shared_q.is_empty()) && screen.sharing().is_some() {
            let mut ok = Ok(());
            if !new_bufs.is_empty() {
                let exported: Vec<SharedBuffer> = new_bufs
                    .into_iter()
                    .map(|b| SharedBuffer {
                        id: b.id,
                        memory: b.memory,
                        allocation: b.allocation,
                        size: b.size,
                        dedicated: b.dedicated,
                        ready: b.ready,
                        released: b.released,
                    })
                    .collect();
                self.held_shared_id = None;
                ok = screen.share(exported);
            }
            if ok.is_ok() {
                let mut released = Vec::new();
                for pic in shared_q {
                    let sp = SharedPicture {
                        id: pic.id,
                        size: pic.size,
                        offset: pic.offset,
                        stride: pic.stride,
                    };
                    if screen.shared(sp).is_ok() {
                        if let Some(old) = self.held_shared_id.replace(pic.id)
                            && old != pic.id
                        {
                            released.push(old);
                        }
                        self.last_size = pic.size;
                    } else {
                        self.shared.sharing_enabled.store(false, Ordering::Release);
                        break;
                    }
                }
                if !released.is_empty() {
                    let mut f = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                    f.released_ids.extend(released);
                }
            }
        }

        if let Some((w, h)) = shown_cpu {
            let needed = (w * h * 4) as usize;
            if w > 0 && h > 0 && self.present_rgba.len() >= needed {
                let dst = screen.pixels(w, h);
                if dst.len() == needed {
                    dst.copy_from_slice(&self.present_rgba[..needed]);
                }
                self.last_size = (w, h);
            }
        }
        Ok(())
    }

    fn square(&self) -> f64 {
        let (w, h) = self.last_size;
        if h == 0 { 4.0 / 3.0 } else { f64::from(w) / f64::from(h) }
    }

    fn preferred_shape(&self) -> Option<f64> {
        self.preferred_aspect
    }

    fn sound(&self) -> &[i16] {
        &[]
    }

    fn sound_rate(&self) -> f64 {
        f64::from(AUDIO_HZ)
    }

    fn frame_rate(&self) -> f64 {
        self.frame_rate
    }

    fn set(&mut self, setting: usize, value: i32) {
        if setting == SETTING_DISC_SPEED {
            let speed = if value == 1 { DiscSpeed::Fast } else { DiscSpeed::Console };
            self.with_machine(move |m| m.gdrom.set_speed(speed));
            return;
        }
        if matches!(
            setting,
            SETTING_RENDER_SCALE
                | SETTING_FXAA
                | SETTING_ANISOTROPY
                | SETTING_TEXTURE_FILTER
                | SETTING_DEINTERLACE
        ) {
            self.with_machine(move |m| {
                let mut cfg = m.power_on.render;
                match setting {
                    SETTING_RENDER_SCALE => {
                        cfg.render_scale = match value {
                            1 => 2,
                            2 => 3,
                            3 => 4,
                            4 => 6,
                            5 => 8,
                            _ => 1,
                        };
                    }
                    SETTING_FXAA => cfg.fxaa = value != 0,
                    SETTING_ANISOTROPY => {
                        cfg.anisotropy = match value {
                            1 => 2,
                            2 => 4,
                            3 => 8,
                            4 => 16,
                            _ => 1,
                        };
                    }
                    SETTING_TEXTURE_FILTER => {
                        cfg.texture_filter = match value {
                            1 => TextureFilter::Bilinear,
                            2 => TextureFilter::Nearest,
                            _ => TextureFilter::Native,
                        };
                    }
                    SETTING_DEINTERLACE => {
                        cfg.deinterlace = match value {
                            1 => DeinterlaceMode::Blend,
                            2 => DeinterlaceMode::Weave,
                            _ => DeinterlaceMode::Bob,
                        };
                    }
                    _ => {}
                }
                m.set_render_config(cfg);
            });
            return;
        }
        if setting >= BASE_SETTINGS_COUNT {
            let hdpacks_dir = self.hdpacks_dir.clone();
            self.preferred_aspect = self.with_machine(move |m| {
                apply_extra_setting(m, setting, value, Some(&hdpacks_dir));
                m.preferred_aspect()
            });
        }
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.with_machine(|m| m.save_state()))
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let owned = data.to_vec();
        self.with_machine(move |m| m.load_state(&owned))
    }

    fn battery(&self) -> Option<&[u8]> {
        None
    }

    fn card(&self, port: usize) -> Option<&[u8]> {
        match port {
            0 => self.vmu_a_copy.as_deref(),
            1 => self.vmu_b_copy.as_deref(),
            _ => None,
        }
    }

    fn memory(&self) -> &'static [Memory] {
        &MEMORY
    }

    fn read_memory(&mut self, region: usize, address: u64, buf: &mut [u8]) -> Result<(), String> {
        let len = buf.len();
        let data = self.with_machine(move |m| -> Result<Vec<u8>, String> {
            let slice: &[u8] = match region {
                0 => &m.ram,
                1 => &m.pvr.vram,
                2 => &m.aica.wave_ram,
                3 => &m.holly.flash,
                4 => m.bios.rom(),
                _ => return Err(format!("unknown memory region {region}")),
            };
            let start = usize::try_from(address).map_err(|_| "address out of range".to_owned())?;
            let end = start.checked_add(len).ok_or_else(|| "length overflow".to_owned())?;
            if end > slice.len() {
                return Err("read exceeds memory region bounds".into());
            }
            Ok(slice[start..end].to_vec())
        })?;
        buf.copy_from_slice(&data);
        Ok(())
    }

    fn write_memory(&mut self, region: usize, address: u64, data: &[u8]) -> Result<(), String> {
        let owned = data.to_vec();
        self.with_machine(move |m| -> Result<(), String> {
            let slice: &mut [u8] = match region {
                0 => &mut m.ram,
                1 => &mut m.pvr.vram,
                2 => &mut m.aica.wave_ram,
                3 => &mut m.holly.flash,
                4 => return Err("bios_rom is read-only".into()),
                _ => return Err(format!("unknown memory region {region}")),
            };
            let start = usize::try_from(address).map_err(|_| "address out of range".to_owned())?;
            let end = start.checked_add(owned.len()).ok_or_else(|| "length overflow".to_owned())?;
            if end > slice.len() {
                return Err("write exceeds memory region bounds".into());
            }
            slice[start..end].copy_from_slice(&owned);
            Ok(())
        })
    }

    fn turn_off(&mut self) {
        // Snapshot persistent VMU flash images before shutting down.
        let (a, b) = self.with_machine(|m| {
            (
                m.maple.vmu_flash(MaplePort::A).map(|s| s.to_vec()),
                m.maple.vmu_flash(MaplePort::B).map(|s| s.to_vec()),
            )
        });
        self.vmu_a_copy = a;
        self.vmu_b_copy = b;
        let _ = VMU_FLASH_SIZE;
        let _ = setting_index_by_name;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_buttons_are_valid() {
        assert_eq!(SETTINGS[SETTING_GPU].name, "gpu");
        assert_eq!(SETTINGS[SETTING_PORT_A_VMU].default, 1);
        assert_eq!(SETTINGS[SETTING_PORT_B_VMU].default, 0);
        // Every default-built extra must default to 0 (Off).
        for s in &SETTINGS[BASE_SETTINGS_COUNT..] {
            assert_eq!(s.default, 0, "extra setting {} must default to Off", s.name);
        }
        assert_eq!(BUTTONS.len(), 11);
    }
}
