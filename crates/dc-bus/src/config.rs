//! Core Base settings and power-on configuration for `dcemu`.
//!
//! All Base settings are exposed as one flat list in `apps/dcemu` (Commandment 5)
//! and mapped cleanly onto [`PowerOn`] and [`PvrRenderConfig`].

/// Graphics renderer backend selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuMode {
    /// Automatically prefer Vulkan when available, falling back to software.
    #[default]
    Automatic,
    /// Vulkan 1.1 hardware renderer (`dc-pvr-vk`).
    Vulkan,
    /// Exact 1x CPU reference PowerVR2 renderer (`dc-pvr`).
    Software,
}

/// SH-4 CPU execution backend selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CpuMode {
    /// Automatically prefer native dynamic recompiler when available.
    #[default]
    Automatic,
    /// Native dynamic recompiler (`forge-jit-memory`).
    Jit,
    /// Reference SH-4 interpreter (`forge-sh4`).
    Interpreter,
}

/// Console region setting (determines FlashROM region byte & IP.BIN area check).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Region {
    /// Auto-detect from disc IP.BIN area symbols, defaulting to USA.
    #[default]
    Auto,
    /// Japan (`NTSC-J`, area code `'J'`).
    Japan,
    /// North America (`NTSC-U`, area code `'U'`).
    Usa,
    /// Europe (`PAL`, area code `'E'`).
    Europe,
}

/// Video broadcast standard reported in FlashROM and SPG defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Broadcast {
    /// Auto-select from region (`Ntsc` for Japan/USA, `Pal` for Europe).
    #[default]
    Auto,
    /// NTSC (`59.94 Hz`, 240p/480i/480p).
    Ntsc,
    /// PAL (`50.00 Hz`, 288p/576i).
    Pal,
    /// PAL60 (`59.94 Hz` PAL color / 60 Hz refresh).
    Pal60,
}

/// Video cable type wired to SH-4 `PDTRA[9:8]` (checked by games at boot).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CableType {
    /// Automatically select `Composite` for PAL broadcast or non-VGA discs and `Vga` otherwise.
    #[default]
    Auto,
    /// VGA box (`480p` progressive, `PDTRA[9:8] = 0b00`).
    Vga,
    /// RGB SCART cable (`PDTRA[9:8] = 0b10`).
    Rgb,
    /// Composite / S-Video cable (`PDTRA[9:8] = 0b11`).
    Composite,
}

impl CableType {
    /// Returns the 2-bit cable ID reported on SH-4 `PDTRA[9:8]`.
    #[inline]
    #[must_use]
    pub const fn pdtra_bits(self) -> u16 {
        match self {
            Self::Auto | Self::Vga => 0b00,
            Self::Rgb => 0b10,
            Self::Composite => 0b11,
        }
    }
}

/// System language written into Dreamcast FlashROM settings partition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    /// Japanese (`0`).
    Japanese = 0,
    /// English (`1`).
    #[default]
    English = 1,
    /// German (`2`).
    German = 2,
    /// French (`3`).
    French = 3,
    /// Spanish (`4`).
    Spanish = 4,
    /// Italian (`5`).
    Italian = 5,
}

/// Optical GD-ROM drive speed mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscSpeed {
    /// Console-authentic 12x CAV GD-ROM timing.
    #[default]
    Console,
    /// Fast loading (minimal seek and sector transfer delay).
    Fast,
}

/// Texture filtering override for hardware rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextureFilter {
    /// Follow the game's PowerVR2 TSP filter mode (`Point`, `Bilinear`, `Trilinear`).
    #[default]
    Native,
    /// Force bilinear filtering.
    Bilinear,
    /// Force nearest-neighbor filtering.
    Nearest,
}

/// Interlaced display deinterlacing mode for 480i/576i output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeinterlaceMode {
    /// Bob deinterlacing.
    #[default]
    Bob,
    /// Field blend deinterlacing.
    Blend,
    /// Weave deinterlacing.
    Weave,
}

/// Live-configurable PowerVR2 rendering parameters (applied without reset).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PvrRenderConfig {
    /// Internal resolution multiplier (`1`, `2`, `3`, `4`, `6`, `8`).
    pub render_scale: u8,
    /// Enable FXAA post-process anti-aliasing.
    pub fxaa: bool,
    /// Anisotropic texture filtering level (`1` = off, `2`, `4`, `8`, `16`).
    pub anisotropy: u8,
    /// Texture filtering mode override.
    pub texture_filter: TextureFilter,
    /// Interlaced deinterlacing mode.
    pub deinterlace: DeinterlaceMode,
    /// Per-pixel Order-Independent Transparency sorting layers budget (Vulkan).
    pub per_pixel_oit: bool,
}

impl Default for PvrRenderConfig {
    fn default() -> Self {
        Self {
            render_scale: 1,
            fxaa: false,
            anisotropy: 1,
            texture_filter: TextureFilter::Native,
            deinterlace: DeinterlaceMode::Bob,
            per_pixel_oit: true,
        }
    }
}

/// Power-on machine configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerOn {
    /// Graphics backend preference.
    pub gpu: GpuMode,
    /// CPU execution mode preference.
    pub cpu: CpuMode,
    /// Console region.
    pub region: Region,
    /// Broadcast standard.
    pub broadcast: Broadcast,
    /// Video cable type (`Auto`, `VGA`, `RGB`, `Composite`).
    pub cable: CableType,
    /// System language stored in FlashROM.
    pub language: Language,
    /// Optical GD-ROM drive speed.
    pub disc_speed: DiscSpeed,
    /// Whether Port A VMU (128 KiB) is inserted in slot 1.
    pub port_a_vmu: bool,
    /// Whether Port B VMU (128 KiB) is inserted in slot 1.
    pub port_b_vmu: bool,
    /// Whether Puru Puru / Jump Pack rumble is enabled in slot 2.
    pub rumble_pack: bool,
    /// Initial PVR2 render settings.
    pub render: PvrRenderConfig,
}

impl Default for PowerOn {
    fn default() -> Self {
        Self {
            gpu: GpuMode::Automatic,
            cpu: CpuMode::Automatic,
            region: Region::Auto,
            broadcast: Broadcast::Auto,
            cable: CableType::Auto,
            language: Language::English,
            disc_speed: DiscSpeed::Console,
            port_a_vmu: true,
            port_b_vmu: false,
            rumble_pack: true,
            render: PvrRenderConfig::default(),
        }
    }
}
