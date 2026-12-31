//! Sega Dreamcast standalone app and `forge-app` live core (`Pace::Own`)
//! adapter.
//!
//! Exposes [`EMULATOR`], [`CORE`], [`ASSETS`], [`DESKTOP`], [`load_path`], and
//! [`identify_for_c`] so the standalone binary (`src/main.rs`), the `forge-c`
//! shared library (`apps/dcemu-core`), the libretro dual-export library
//! (`apps/dcemu-libretro`), and multi-core front ends share one implementation.
#![cfg_attr(
    not(any(target_os = "macos", all(target_os = "android", feature = "activity"))),
    forbid(unsafe_code)
)]
#![cfg_attr(target_os = "macos", deny(unsafe_code))]

#[cfg(unix)]
use std::collections::VecDeque;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, PoisonError};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

/// Cap on wall-clock pace catch-up debt (one quarter of a frame).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PACE_DEBT_DIVISOR: u32 = 4;
/// Minimum queued stereo-frame watermark for `SoundFeed` audio-clock pacing
/// (~45 ms at 44.1 kHz, absorbing single-frame GPU/CPU spikes without underrun).
#[cfg(not(target_arch = "wasm32"))]
const AUDIO_PACE_MIN_TARGET: usize = 2000;
/// If the audio device has not drained for this long while queued >= target,
/// fall back to wall-clock pacing so a stalled sink never blocks emulation.
#[cfg(not(target_arch = "wasm32"))]
const AUDIO_DRAIN_STALE_TIMEOUT: Duration = Duration::from_millis(250);

use dc_bus::clock::AUDIO_HZ;
use dc_bus::config::{
    Broadcast, CableType, CpuMode, DeinterlaceMode, DiscSpeed, GpuMode, Language, PowerOn,
    PvrRenderConfig, Region, TextureFilter,
};
use dc_bus::map::{AICA_RAM_SIZE, BIOS_SIZE, FLASH_SIZE, MAIN_RAM_SIZE, VRAM_SIZE};
#[cfg(not(target_arch = "wasm32"))]
use dc_bus::traits::RumbleState;
use dc_bus::traits::{
    BiosInterface, ControllerInput, DiscFormat, DiscIdentity, GdromDrive, MapleBusInterface,
    MaplePort, PvrBackend, PvrFrame, VMU_FLASH_SIZE, controller_buttons,
};
use dc_core::identify::{identify_binary_bytes, identify_path};
use dc_core::{
    KeyboardInput, LightGunInput, Machine, PortDeviceKind, mouse_buttons, read_opened_bytes,
};
#[cfg(feature = "hdpacks")]
use dc_hdpacks::HdPacks;
use dc_pvr::SoftwarePvrBackend;
#[cfg(target_arch = "wasm32")]
use dc_pvr_packet::{PVR2_FORMAT, PacketPvrBackend};
#[cfg(not(target_arch = "wasm32"))]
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
    Axis, Button, Console, Core, Emulator, Input, Memory, Opens, PLAYERS, Pace, Pointer, Setting,
    Start, Values,
};
#[cfg(not(target_arch = "wasm32"))]
use forge_app::standalone::{SoundFeed, Waker};

/// Embedded brand-free Dreamcast controller diagram SVG.
#[cfg(not(target_arch = "wasm32"))]
const CONTROLLER_SVG: &str = include_str!("../../../assets/controller/dcemu-controller.svg");
/// Embedded Dreamcast controller hotspot layout TOML.
#[cfg(not(target_arch = "wasm32"))]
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
/// Setting index: video cable type (`Auto`, `VGA (480p)`, `RGB`, `Composite`).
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
/// Setting index: Port A peripheral device (`Controller`, `Light Gun`, `Keyboard`, `Mouse`).
pub const SETTING_PORT_A_DEVICE: usize = 14;
/// Setting index: Port B peripheral device (`Controller`, `Light Gun`, `Keyboard`, `Mouse`).
pub const SETTING_PORT_B_DEVICE: usize = 15;

/// Base setting count before optional extras.
const BASE_SETTINGS_COUNT: usize = 16;

/// Canonical `forge-app` key names forwarded to Maple Keyboard mode (`Console::keys`).
/// Excludes `F1` / `Escape` so the app menu shortcut stays clean.
const KEYBOARD_KEYS: &[&str] = &[
    "KeyA",
    "KeyB",
    "KeyC",
    "KeyD",
    "KeyE",
    "KeyF",
    "KeyG",
    "KeyH",
    "KeyI",
    "KeyJ",
    "KeyK",
    "KeyL",
    "KeyM",
    "KeyN",
    "KeyO",
    "KeyP",
    "KeyQ",
    "KeyR",
    "KeyS",
    "KeyT",
    "KeyU",
    "KeyV",
    "KeyW",
    "KeyX",
    "KeyY",
    "KeyZ",
    "Digit1",
    "Digit2",
    "Digit3",
    "Digit4",
    "Digit5",
    "Digit6",
    "Digit7",
    "Digit8",
    "Digit9",
    "Digit0",
    "Enter",
    "Backspace",
    "Space",
    "Minus",
    "Equal",
    "BracketLeft",
    "BracketRight",
    "Backslash",
    "Semicolon",
    "Quote",
    "Backquote",
    "Comma",
    "Period",
    "Slash",
    "Insert",
    "Home",
    "PageUp",
    "Delete",
    "End",
    "PageDown",
    "ArrowRight",
    "ArrowLeft",
    "ArrowDown",
    "ArrowUp",
    "NumpadDivide",
    "NumpadMultiply",
    "NumpadSubtract",
    "NumpadAdd",
    "NumpadEnter",
    "Numpad1",
    "Numpad2",
    "Numpad3",
    "Numpad4",
    "Numpad5",
    "Numpad6",
    "Numpad7",
    "Numpad8",
    "Numpad9",
    "Numpad0",
    "NumpadDecimal",
    "ControlLeft",
    "ShiftLeft",
    "AltLeft",
    "ControlRight",
    "ShiftRight",
    "AltRight",
];

/// Dreamcast USB HID scancodes matching [`KEYBOARD_KEYS`] indices `0..76`
/// (indices `76..82` are modifier bits in `KeyboardInput::modifiers`).
const KEYBOARD_HID_CODES: [u8; 76] = [
    0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x12, 0x13,
    0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, // KeyA..KeyZ
    0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, // Digit1..Digit0
    0x28, 0x2A, 0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x49, 0x4A,
    0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, // nav + arrows
    0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F, 0x60, 0x61, 0x62, 0x63,
];

/// Modifier bitmasks matching [`KEYBOARD_KEYS`] indices `76..82`.
const KEYBOARD_MOD_BITS: [u8; 6] = [
    1 << 0, // ControlLeft
    1 << 1, // ShiftLeft
    1 << 2, // AltLeft
    1 << 4, // ControlRight
    1 << 5, // ShiftRight
    1 << 6, // AltRight
];

fn port_device_from_setting(val: i32) -> PortDeviceKind {
    match val {
        1 => PortDeviceKind::LightGun,
        2 => PortDeviceKind::Keyboard,
        3 => PortDeviceKind::Mouse,
        _ => PortDeviceKind::Controller,
    }
}

fn held_keys_to_maple(held: u128) -> KeyboardInput {
    let mut kb = KeyboardInput::default();
    let mut slot = 0usize;
    for (idx, &code) in KEYBOARD_HID_CODES.iter().enumerate() {
        if ((held >> idx) & 1) != 0 && slot < kb.keys.len() {
            kb.keys[slot] = code;
            slot += 1;
        }
    }
    for (i, &bit) in KEYBOARD_MOD_BITS.iter().enumerate() {
        if ((held >> (KEYBOARD_HID_CODES.len() + i)) & 1) != 0 {
            kb.modifiers |= bit;
        }
    }
    kb
}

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
        Values::Choice(&["Auto", "VGA (480p)", "RGB", "Composite"]),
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
    setting(
        "port_a_device",
        "Port A device",
        Values::Choice(&["Controller", "Light Gun", "Keyboard", "Mouse"]),
        0,
        false,
        true,
        true,
    ),
    setting(
        "port_b_device",
        "Port B device",
        Values::Choice(&["Controller", "Light Gun", "Keyboard", "Mouse"]),
        0,
        false,
        true,
        true,
    ),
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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

/// Android NativeActivity entry point.
#[cfg(all(target_os = "android", feature = "activity"))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub fn android_main(app: forge_app::standalone::AndroidApp) {
    forge_app::standalone::android_main_with_paths(&EMULATOR, load_path, app);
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
        1 => CableType::Vga,
        2 => CableType::Rgb,
        3 => CableType::Composite,
        _ => CableType::Auto,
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

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(target_arch = "wasm32")]
fn build_backend(power_on: PowerOn) -> Box<dyn PvrBackend> {
    match power_on.gpu {
        GpuMode::Software => Box::new(SoftwarePvrBackend::new()),
        GpuMode::Vulkan | GpuMode::Automatic => Box::new(PacketPvrBackend::new(power_on.render)),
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
    Ok(Box::new(DcConsole::spawn(machine, id, start, hdpacks_dir, false)))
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
        let bytes = read_opened_bytes(path, 32 * 1024 * 1024)?;
        machine.load_binary(&bytes, id.clone())?;
        Ok(Box::new(DcConsole::spawn(machine, id, start, hdpacks_dir, false)))
    } else {
        let disc_id = machine.load_disc_opened(path)?;
        let hdpacks_dir = start.data_dir().join("hdpacks").join(&disc_id.id);
        for idx in BASE_SETTINGS_COUNT..SETTINGS.len() {
            if let Some(&val) = start.settings().get(idx) {
                apply_extra_setting(&mut machine, idx, val, Some(&hdpacks_dir));
            }
        }
        Ok(Box::new(DcConsole::spawn(machine, disc_id, start, hdpacks_dir, true)))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct GateState {
    running: bool,
    quit: bool,
    paused_ack: bool,
    pending_cmd: Option<MachineCommand>,
    cmd_running: bool,
}

#[cfg(not(target_arch = "wasm32"))]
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
    /// The newest picture that the system shows from where it is.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    picture: Option<forge_app::gpu_picture::Frame>,
}

#[cfg(not(target_arch = "wasm32"))]
type MachineCommand = Box<dyn FnOnce(&mut Machine) + Send>;

#[derive(Clone, Copy, Debug, Default)]
struct PendingMouse {
    buttons: u8,
    dx: i16,
    dy: i16,
    dz: i16,
}

#[cfg(not(target_arch = "wasm32"))]
struct SharedState {
    gate: Mutex<GateState>,
    cvar: Condvar,
    cmd_done: Condvar,
    input: Mutex<[ControllerInput; PLAYERS]>,
    lightgun: Mutex<LightGunInput>,
    keyboard: Mutex<KeyboardInput>,
    mouse: Mutex<PendingMouse>,
    rumble: Mutex<[RumbleState; PLAYERS]>,
    frame: Mutex<FrameInbox>,
    sound_feed: Mutex<Option<SoundFeed>>,
    sound_feed_dirty: AtomicBool,
    audio_drained_at: AtomicU64,
    #[cfg_attr(not(unix), allow(dead_code))]
    dmabuf_enabled: AtomicBool,
    #[cfg_attr(not(unix), allow(dead_code))]
    sharing_enabled: AtomicBool,
    /// Whether the renderer can make them.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    can_show_pictures: AtomicBool,
    /// Whether the screen takes them.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures_wanted: AtomicBool,
    waker: Waker,
}

/// Live (`Pace::Own`) Sega Dreamcast console adapter for `forge-app`,
/// `forge-c`, and `forge-libretro`.
#[cfg(not(target_arch = "wasm32"))]
pub struct DcConsole {
    identity: DiscIdentity,
    is_disc: bool,
    hdpacks_dir: PathBuf,
    frame_rate: f64,
    preferred_aspect: Option<f64>,
    last_size: (u32, u32),
    port_devices: [PortDeviceKind; 2],
    last_mouse_dot: Option<(i32, i32)>,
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
    dmabuf_in_flight: VecDeque<(u32, Arc<std::os::fd::OwnedFd>)>,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: forge_app::gpu_picture::GpuPictures,
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DcConsole {
    fn spawn(
        mut machine: Machine,
        identity: DiscIdentity,
        start: &Start,
        hdpacks_dir: PathBuf,
        is_disc: bool,
    ) -> Self {
        let port_a_dev = port_device_from_setting(
            start.settings().get(SETTING_PORT_A_DEVICE).copied().unwrap_or(0),
        );
        let port_b_dev = port_device_from_setting(
            start.settings().get(SETTING_PORT_B_DEVICE).copied().unwrap_or(0),
        );
        machine.set_device_kind(MaplePort::A, port_a_dev);
        if port_b_dev != PortDeviceKind::Controller {
            machine.set_device_kind(MaplePort::B, port_b_dev);
        }
        let frame_rate = machine.frame_rate();
        let preferred_aspect = machine.preferred_aspect();
        #[cfg(unix)]
        let vk_sharing_ids = machine
            .pvr
            .backend
            .as_any_mut()
            .downcast_mut::<VulkanPvrBackend>()
            .and_then(|vk| vk.sharing_ids());
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let can_show_pictures = machine
            .pvr
            .backend
            .as_any_mut()
            .downcast_mut::<VulkanPvrBackend>()
            .is_some_and(|vk| vk.shows_pictures());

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
            gate: Mutex::new(GateState {
                running: true,
                quit: false,
                paused_ack: false,
                pending_cmd: None,
                cmd_running: false,
            }),
            cvar: Condvar::new(),
            cmd_done: Condvar::new(),
            input: Mutex::new([ControllerInput::default(); PLAYERS]),
            lightgun: Mutex::new(LightGunInput::default()),
            keyboard: Mutex::new(KeyboardInput::default()),
            mouse: Mutex::new(PendingMouse::default()),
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
                #[cfg(any(target_os = "android", target_os = "macos"))]
                picture: None,
            }),
            sound_feed: Mutex::new(None),
            sound_feed_dirty: AtomicBool::new(false),
            audio_drained_at: AtomicU64::new(0),
            dmabuf_enabled: AtomicBool::new(false),
            sharing_enabled: AtomicBool::new(false),
            #[cfg(any(target_os = "android", target_os = "macos"))]
            can_show_pictures: AtomicBool::new(can_show_pictures),
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures_wanted: AtomicBool::new(false),
            waker: start.waker().clone(),
        });

        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("dcemu-core".into())
            .spawn(move || worker_loop(machine, worker_shared))
            .expect("failed to spawn dcemu-core worker thread");

        Self {
            identity,
            is_disc,
            hdpacks_dir,
            frame_rate,
            preferred_aspect,
            last_size: (640, 480),
            port_devices: [port_a_dev, port_b_dev],
            last_mouse_dot: None,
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
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures: forge_app::gpu_picture::GpuPictures::default(),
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
            let mut gate = self.shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
            while (gate.pending_cmd.is_some() || gate.cmd_running) && !gate.quit {
                gate = self.shared.cmd_done.wait(gate).unwrap_or_else(PoisonError::into_inner);
            }
            if !gate.quit {
                gate.pending_cmd = Some(boxed);
                gate.cmd_running = true;
                self.shared.cvar.notify_all();
                while gate.cmd_running && !gate.quit {
                    gate = self.shared.cmd_done.wait(gate).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        let mut guard = out.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take().expect("worker command completed without result")
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DcConsole {
    fn drop(&mut self) {
        {
            let mut gate = self.shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
            gate.quit = true;
            gate.running = false;
            self.shared.cvar.notify_all();
            self.shared.cmd_done.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Computes the target queued stereo-frame watermark for `SoundFeed` audio-clock pacing.
#[cfg(not(target_arch = "wasm32"))]
fn audio_pace_target(period: usize, capacity: usize, samples_per_frame: usize) -> usize {
    if capacity == 0 {
        return 0;
    }
    let desired =
        period.saturating_add(samples_per_frame.saturating_mul(2)).max(AUDIO_PACE_MIN_TARGET);
    let ceiling = capacity.saturating_sub(samples_per_frame).max(period).min(capacity);
    desired.min(ceiling)
}

/// Smooth audio-clock frame scheduler matching `ps2emu`'s `FrameClock`: keeps
/// frames evenly spaced on wall time while gently nudging frame length within
/// `+/-0.5%` to track the live sound device's drain clock without underruns.
#[cfg(not(target_arch = "wasm32"))]
struct FrameClock {
    next: Instant,
    over: f64,
    filling: bool,
    show_after: Duration,
}

#[cfg(not(target_arch = "wasm32"))]
impl FrameClock {
    const MOST: f64 = 0.005;
    const SMOOTH: f64 = 0.05;

    const fn new(now: Instant) -> Self {
        Self { next: now, over: 0.0, filling: true, show_after: Duration::ZERO }
    }

    fn show_after(&mut self, work: Duration, frame: Duration) -> Duration {
        if self.filling {
            self.show_after = Duration::ZERO;
            return work;
        }
        self.show_after = self.show_after.mul_f64(0.99).max(work).min(frame.mul_f64(0.9));
        self.show_after
    }

    fn after_frame(
        &mut self,
        now: Instant,
        frame: Duration,
        queued: usize,
        since_drain: Duration,
        [period, target, samples_per_frame]: [usize; 3],
    ) -> Instant {
        let a_second = samples_per_frame as f64 / frame.as_secs_f64();
        let played = (since_drain.as_secs_f64() * a_second).min(period as f64);
        let over = queued as f64 - played + period as f64 / 2.0 - target as f64;
        self.filling =
            if self.filling { over < 0.0 } else { over < -(samples_per_frame as f64 * 1.25) };
        if self.filling {
            self.over = 0.0;
            self.show_after = Duration::ZERO;
            self.next = now;
            return now;
        }
        self.over += (over - self.over) * Self::SMOOTH;
        let change = (self.over / target.max(1) as f64 * 0.05).clamp(-Self::MOST, Self::MOST);
        self.next += frame.mul_f64(1.0 + change);
        if now.saturating_duration_since(self.next) > frame {
            self.next = now;
        }
        self.next
    }
}

/// Wall-clock deadline advance used when no live audio sink is draining.
#[cfg(not(target_arch = "wasm32"))]
fn advance_frame_deadline(
    next_deadline: &mut Instant,
    now: Instant,
    frame_duration: Duration,
) -> Option<Duration> {
    *next_deadline += frame_duration;
    if let Some(remaining) = next_deadline.checked_duration_since(now) {
        Some(remaining)
    } else {
        if now.saturating_duration_since(*next_deadline) > frame_duration / MAX_PACE_DEBT_DIVISOR {
            *next_deadline = now;
        }
        None
    }
}

/// Sleeps until `at`, waking immediately on pause, host command, or quit.
#[cfg(not(target_arch = "wasm32"))]
fn wait_until(shared: &SharedState, at: Instant) {
    let mut gate = shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
    while let Some(remaining) = at.checked_duration_since(Instant::now()) {
        if !gate.running || gate.quit || gate.pending_cmd.is_some() {
            return;
        }
        gate = shared.cvar.wait_timeout(gate, remaining).unwrap_or_else(PoisonError::into_inner).0;
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn worker_loop(mut machine: Machine, shared: Arc<SharedState>) {
    let mut frame_buf = PvrFrame::default();
    let mut audio_buf = Vec::with_capacity(2048);
    let mut cached_feed: Option<SoundFeed> = None;
    let started = Instant::now();
    let mut next_deadline = Instant::now();
    let mut clock = FrameClock::new(next_deadline);
    #[cfg(target_os = "android")]
    let mut hints = forge_app::android_perf::Stepped::default();

    loop {
        // Wait for running state and service synchronous host commands under the single `gate` mutex
        // so `with_machine` can never lose a wakeup between checking `pending_cmd` and `cvar.wait`.
        let mut waited = false;
        loop {
            let cmd = {
                let mut gate = shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some(cmd) = gate.pending_cmd.take() {
                        break Some(cmd);
                    }
                    if gate.quit {
                        if gate.cmd_running {
                            gate.cmd_running = false;
                            shared.cmd_done.notify_all();
                        }
                        return;
                    }
                    if !gate.running {
                        gate.paused_ack = true;
                        waited = true;
                        gate = shared.cvar.wait(gate).unwrap_or_else(PoisonError::into_inner);
                        continue;
                    }
                    gate.paused_ack = false;
                    break None;
                }
            };
            if let Some(cmd) = cmd {
                cmd(&mut machine);
                let mut gate = shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
                gate.cmd_running = false;
                shared.cmd_done.notify_all();
            } else {
                break;
            }
        }
        if waited {
            #[cfg(target_os = "android")]
            hints.rest();
            next_deadline = Instant::now();
            let at = started.elapsed().as_micros() as u64;
            shared.audio_drained_at.store(at, Ordering::Release);
            clock = FrameClock::new(next_deadline);
        }
        let frame_began = Instant::now();

        // Refresh cached SoundFeed and wire `on_drained` wakeup tracking.
        if shared.sound_feed_dirty.swap(false, Ordering::AcqRel) {
            cached_feed = shared.sound_feed.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(ref feed) = cached_feed {
                let shared_cb = Arc::clone(&shared);
                let drained_at = move || {
                    let at = started.elapsed().as_micros() as u64;
                    shared_cb.audio_drained_at.store(at, Ordering::Release);
                };
                drained_at();
                feed.on_drained(Arc::new(drained_at));
            }
        }

        // Apply latest controller, light gun, keyboard, and mouse inputs.
        {
            let inputs = *shared.input.lock().unwrap_or_else(PoisonError::into_inner);
            machine.set_controller(MaplePort::A, inputs[0]);
            machine.set_controller(MaplePort::B, inputs[1]);
            machine.set_controller(MaplePort::C, inputs[2]);
            machine.set_controller(MaplePort::D, inputs[3]);
            let gun = *shared.lightgun.lock().unwrap_or_else(PoisonError::into_inner);
            let kb = *shared.keyboard.lock().unwrap_or_else(PoisonError::into_inner);
            let mouse = {
                let mut m = shared.mouse.lock().unwrap_or_else(PoisonError::into_inner);
                let out = *m;
                m.dx = 0;
                m.dy = 0;
                m.dz = 0;
                out
            };
            for port in [MaplePort::A, MaplePort::B] {
                match machine.maple.device_kind(port) {
                    PortDeviceKind::LightGun => machine.set_lightgun(port, gun),
                    PortDeviceKind::Keyboard => machine.set_keyboard(port, kb),
                    PortDeviceKind::Mouse => {
                        machine.push_mouse_input(port, mouse.buttons, mouse.dx, mouse.dy, mouse.dz);
                    }
                    _ => {}
                }
            }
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

        // Drain audio immediately after `run_frame()` and BEFORE Vulkan display/present
        // so GPU fence waits never jitter audio delivery.
        audio_buf.clear();
        machine.drain_audio(&mut audio_buf);
        let pushed_stereo_frames = audio_buf.len() / 2;
        if !audio_buf.is_empty()
            && let Some(ref feed) = cached_feed
        {
            feed.push(&audio_buf);
        }

        // Render/stage display frame (DMA-BUF / SharedBuffer on Unix when enabled and
        // no CPU-side VMU LCD overlay needs compositing; else RGBA CPU copy). Publication
        // into `shared.frame` waits until after `clock.show_after` so polling hosts cannot
        // observe frames ahead of the smoothed presentation schedule.
        let needs_cpu_overlay =
            machine.extras.vmu_overlay.as_ref().is_some_and(|overlay| overlay.enabled());
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut used_shared = false;
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let mut staged_picture: Option<forge_app::gpu_picture::Frame> = None;
        #[cfg(unix)]
        let mut staged_dmabuf: Option<dc_pvr_vk::DmabufFrame> = None;
        #[cfg(unix)]
        let mut staged_shared: Option<dc_pvr_vk::SharedPresent> = None;
        let mut staged_cpu = false;
        #[cfg(any(target_os = "android", target_os = "macos"))]
        if !needs_cpu_overlay
            && shared.pictures_wanted.load(Ordering::Acquire)
            && let Some(vk) = machine.pvr.backend.as_any_mut().downcast_mut::<VulkanPvrBackend>()
        {
            if !vk.has_3d_frame() {
                let _ = vk.upload_2d_vram_display(&machine.pvr.vram);
            }
            match vk.present_picture() {
                Ok(picture) => {
                    used_shared = true;
                    staged_picture = picture;
                }
                Err(e) => {
                    log::warn!("pictures are copied from now on: {e}");
                    shared.can_show_pictures.store(false, Ordering::Release);
                    shared.pictures_wanted.store(false, Ordering::Release);
                }
            }
        }
        #[cfg(unix)]
        if !used_shared && !needs_cpu_overlay {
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
                    match vk.present_dmabuf(released) {
                        Ok(opt) => {
                            // `Ok(None)` means all ring slots are still held by the host;
                            // skip presenting this frame without flipping to CPU pixels.
                            used_shared = true;
                            staged_dmabuf = opt;
                        }
                        Err(e) => {
                            log::warn!(
                                "DMA-BUF zero-copy unavailable ({e}), falling back to memory"
                            );
                            shared.dmabuf_enabled.store(false, Ordering::Release);
                        }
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
                    match vk.present_shared(released) {
                        Ok(opt) => {
                            used_shared = true;
                            staged_shared = opt;
                        }
                        Err(e) => {
                            log::warn!(
                                "Vulkan shared memory unavailable ({e}), falling back to memory"
                            );
                            shared.sharing_enabled.store(false, Ordering::Release);
                        }
                    }
                }
            }
        }
        if !used_shared {
            let direct_vk = if !needs_cpu_overlay
                && let Some(vk) =
                    machine.pvr.backend.as_any_mut().downcast_mut::<VulkanPvrBackend>()
                && vk.has_3d_frame()
            {
                let (w, h) = vk.output_dimensions();
                let needed = (w as usize).saturating_mul(h as usize).saturating_mul(4);
                if needed > 0 {
                    frame_buf.rgba.resize(needed, 0);
                    match vk.read_frame_rgba_into(&mut frame_buf.rgba) {
                        Ok((rw, rh)) => {
                            frame_buf.width = rw;
                            frame_buf.height = rh;
                            true
                        }
                        Err(_) => false,
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if !direct_vk {
                machine.capture_frame(&mut frame_buf);
            }
            staged_cpu = true;
        }

        let frame_rate = machine.frame_rate().max(1.0);
        let frame_dur = Duration::from_secs_f64(1.0 / frame_rate);
        let samples_per_frame = (f64::from(AUDIO_HZ) / frame_rate).round().max(1.0) as usize;

        #[cfg(target_os = "android")]
        hints.frame(frame_began.elapsed(), frame_dur);
        // On a phone, waiting would take the time that a slow frame is made up for with.
        if !cfg!(target_os = "android") && cached_feed.is_some() {
            let show = frame_began + clock.show_after(frame_began.elapsed(), frame_dur);
            wait_until(&shared, show);
        }

        #[cfg(any(target_os = "android", target_os = "macos"))]
        if staged_picture.is_some() {
            shared.frame.lock().unwrap_or_else(PoisonError::into_inner).picture = staged_picture;
        }
        #[cfg(unix)]
        if let Some(dmabuf) = staged_dmabuf {
            shared.frame.lock().unwrap_or_else(PoisonError::into_inner).pending_dmabuf.push(dmabuf);
        }
        #[cfg(unix)]
        if let Some(present) = staged_shared {
            let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
            if !present.new_buffers.is_empty() {
                f.new_buffers = present.new_buffers;
                f.pending_shared.clear();
                f.released_ids.clear();
            }
            f.pending_shared.push(present.frame);
        }
        if staged_cpu {
            let mut f = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
            f.width = frame_buf.width;
            f.height = frame_buf.height;
            std::mem::swap(&mut f.rgba, &mut frame_buf.rgba);
            f.ready = true;
        }
        shared.waker.wake();

        // Pace against the live sound device's drain clock when connected; fall back
        // to interruptible wall-clock pacing when silent/headless/stalled.
        let audio_paced = if let Some(ref feed) = cached_feed
            && pushed_stereo_frames > 0
            && feed.capacity() > 0
        {
            let target = audio_pace_target(feed.period(), feed.capacity(), samples_per_frame);
            let now = Instant::now();
            let drained_at = shared.audio_drained_at.load(Ordering::Acquire);
            let since_drain =
                now.saturating_duration_since(started + Duration::from_micros(drained_at));
            if feed.queued() >= target && since_drain >= AUDIO_DRAIN_STALE_TIMEOUT {
                false
            } else {
                let sizes = [feed.period(), target, samples_per_frame];
                let start = clock.after_frame(now, frame_dur, feed.queued(), since_drain, sizes);
                wait_until(&shared, start);
                next_deadline = Instant::now();
                true
            }
        } else {
            false
        };

        if !audio_paced {
            let now = Instant::now();
            if advance_frame_deadline(&mut next_deadline, now, frame_dur).is_some() {
                wait_until(&shared, next_deadline);
                let gate = shared.gate.lock().unwrap_or_else(PoisonError::into_inner);
                if !gate.running || gate.quit || gate.pending_cmd.is_some() {
                    next_deadline = Instant::now();
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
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

    fn uses_mouse(&self) -> bool {
        self.port_devices
            .iter()
            .any(|&d| matches!(d, PortDeviceKind::LightGun | PortDeviceKind::Mouse))
    }

    fn controller(&self) -> Option<String> {
        (self.port_devices[0] == PortDeviceKind::LightGun).then(|| "gun".to_owned())
    }

    fn set_pointer(&mut self, pointer: Pointer) {
        let (w, h) = self.last_size;
        let (x, y, on_screen) = match pointer.dot {
            Some((px, py))
                if w > 0 && h > 0 && px >= 0 && py >= 0 && px < w as i32 && py < h as i32 =>
            {
                (
                    (px as f32 / w as f32).clamp(0.0, 1.0),
                    (py as f32 / h as f32).clamp(0.0, 1.0),
                    true,
                )
            }
            _ => (0.5, 0.5, false),
        };
        {
            let mut gun = self.shared.lightgun.lock().unwrap_or_else(PoisonError::into_inner);
            *gun = LightGunInput {
                x,
                y,
                on_screen: on_screen && !pointer.buttons[1],
                trigger: pointer.buttons[0],
                reload: pointer.buttons[1],
            };
        }
        let (dx, dy) = match (self.last_mouse_dot, pointer.dot) {
            (Some((lx, ly)), Some((px, py))) => {
                ((px - lx).clamp(-511, 511) as i16, (py - ly).clamp(-511, 511) as i16)
            }
            _ => (0, 0),
        };
        self.last_mouse_dot = pointer.dot;
        let mut btns = 0u8;
        if pointer.buttons[0] {
            btns |= mouse_buttons::LEFT;
        }
        if pointer.buttons[1] {
            btns |= mouse_buttons::RIGHT;
        }
        let mut m = self.shared.mouse.lock().unwrap_or_else(PoisonError::into_inner);
        m.buttons = btns;
        m.dx = m.dx.saturating_add(dx).clamp(-511, 511);
        m.dy = m.dy.saturating_add(dy).clamp(-511, 511);
    }

    fn keys(&self) -> &'static [&'static str] {
        KEYBOARD_KEYS
    }

    fn set_keys(&mut self, held: u128) {
        let kb = held_keys_to_maple(held);
        *self.shared.keyboard.lock().unwrap_or_else(PoisonError::into_inner) = kb;
    }

    fn changes_discs(&self) -> bool {
        self.is_disc
    }

    fn insert_disc_at(&mut self, path: &Path) -> Result<(), String> {
        if !self.is_disc {
            return Err("this game is not a disc image".into());
        }
        let owned = path.to_path_buf();
        let new_id = self.with_machine(move |m| m.swap_disc_path(&owned))?;
        self.identity = new_id;
        Ok(())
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
        self.shared.sound_feed_dirty.store(true, Ordering::Release);
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let mut dst = self.shared.input.lock().unwrap_or_else(PoisonError::into_inner);
        for (slot, &inp) in dst.iter_mut().zip(input.iter()) {
            *slot = input_to_controller(inp);
        }
        Ok(())
    }

    fn reset(&mut self) -> bool {
        self.with_machine(|m| {
            if let Err(err) = m.reboot() {
                log::error!("dcemu soft reset failed: {err}");
            }
        });
        true
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let pictures_wanted =
            self.shared.can_show_pictures.load(Ordering::Acquire) && self.pictures.wanted(screen);
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos"))))]
        let pictures_wanted = false;
        #[cfg(any(target_os = "android", target_os = "macos"))]
        self.shared.pictures_wanted.store(pictures_wanted, Ordering::Release);
        #[cfg(unix)]
        if screen.accepts_dmabuf() && !self.dmabuf_probed {
            self.dmabuf_probed = true;
            if self.vk_sharing_ids.is_some() {
                self.shared.dmabuf_enabled.store(true, Ordering::Release);
            }
        }
        #[cfg(unix)]
        if let Some(app) = screen.sharing()
            && !pictures_wanted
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

        #[cfg(any(target_os = "android", target_os = "macos"))]
        {
            let picture =
                self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner).picture.take();
            if let Some(picture) = picture {
                let size = picture.size;
                match self.pictures.show(screen, picture) {
                    Ok(()) => self.last_size = size,
                    Err(e) => log::warn!("pictures are copied from now on: {e}"),
                }
            }
        }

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
                #[cfg(unix)]
                if let Some(old_id) = self.held_shared_id.take() {
                    let mut f = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                    f.released_ids.push(old_id);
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
        if setting == SETTING_PORT_A_DEVICE || setting == SETTING_PORT_B_DEVICE {
            let kind = port_device_from_setting(value);
            let (idx, port) = if setting == SETTING_PORT_A_DEVICE {
                (0, MaplePort::A)
            } else {
                (1, MaplePort::B)
            };
            self.port_devices[idx] = kind;
            self.last_mouse_dot = None;
            self.with_machine(move |m| m.set_device_kind(port, kind));
            return;
        }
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

/// Stepped (`Pace::Step`) Sega Dreamcast console adapter for `wasm32` targets.
///
/// Runs synchronously on the caller's thread with zero host imports and emits
/// `"PVR2"` GPU command packets when the host advertises `"PVR2"` support.
#[cfg(target_arch = "wasm32")]
pub struct DcConsole {
    machine: Machine,
    identity: DiscIdentity,
    is_disc: bool,
    hdpacks_dir: PathBuf,
    last_size: (u32, u32),
    port_devices: [PortDeviceKind; 2],
    last_mouse_dot: Option<(i32, i32)>,
    lightgun: LightGunInput,
    keyboard: KeyboardInput,
    mouse: PendingMouse,
    frame: PvrFrame,
    sound: Vec<i16>,
    packet_buf: Vec<u8>,
    vmu_overlay_mode: u8,
}

#[cfg(target_arch = "wasm32")]
impl DcConsole {
    fn spawn(
        mut machine: Machine,
        identity: DiscIdentity,
        start: &Start,
        hdpacks_dir: PathBuf,
        is_disc: bool,
    ) -> Self {
        let port_a_dev = port_device_from_setting(
            start.settings().get(SETTING_PORT_A_DEVICE).copied().unwrap_or(0),
        );
        let port_b_dev = port_device_from_setting(
            start.settings().get(SETTING_PORT_B_DEVICE).copied().unwrap_or(0),
        );
        machine.set_device_kind(MaplePort::A, port_a_dev);
        if port_b_dev != PortDeviceKind::Controller {
            machine.set_device_kind(MaplePort::B, port_b_dev);
        }
        if let Ok(Some(bytes)) = start.card(0) {
            machine.maple.load_vmu_flash(MaplePort::A, &bytes);
        }
        if let Ok(Some(bytes)) = start.card(1) {
            machine.maple.load_vmu_flash(MaplePort::B, &bytes);
        }
        #[cfg(feature = "vmu_overlay")]
        let vmu_overlay_mode = setting_index_by_name(dc_vmu_overlay::SETTING_NAME)
            .and_then(|idx| start.settings().get(idx).copied())
            .map_or(0, |v| if (1..=4).contains(&v) { v as u8 } else { 0 });
        #[cfg(not(feature = "vmu_overlay"))]
        let vmu_overlay_mode = 0u8;
        let _ = VMU_FLASH_SIZE;
        Self {
            machine,
            identity,
            is_disc,
            hdpacks_dir,
            last_size: (640, 480),
            port_devices: [port_a_dev, port_b_dev],
            last_mouse_dot: None,
            lightgun: LightGunInput::default(),
            keyboard: KeyboardInput::default(),
            mouse: PendingMouse::default(),
            frame: PvrFrame::default(),
            sound: Vec::with_capacity(2048),
            packet_buf: Vec::new(),
            vmu_overlay_mode,
        }
    }
}

#[cfg(target_arch = "wasm32")]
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

    fn uses_mouse(&self) -> bool {
        self.port_devices
            .iter()
            .any(|&d| matches!(d, PortDeviceKind::LightGun | PortDeviceKind::Mouse))
    }

    fn controller(&self) -> Option<String> {
        (self.port_devices[0] == PortDeviceKind::LightGun).then(|| "gun".to_owned())
    }

    fn set_pointer(&mut self, pointer: Pointer) {
        let (w, h) = self.last_size;
        let (x, y, on_screen) = match pointer.dot {
            Some((px, py))
                if w > 0 && h > 0 && px >= 0 && py >= 0 && px < w as i32 && py < h as i32 =>
            {
                (
                    (px as f32 / w as f32).clamp(0.0, 1.0),
                    (py as f32 / h as f32).clamp(0.0, 1.0),
                    true,
                )
            }
            _ => (0.5, 0.5, false),
        };
        self.lightgun = LightGunInput {
            x,
            y,
            on_screen: on_screen && !pointer.buttons[1],
            trigger: pointer.buttons[0],
            reload: pointer.buttons[1],
        };
        let (dx, dy) = match (self.last_mouse_dot, pointer.dot) {
            (Some((lx, ly)), Some((px, py))) => {
                ((px - lx).clamp(-511, 511) as i16, (py - ly).clamp(-511, 511) as i16)
            }
            _ => (0, 0),
        };
        self.last_mouse_dot = pointer.dot;
        let mut btns = 0u8;
        if pointer.buttons[0] {
            btns |= mouse_buttons::LEFT;
        }
        if pointer.buttons[1] {
            btns |= mouse_buttons::RIGHT;
        }
        self.mouse.buttons = btns;
        self.mouse.dx = self.mouse.dx.saturating_add(dx).clamp(-511, 511);
        self.mouse.dy = self.mouse.dy.saturating_add(dy).clamp(-511, 511);
    }

    fn keys(&self) -> &'static [&'static str] {
        KEYBOARD_KEYS
    }

    fn set_keys(&mut self, held: u128) {
        self.keyboard = held_keys_to_maple(held);
    }

    fn changes_discs(&self) -> bool {
        self.is_disc
    }

    fn insert_disc_at(&mut self, path: &Path) -> Result<(), String> {
        if !self.is_disc {
            return Err("this game is not a disc image".into());
        }
        let new_id = self.machine.swap_disc_path(path)?;
        self.identity = new_id;
        Ok(())
    }

    fn rumbles(&self) -> bool {
        true
    }

    fn motors(&self, player: usize) -> [f32; 2] {
        let port = match player {
            0 => MaplePort::A,
            1 => MaplePort::B,
            2 => MaplePort::C,
            3 => MaplePort::D,
            _ => return [0.0, 0.0],
        };
        let state = self.machine.rumble(port);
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
        self.machine.maple.set_plugged(port, plugged);
    }

    fn pace(&self) -> Pace {
        Pace::Steps
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        self.machine.set_controller(MaplePort::A, input_to_controller(input[0]));
        self.machine.set_controller(MaplePort::B, input_to_controller(input[1]));
        self.machine.set_controller(MaplePort::C, input_to_controller(input[2]));
        self.machine.set_controller(MaplePort::D, input_to_controller(input[3]));
        let mouse = self.mouse;
        self.mouse.dx = 0;
        self.mouse.dy = 0;
        self.mouse.dz = 0;
        for port in [MaplePort::A, MaplePort::B] {
            match self.machine.maple.device_kind(port) {
                PortDeviceKind::LightGun => self.machine.set_lightgun(port, self.lightgun),
                PortDeviceKind::Keyboard => self.machine.set_keyboard(port, self.keyboard),
                PortDeviceKind::Mouse => {
                    self.machine.push_mouse_input(
                        port,
                        mouse.buttons,
                        mouse.dx,
                        mouse.dy,
                        mouse.dz,
                    );
                }
                _ => {}
            }
        }
        self.machine.run_frame();
        self.sound.clear();
        self.machine.drain_audio(&mut self.sound);
        Ok(())
    }

    fn reset(&mut self) -> bool {
        self.machine.reboot().is_ok()
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        if screen.accepts_gpu_packet(PVR2_FORMAT) {
            let mut active_lcds: Vec<[u8; 192]> = Vec::new();
            if self.vmu_overlay_mode != 0 {
                for (_port, lcd) in self.machine.maple.active_vmu_lcds() {
                    let has_content = lcd.revision > 0 || lcd.pixels.iter().any(|&b| b != 0);
                    if has_content {
                        active_lcds.push(lcd.pixels);
                        if active_lcds.len() >= 4 {
                            break;
                        }
                    }
                }
            }
            if let Some(pkt) =
                self.machine.pvr.backend.as_any_mut().downcast_mut::<PacketPvrBackend>()
                && let Some((w, h)) = pkt.write_gpu_packet_with_vmu(
                    &self.machine.pvr.vram,
                    self.vmu_overlay_mode,
                    &active_lcds,
                    &mut self.packet_buf,
                )
                && let Some(dst) = screen.gpu_packet(PVR2_FORMAT, (w, h))
            {
                dst.extend_from_slice(&self.packet_buf);
                self.last_size = (w, h);
                return Ok(());
            }
        }
        self.machine.capture_frame(&mut self.frame);
        let w = self.frame.width;
        let h = self.frame.height;
        let needed = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if w > 0 && h > 0 && self.frame.rgba.len() >= needed {
            let dst = screen.pixels(w, h);
            if dst.len() == needed {
                dst.copy_from_slice(&self.frame.rgba[..needed]);
            }
            self.last_size = (w, h);
        }
        Ok(())
    }

    fn gpu_feedback(&mut self, format: [u8; 4], _data: &[u8]) {
        if format == PVR2_FORMAT
            && let Some(pkt) =
                self.machine.pvr.backend.as_any_mut().downcast_mut::<PacketPvrBackend>()
        {
            pkt.request_full_sync();
        }
    }

    fn square(&self) -> f64 {
        let (w, h) = self.last_size;
        if h == 0 { 4.0 / 3.0 } else { f64::from(w) / f64::from(h) }
    }

    fn preferred_shape(&self) -> Option<f64> {
        self.machine.preferred_aspect()
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        f64::from(AUDIO_HZ)
    }

    fn frame_rate(&self) -> f64 {
        self.machine.frame_rate()
    }

    fn set(&mut self, setting: usize, value: i32) {
        if setting == SETTING_PORT_A_DEVICE || setting == SETTING_PORT_B_DEVICE {
            let kind = port_device_from_setting(value);
            let (idx, port) = if setting == SETTING_PORT_A_DEVICE {
                (0, MaplePort::A)
            } else {
                (1, MaplePort::B)
            };
            self.port_devices[idx] = kind;
            self.last_mouse_dot = None;
            self.machine.set_device_kind(port, kind);
            return;
        }
        if setting == SETTING_DISC_SPEED {
            let speed = if value == 1 { DiscSpeed::Fast } else { DiscSpeed::Console };
            self.machine.gdrom.set_speed(speed);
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
            let mut cfg = self.machine.power_on.render;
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
            self.machine.set_render_config(cfg);
            return;
        }
        if setting >= BASE_SETTINGS_COUNT {
            #[cfg(feature = "vmu_overlay")]
            if SETTINGS.get(setting).is_some_and(|m| m.name == dc_vmu_overlay::SETTING_NAME) {
                self.vmu_overlay_mode = if (1..=4).contains(&value) { value as u8 } else { 0 };
            }
            let hdpacks_dir = self.hdpacks_dir.clone();
            apply_extra_setting(&mut self.machine, setting, value, Some(&hdpacks_dir));
        }
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.machine.save_state())
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data)
    }

    fn battery(&self) -> Option<&[u8]> {
        None
    }

    fn card(&self, port: usize) -> Option<&[u8]> {
        match port {
            0 => self.machine.maple.vmu_flash(MaplePort::A),
            1 => self.machine.maple.vmu_flash(MaplePort::B),
            _ => None,
        }
    }

    fn memory(&self) -> &'static [Memory] {
        &MEMORY
    }

    fn read_memory(&mut self, region: usize, address: u64, buf: &mut [u8]) -> Result<(), String> {
        let slice: &[u8] = match region {
            0 => &self.machine.ram,
            1 => &self.machine.pvr.vram,
            2 => &self.machine.aica.wave_ram,
            3 => &self.machine.holly.flash,
            4 => self.machine.bios.rom(),
            _ => return Err(format!("unknown memory region {region}")),
        };
        let start = usize::try_from(address).map_err(|_| "address out of range".to_owned())?;
        let end = start.checked_add(buf.len()).ok_or_else(|| "length overflow".to_owned())?;
        if end > slice.len() {
            return Err("read exceeds memory region bounds".into());
        }
        buf.copy_from_slice(&slice[start..end]);
        Ok(())
    }

    fn write_memory(&mut self, region: usize, address: u64, data: &[u8]) -> Result<(), String> {
        let slice: &mut [u8] = match region {
            0 => &mut self.machine.ram,
            1 => &mut self.machine.pvr.vram,
            2 => &mut self.machine.aica.wave_ram,
            3 => &mut self.machine.holly.flash,
            4 => return Err("bios_rom is read-only".into()),
            _ => return Err(format!("unknown memory region {region}")),
        };
        let start = usize::try_from(address).map_err(|_| "address out of range".to_owned())?;
        let end = start.checked_add(data.len()).ok_or_else(|| "length overflow".to_owned())?;
        if end > slice.len() {
            return Err("write exceeds memory region bounds".into());
        }
        slice[start..end].copy_from_slice(data);
        Ok(())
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

    #[test]
    fn audio_pace_target_and_frame_clock_behavior() {
        // Small 256-frame period still preserves AUDIO_PACE_MIN_TARGET headroom within ring capacity.
        let target = audio_pace_target(256, 8192, 736);
        assert!(target >= AUDIO_PACE_MIN_TARGET);
        assert!(target <= 8192 - 736);
        // Zero-capacity ring returns 0 safely.
        assert_eq!(audio_pace_target(256, 0, 736), 0);

        let t0 = Instant::now();
        let frame = Duration::from_secs_f64(1.0 / 59.94);
        let mut clock = FrameClock::new(t0);
        // Under-filled ring stays in filling mode (zero sleep).
        let next_low = clock.after_frame(t0, frame, 500, Duration::ZERO, [512, 2000, 736]);
        assert_eq!(next_low, t0);
        // Target-filled ring advances smoothly by ~1 frame duration.
        let next_ok = clock.after_frame(t0, frame, 2200, Duration::ZERO, [512, 2000, 736]);
        let delta = next_ok.saturating_duration_since(t0);
        assert!(delta >= frame.mul_f64(0.99) && delta <= frame.mul_f64(1.01));
    }

    #[test]
    fn console_save_and_drop_complete_promptly_while_running_and_paused() {
        let mut settings = vec![0i32; SETTINGS.len()];
        settings[SETTING_GPU] = 2; // Software backend (no Vulkan needed for worker sync test)
        settings[SETTING_CPU] = 2; // Interpreter
        let start = Start::for_tests(&settings);
        // Tiny SH-4 tight loop: BRA -2; NOP
        let mut console = load_bytes(&[0xFE, 0xAF, 0x09, 0x00], &start).expect("load_bytes");

        // 1. Save state while running (must wake worker out of wait_until immediately).
        let t0 = Instant::now();
        let state_running = console.save().expect("save while running");
        assert!(!state_running.is_empty());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "save while running took too long: {:?}",
            t0.elapsed()
        );

        // 2. Pause, then save repeatedly and reload while paused (regression for #98 lost-wakeup deadlock).
        console.run(false);
        thread::sleep(Duration::from_millis(20));
        let t1 = Instant::now();
        let mut last_paused = Vec::new();
        for _ in 0..5 {
            last_paused = console.save().expect("save while paused");
            assert!(!last_paused.is_empty());
        }
        console.load_state(&last_paused).expect("load while paused");
        assert!(
            t1.elapsed() < Duration::from_secs(5),
            "save/load while paused took too long: {:?}",
            t1.elapsed()
        );

        // 3. Drop while paused must join worker promptly.
        let t2 = Instant::now();
        drop(console);
        assert!(
            t2.elapsed() < Duration::from_secs(2),
            "drop while paused took too long: {:?}",
            t2.elapsed()
        );
    }

    #[test]
    fn keyboard_scancode_mapping_and_lightgun_mouse_console_modes() {
        // Verify keyboard table has no F1/Escape conflict and maps HID codes + modifiers cleanly.
        assert!(!KEYBOARD_KEYS.contains(&"F1"));
        assert!(!KEYBOARD_KEYS.contains(&"Escape"));
        assert_eq!(KEYBOARD_KEYS.len(), KEYBOARD_HID_CODES.len() + KEYBOARD_MOD_BITS.len());

        let idx_a = KEYBOARD_KEYS.iter().position(|&k| k == "KeyA").unwrap();
        let idx_enter = KEYBOARD_KEYS.iter().position(|&k| k == "Enter").unwrap();
        let idx_lshift = KEYBOARD_KEYS.iter().position(|&k| k == "ShiftLeft").unwrap();
        let kb =
            held_keys_to_maple((1u128 << idx_a) | (1u128 << idx_enter) | (1u128 << idx_lshift));
        assert_eq!(kb.keys[0], 0x04); // 'A'
        assert_eq!(kb.keys[1], 0x28); // Enter
        assert_eq!(kb.keys[2], 0x00);
        assert_eq!(kb.modifiers, 1 << 1); // ShiftLeft

        // Live switching Port A to Light Gun enables mouse + touch "gun" layout and pointer aim.
        let mut settings = vec![0i32; SETTINGS.len()];
        settings[SETTING_GPU] = 2; // Software
        settings[SETTING_CPU] = 2; // Interpreter
        let start = Start::for_tests(&settings);
        let mut console = load_bytes(&[0xFE, 0xAF, 0x09, 0x00], &start).expect("load_bytes");

        assert!(!console.uses_mouse());
        assert_eq!(console.controller(), None);
        assert!(!console.changes_discs());

        console.set(SETTING_PORT_A_DEVICE, 1); // Light Gun
        assert!(console.uses_mouse());
        assert_eq!(console.controller().as_deref(), Some("gun"));
        console.set_pointer(Pointer { dot: Some((320, 240)), buttons: [true, false] });
        console.set_pointer(Pointer { dot: Some((320, 240)), buttons: [false, true] });

        console.set(SETTING_PORT_A_DEVICE, 3); // Mouse
        assert!(console.uses_mouse());
        assert_eq!(console.controller(), None);
        console.set_pointer(Pointer { dot: Some((100, 100)), buttons: [true, false] });
        console.set_pointer(Pointer { dot: Some((115, 92)), buttons: [false, true] });

        console.set(SETTING_PORT_A_DEVICE, 2); // Keyboard
        assert!(!console.uses_mouse());
        console.set_keys((1u128 << idx_a) | (1u128 << idx_lshift));

        drop(console);
    }
}
