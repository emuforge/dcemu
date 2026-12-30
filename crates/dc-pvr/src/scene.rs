//! Backend-agnostic PowerVR2 scene and display-list representation (`PvrScene`).
//!
//! Built directly by [`crate::ta::TaParser`] from incoming 32-byte/64-byte Tile
//! Accelerator FIFO packets and consumed identically by both
//! [`crate::SoftwarePvrBackend`] and the Vulkan hardware backend (`dc-pvr-vk`).

use forge_state::{StateIo, Stateful};

use crate::regs::{FbWriteCtrl, PaletteFormat, PvrRegs, fog_table_lookup_raw, unpack_argb8888_f32};
use crate::vram::{vram_read_f32_32, vram_read_u32_32};

/// PowerVR2 polygon / modifier volume list type (`PCW[26:24]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ListType {
    /// List 0: Opaque polygons and sprites.
    #[default]
    Opaque = 0,
    /// List 1: Opaque modifier volumes.
    OpaqueModifier = 1,
    /// List 2: Translucent polygons and sprites.
    Translucent = 2,
    /// List 3: Translucent modifier volumes.
    TranslucentModifier = 3,
    /// List 4: Punch-through alpha-tested polygons and sprites.
    PunchThrough = 4,
}

impl ListType {
    /// Decodes a 3-bit `PCW.ListType` value, returning `None` for reserved values (`5..=7`).
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        match bits & 7 {
            0 => Some(Self::Opaque),
            1 => Some(Self::OpaqueModifier),
            2 => Some(Self::Translucent),
            3 => Some(Self::TranslucentModifier),
            4 => Some(Self::PunchThrough),
            _ => None,
        }
    }

    /// Returns true if this list is a modifier volume list (`OpaqueModifier` or `TranslucentModifier`).
    #[inline]
    #[must_use]
    pub const fn is_modifier(self) -> bool {
        matches!(self, Self::OpaqueModifier | Self::TranslucentModifier)
    }

    /// Returns the `0..5` array index for this list type.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// ISP depth comparison mode (`ISP_TSP[31:29]`, evaluated on `1/W` where larger = closer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DepthMode {
    /// Never pass (`0`).
    Never = 0,
    /// Pass if `frag_inv_w < buf_inv_w` (`1`).
    Less = 1,
    /// Pass if `frag_inv_w == buf_inv_w` (`2`).
    Equal = 2,
    /// Pass if `frag_inv_w <= buf_inv_w` (`3`).
    LessOrEqual = 3,
    /// Pass if `frag_inv_w > buf_inv_w` (`4`, standard closer test).
    Greater = 4,
    /// Pass if `frag_inv_w != buf_inv_w` (`5`).
    NotEqual = 5,
    /// Pass if `frag_inv_w >= buf_inv_w` (`6`).
    #[default]
    GreaterOrEqual = 6,
    /// Always pass (`7`).
    Always = 7,
}

impl DepthMode {
    /// Decodes a 3-bit `ISP_TSP.DepthMode` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => Self::Never,
            1 => Self::Less,
            2 => Self::Equal,
            3 => Self::LessOrEqual,
            4 => Self::Greater,
            5 => Self::NotEqual,
            6 => Self::GreaterOrEqual,
            _ => Self::Always,
        }
    }

    /// Evaluates the depth comparison between incoming `frag_z` and stored `buf_z`.
    #[inline]
    #[must_use]
    pub fn test(self, frag_z: f32, buf_z: f32) -> bool {
        match self {
            Self::Never => false,
            Self::Less => frag_z < buf_z,
            Self::Equal => (frag_z - buf_z).abs() <= f32::EPSILON,
            Self::LessOrEqual => frag_z <= buf_z,
            Self::Greater => frag_z > buf_z,
            Self::NotEqual => (frag_z - buf_z).abs() > f32::EPSILON,
            Self::GreaterOrEqual => frag_z >= buf_z,
            Self::Always => true,
        }
    }
}

/// ISP face culling mode (`ISP_TSP[28:27]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CullingMode {
    /// No face culling (`0`).
    #[default]
    None = 0,
    /// Cull triangles smaller than `FPU_CULL_VAL` (`1`).
    Small = 1,
    /// Cull negative-area / CCW screen-space triangles (`2`).
    NegativeCcw = 2,
    /// Cull positive-area / CW screen-space triangles (`3`).
    PositiveCw = 3,
}

impl CullingMode {
    /// Decodes a 2-bit `ISP_TSP.CullingMode` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::None,
            1 => Self::Small,
            2 => Self::NegativeCcw,
            _ => Self::PositiveCw,
        }
    }
}

/// Modifier volume instruction mode (`ISP_TSP[31:29]` for modifier volume lists).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ModifierVolumeMode {
    /// Intermediate polygon of a modifier volume (`0`).
    #[default]
    Normal = 0,
    /// Final polygon closing an inclusion volume (`1`).
    InclusionLast = 1,
    /// Final polygon closing an exclusion volume (`2`).
    ExclusionLast = 2,
}

impl ModifierVolumeMode {
    /// Decodes a 3-bit modifier volume instruction word.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            1 => Self::InclusionLast,
            2 => Self::ExclusionLast,
            _ => Self::Normal,
        }
    }
}

/// TSP alpha blending factor (`TSP[31:29]` source, `TSP[28:26]` destination).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BlendFactor {
    /// `(0, 0, 0, 0)` (`0`).
    Zero = 0,
    /// `(1, 1, 1, 1)` (`1`).
    #[default]
    One = 1,
    /// `DstCol` for source factor, `SrcCol` for destination factor (`2`).
    OtherColor = 2,
    /// `1 - DstCol` for source factor, `1 - SrcCol` for destination factor (`3`).
    InvOtherColor = 3,
    /// `SrcA` (`4`).
    SrcAlpha = 4,
    /// `1 - SrcA` (`5`).
    InvSrcAlpha = 5,
    /// `DstA` (`6`).
    DstAlpha = 6,
    /// `1 - DstA` (`7`).
    InvDstAlpha = 7,
}

impl BlendFactor {
    /// Decodes a 3-bit TSP blend factor.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => Self::Zero,
            1 => Self::One,
            2 => Self::OtherColor,
            3 => Self::InvOtherColor,
            4 => Self::SrcAlpha,
            5 => Self::InvSrcAlpha,
            6 => Self::DstAlpha,
            _ => Self::InvDstAlpha,
        }
    }
}

/// TSP fog evaluation mode (`TSP[23:22]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FogMode {
    /// Look-up table fog using `FOG_COL_RAM` and 128-entry Fog Table (`0`).
    LookupTable = 0,
    /// Per-vertex fog using offset color alpha and `FOG_COL_VERT` (`1`).
    PerVertex = 1,
    /// Fog disabled (`2`).
    #[default]
    Disabled = 2,
    /// Look-up table Mode 2 (replaces RGB with `FOG_COL_RAM` and alpha with table fog) (`3`).
    LookupTableMode2 = 3,
}

impl FogMode {
    /// Decodes a 2-bit `TSP.FogControl` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::LookupTable,
            1 => Self::PerVertex,
            2 => Self::Disabled,
            _ => Self::LookupTableMode2,
        }
    }
}

/// TSP texture filtering mode (`TSP[14:13]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FilterMode {
    /// Point / nearest-neighbor sampling (`0`).
    #[default]
    Point = 0,
    /// Bilinear 2x2 filtering (`1`).
    Bilinear = 1,
    /// Trilinear Pass A (`2`).
    TrilinearA = 2,
    /// Trilinear Pass B (`3`).
    TrilinearB = 3,
}

impl FilterMode {
    /// Decodes a 2-bit `TSP.FilterMode` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Point,
            1 => Self::Bilinear,
            2 => Self::TrilinearA,
            _ => Self::TrilinearB,
        }
    }
}

/// TSP texture/vertex shading combine mode (`TSP[7:6]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ShadingMode {
    /// Decal: `RGB = T.rgb`, `A = T.a` (`0`).
    Decal = 0,
    /// Modulate: `RGB = T.rgb * V.rgb`, `A = T.a` (`1`).
    Modulate = 1,
    /// DecalAlpha: `RGB = T.rgb * T.a + V.rgb * (1 - T.a)`, `A = V.a` (`2`).
    DecalAlpha = 2,
    /// ModulateAlpha: `RGB = T.rgb * V.rgb`, `A = T.a * V.a` (`3`).
    #[default]
    ModulateAlpha = 3,
}

impl ShadingMode {
    /// Decodes a 2-bit `TSP.ShadInstr` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Decal,
            1 => Self::Modulate,
            2 => Self::DecalAlpha,
            _ => Self::ModulateAlpha,
        }
    }
}

/// TA User Tile Clip mode (`PCW[17:16]` when `PCW.GroupEn == 1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UserClipMode {
    /// User tile clipping disabled (`0` or `1`).
    #[default]
    Disabled = 0,
    /// Draw only pixels inside the user tile clip rectangle (`2`).
    Inside = 2,
    /// Draw only pixels outside the user tile clip rectangle (`3`).
    Outside = 3,
}

impl UserClipMode {
    /// Decodes a 2-bit `PCW.UserClip` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            2 => Self::Inside,
            3 => Self::Outside,
            _ => Self::Disabled,
        }
    }
}

/// PowerVR2 texture pixel format (`TCW[29:27]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PixelFormat {
    /// 16-bit `ARGB1555` (`0`).
    #[default]
    Argb1555 = 0,
    /// 16-bit `RGB565` (`1`).
    Rgb565 = 1,
    /// 16-bit `ARGB4444` (`2`).
    Argb4444 = 2,
    /// 16-bit `YUV422` (`3`).
    Yuv422 = 3,
    /// 16-bit `BumpMap` (`S` in `[15:8]`, `R` in `[7:0]`) (`4`).
    BumpMap = 4,
    /// 4-bit paletted (twiddled, 6-bit sub-palette select) (`5`).
    Pal4 = 5,
    /// 8-bit paletted (twiddled, 2-bit bank select) (`6`).
    Pal8 = 6,
    /// Reserved (hardware interprets identically to `ARGB1555`) (`7`).
    ReservedArgb1555 = 7,
}

impl PixelFormat {
    /// Decodes a 3-bit `TCW.PixelFormat` value.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
            0 => Self::Argb1555,
            1 => Self::Rgb565,
            2 => Self::Argb4444,
            3 => Self::Yuv422,
            4 => Self::BumpMap,
            5 => Self::Pal4,
            6 => Self::Pal8,
            _ => Self::ReservedArgb1555,
        }
    }

    /// Returns true if this format indexes Palette RAM (`Pal4` or `Pal8`).
    #[inline]
    #[must_use]
    pub const fn is_paletted(self) -> bool {
        matches!(self, Self::Pal4 | Self::Pal8)
    }
}

/// Decoded ISP/TSP Instruction Word (`+0x04` of Global Parameter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IspWord {
    /// Original raw 32-bit ISP/TSP instruction word.
    pub raw: u32,
    /// Depth comparison mode (`bits [31:29]`).
    pub depth_mode: DepthMode,
    /// Triangle culling mode (`bits [28:27]`).
    pub culling_mode: CullingMode,
    /// Disable depth buffer writes (`bit 26`).
    pub z_write_disable: bool,
    /// Polygon uses texture mapping (`bit 25`).
    pub texture: bool,
    /// Polygon carries offset / specular color (`bit 24`).
    pub offset: bool,
    /// Gouraud shading enabled (`bit 23`; false = flat shading).
    pub gouraud: bool,
    /// 16-bit floating-point UV coordinates (`bit 22`).
    pub uv16: bool,
    /// Bypass TSP texture cache (`bit 21`).
    pub cache_bypass: bool,
    /// Exact mipmap D calculation (`bit 20`).
    pub d_calc_ctrl: bool,
    /// Modifier volume instruction (`bits [31:29]` when in modifier volume list).
    pub volume_instr: ModifierVolumeMode,
}

impl IspWord {
    /// Decodes an ISP/TSP Instruction Word from its raw 32-bit representation.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            raw,
            depth_mode: DepthMode::from_bits(raw >> 29),
            culling_mode: CullingMode::from_bits(raw >> 27),
            z_write_disable: (raw & (1 << 26)) != 0,
            texture: (raw & (1 << 25)) != 0,
            offset: (raw & (1 << 24)) != 0,
            gouraud: (raw & (1 << 23)) != 0,
            uv16: (raw & (1 << 22)) != 0,
            cache_bypass: (raw & (1 << 21)) != 0,
            d_calc_ctrl: (raw & (1 << 20)) != 0,
            volume_instr: ModifierVolumeMode::from_bits(raw >> 29),
        }
    }
}

/// Decoded TSP Instruction Word (`+0x08` of Global Parameter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TspWord {
    /// Original raw 32-bit TSP instruction word.
    pub raw: u32,
    /// Source alpha blend factor (`bits [31:29]`).
    pub src_blend: BlendFactor,
    /// Destination alpha blend factor (`bits [28:26]`).
    pub dst_blend: BlendFactor,
    /// Source accumulation buffer select (`bit 25`: false = primary, true = secondary).
    pub src_select: bool,
    /// Destination accumulation buffer select (`bit 24`: false = primary, true = secondary).
    pub dst_select: bool,
    /// Fog mode (`bits [23:22]`).
    pub fog_mode: FogMode,
    /// Clamp RGB/A to `[FOG_CLAMP_MIN, FOG_CLAMP_MAX]` (`bit 21`).
    pub color_clamp: bool,
    /// Use vertex/texture alpha (`bit 20`; false forces vertex alpha to `1.0`).
    pub use_alpha: bool,
    /// Ignore texture alpha (`bit 19`; true forces texture alpha to `1.0`).
    pub ignore_tex_alpha: bool,
    /// Mirror-repeat U texture coordinate (`bit 18`).
    pub flip_u: bool,
    /// Mirror-repeat V texture coordinate (`bit 17`).
    pub flip_v: bool,
    /// Clamp U texture coordinate (`bit 16`).
    pub clamp_u: bool,
    /// Clamp V texture coordinate (`bit 15`).
    pub clamp_v: bool,
    /// Texture filtering mode (`bits [14:13]`).
    pub filter_mode: FilterMode,
    /// Anisotropic / supersample filtering (`bit 12`).
    pub super_sample: bool,
    /// Mipmap D bias (`bits [11:8]`, scaled by `0.25`).
    pub mipmap_d: u8,
    /// Texture/vertex combine mode (`bits [7:6]`).
    pub shading_mode: ShadingMode,
    /// Texture width in texels (`8 << bits[5:3]`, `8..=1024`).
    pub tex_width: u16,
    /// Texture height in texels (`8 << bits[2:0]`, `8..=1024`).
    pub tex_height: u16,
}

impl TspWord {
    /// Decodes a TSP Instruction Word from its raw 32-bit representation.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            raw,
            src_blend: BlendFactor::from_bits(raw >> 29),
            dst_blend: BlendFactor::from_bits(raw >> 26),
            src_select: (raw & (1 << 25)) != 0,
            dst_select: (raw & (1 << 24)) != 0,
            fog_mode: FogMode::from_bits(raw >> 22),
            color_clamp: (raw & (1 << 21)) != 0,
            use_alpha: (raw & (1 << 20)) != 0,
            ignore_tex_alpha: (raw & (1 << 19)) != 0,
            flip_u: (raw & (1 << 18)) != 0,
            flip_v: (raw & (1 << 17)) != 0,
            clamp_u: (raw & (1 << 16)) != 0,
            clamp_v: (raw & (1 << 15)) != 0,
            filter_mode: FilterMode::from_bits(raw >> 13),
            super_sample: (raw & (1 << 12)) != 0,
            mipmap_d: ((raw >> 8) & 0xF) as u8,
            shading_mode: ShadingMode::from_bits(raw >> 6),
            tex_width: 8u16 << ((raw >> 3) & 7),
            tex_height: 8u16 << (raw & 7),
        }
    }
}

/// Decoded Texture Control Word (`TCW`, `+0x0C` of Global Parameter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcwWord {
    /// Original raw 32-bit TCW.
    pub raw: u32,
    /// Texture includes smallest-first mipmap pyramid (`bit 31`).
    pub mipmapped: bool,
    /// Texture is Vector Quantized (`bit 30`, 2048-byte codebook prefix).
    pub vq_compressed: bool,
    /// Texel pixel format (`bits [29:27]`).
    pub pixel_format: PixelFormat,
    /// Non-twiddled scanline order (`bit 26`; ignored for Pal4/Pal8/VQ).
    pub non_twiddled: bool,
    /// Use `TEXT_CONTROL` stride for non-twiddled textures (`bit 25`).
    pub stride_select: bool,
    /// Palette selector (`bits [26:21]`: 6-bit sub-palette for Pal4; top 2 bits for Pal8).
    pub palette_select: u8,
    /// Texture byte address in 64-bit VRAM space (`(bits [20:0] << 3) & 0x7F_FFFF`).
    pub tex_addr_64: u32,
}

impl TcwWord {
    /// Decodes a Texture Control Word from its raw 32-bit representation.
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        let pixel_format = PixelFormat::from_bits(raw >> 27);
        let vq_compressed = (raw & (1 << 30)) != 0;
        let non_twiddled = !vq_compressed && !pixel_format.is_paletted() && (raw & (1 << 26)) != 0;
        let stride_select = non_twiddled && (raw & (1 << 25)) != 0;
        Self {
            raw,
            mipmapped: (raw & (1 << 31)) != 0,
            vq_compressed,
            pixel_format,
            non_twiddled,
            stride_select,
            palette_select: ((raw >> 21) & 0x3F) as u8,
            tex_addr_64: (raw & 0x001F_FFFF).wrapping_shl(3) & 0x007F_FFFF,
        }
    }

    /// Returns the base index into 1024-entry Palette RAM for `Pal4` / `Pal8` textures.
    #[inline]
    #[must_use]
    pub const fn palette_base_index(self) -> usize {
        match self.pixel_format {
            PixelFormat::Pal4 => ((self.palette_select as usize) & 0x3F) * 16,
            PixelFormat::Pal8 => (((self.palette_select as usize) >> 4) & 3) * 256,
            _ => 0,
        }
    }
}

/// User Tile Clip rectangle in 32x32 tile coordinates (inclusive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileClipRect {
    /// Minimum tile X (`min_x * 32` pixels).
    pub min_x: u32,
    /// Minimum tile Y (`min_y * 32` pixels).
    pub min_y: u32,
    /// Maximum tile X inclusive (`(max_x + 1) * 32 - 1` pixels).
    pub max_x: u32,
    /// Maximum tile Y inclusive (`(max_y + 1) * 32 - 1` pixels).
    pub max_y: u32,
}

/// Unified vertex consumed by both [`crate::SoftwarePvrBackend`] and `dc-pvr-vk`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneVertex {
    /// Screen-space X coordinate in pixels.
    pub x: f32,
    /// Screen-space Y coordinate in pixels.
    pub y: f32,
    /// Reciprocal depth (`1/W`, larger values are closer to the viewer).
    pub inv_w: f32,
    /// Texture U coordinate (volume 0 / standard).
    pub u: f32,
    /// Texture V coordinate (volume 0 / standard).
    pub v: f32,
    /// Base RGBA color `[r, g, b, a]` in `0.0..=1.0` (volume 0 / standard).
    pub base_color: [f32; 4],
    /// Offset / specular RGB + vertex fog alpha `[r, g, b, a]` (volume 0 / standard).
    pub offset_color: [f32; 4],
    /// Texture U coordinate for inside-modifier-volume shading (two-volume polygons).
    pub u1: f32,
    /// Texture V coordinate for inside-modifier-volume shading (two-volume polygons).
    pub v1: f32,
    /// Base RGBA color for inside-modifier-volume shading (two-volume polygons).
    pub base_color1: [f32; 4],
    /// Offset / specular RGBA for inside-modifier-volume shading (two-volume polygons).
    pub offset_color1: [f32; 4],
}

/// Material and rasterization state for a draw group emitted by a Global Parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PolygonParams {
    /// Polygon list membership (`Opaque`, `Translucent`, or `PunchThrough`).
    pub list_type: ListType,
    /// Decoded ISP/TSP instruction word.
    pub isp: IspWord,
    /// Decoded TSP instruction word (outside volume / standard).
    pub tsp: TspWord,
    /// Decoded TCW (outside volume / standard).
    pub tcw: TcwWord,
    /// True when this polygon uses two-volume modifier shading (`PCW.Volume = 1`).
    pub two_volume: bool,
    /// True when this polygon is affected by modifier volumes (`PCW.Shadow = 1`).
    pub shadow_affected: bool,
    /// Secondary TSP word used inside modifier volumes when `two_volume == true`.
    pub tsp1: TspWord,
    /// Secondary TCW used inside modifier volumes when `two_volume == true`.
    pub tcw1: TcwWord,
    /// User tile clip mode (`Disabled`, `Inside`, `Outside`).
    pub user_clip_mode: UserClipMode,
    /// User tile clip rectangle active when this group was submitted.
    pub user_clip_rect: TileClipRect,
    /// True when submitted via Sprite Global Parameter (`ParaType = 5`; disables face culling).
    pub is_sprite: bool,
}

/// Indexed triangle draw group sharing a single [`PolygonParams`] state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneDrawGroup {
    /// Material, texture, blending, fog, depth, and clip parameters.
    pub params: PolygonParams,
    /// Starting index in [`PvrScene::indices`] (always a multiple of 3 triangles).
    pub index_start: u32,
    /// Number of vertex indices (`3 * triangle_count`).
    pub index_count: u32,
}

/// Single modifier volume triangle (three screen-space `(x, y, inv_w)` vertices).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModifierTriangle {
    /// Three triangle vertices `[v0, v1, v2]`, each `[x, y, inv_w]`.
    pub verts: [[f32; 3]; 3],
}

/// Group of modifier volume triangles sharing one instruction (`Normal`, `InclusionLast`, `ExclusionLast`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModifierVolumeDraw {
    /// Modifier volume instruction (closes inclusion or exclusion volume on `Last`).
    pub mode: ModifierVolumeMode,
    /// Culling mode from the modifier volume's ISP word.
    pub culling_mode: CullingMode,
    /// Starting triangle index into `opaque_mod_triangles` or `trans_mod_triangles`.
    pub first_tri: u32,
    /// Number of triangles in this draw.
    pub tri_count: u32,
}

/// Parsed PowerVR2 background plane (`ISP_BACKGND_T` / `ISP_BACKGND_D`).
#[derive(Clone, Debug, Default)]
pub struct BackgroundPlane {
    /// True when a valid background plane definition was read from 64-bit VRAM.
    pub present: bool,
    /// Background ISP/TSP instruction word.
    pub isp: IspWord,
    /// Background TSP instruction word.
    pub tsp: TspWord,
    /// Background TCW.
    pub tcw: TcwWord,
    /// Background depth (`1/W`, from `ISP_BACKGND_D`).
    pub depth: f32,
    /// Three vertices defining the infinite screen-space background plane.
    pub vertices: [SceneVertex; 3],
    /// Fallback clear color (`VO_BORDER_COL`) used when `present == false`.
    pub clear_color: [f32; 4],
}

/// Complete parsed PowerVR2 3D scene ready for software or Vulkan rendering.
#[derive(Clone, Debug)]
pub struct PvrScene {
    /// Shared vertex buffer referenced by all draw groups across all polygon lists.
    pub vertices: Vec<SceneVertex>,
    /// Shared triangle index buffer (`3` indices per triangle, strips/quads expanded).
    pub indices: Vec<u32>,
    /// List 0: Opaque polygon/sprite draw groups.
    pub opaque: Vec<SceneDrawGroup>,
    /// List 2: Translucent polygon/sprite draw groups.
    pub translucent: Vec<SceneDrawGroup>,
    /// List 4: Punch-through polygon/sprite draw groups.
    pub punch_through: Vec<SceneDrawGroup>,
    /// List 1 triangle buffer: Opaque modifier volume triangles.
    pub opaque_mod_triangles: Vec<ModifierTriangle>,
    /// List 1 draw groups: Opaque modifier volume draws.
    pub opaque_modifiers: Vec<ModifierVolumeDraw>,
    /// List 3 triangle buffer: Translucent modifier volume triangles.
    pub trans_mod_triangles: Vec<ModifierTriangle>,
    /// List 3 draw groups: Translucent modifier volume draws.
    pub trans_modifiers: Vec<ModifierVolumeDraw>,
    /// Background plane state parsed from `ISP_BACKGND_T` / `ISP_BACKGND_D`.
    pub background: BackgroundPlane,
    /// Inclusive render X clip bounds `(min_x, max_x)` from `FB_X_CLIP`.
    pub clip_x: (u32, u32),
    /// Inclusive render Y clip bounds `(min_y, max_y)` from `FB_Y_CLIP`.
    pub clip_y: (u32, u32),
    /// Global tile count `(tiles_x, tiles_y)` from `TA_GLOB_TILE_CLIP`.
    pub tile_clip: (u32, u32),
    /// Whether `TA_GLOB_TILE_CLIP` was explicitly programmed (non-zero).
    pub tile_clip_programmed: bool,
    /// Display height in lines from `FB_R_SIZE` (0 if unprogrammed), used to keep
    /// render-target height stable across animated `FB_Y_CLIP` scissor wipes.
    pub fb_r_height: u32,
    /// Hardware translucent autosort enable.
    pub autosort: bool,
    /// Punch-through alpha test threshold (`PT_ALPHA_REF`).
    pub pt_alpha_ref: u8,
    /// Simple (cheap) shadow enable (`FPU_SHAD_SCALE` bit 8).
    pub simple_shadow: bool,
    /// Cheap shadow intensity multiplier (`(FPU_SHAD_SCALE & 0xFF) / 256.0`).
    pub shadow_scale: f32,
    /// Minimum triangle area culling threshold (`FPU_CULL_VAL`).
    pub cull_val: f32,
    /// Table fog RGB color (`FOG_COL_RAM`).
    pub fog_col_ram: [f32; 3],
    /// Vertex fog RGB color (`FOG_COL_VERT`).
    pub fog_col_vert: [f32; 3],
    /// Decoded `FOG_DENSITY` scale factor.
    pub fog_density: f32,
    /// Snapshot of the 128-entry Fog Table (`0x005F_8200..=0x005F_83FF`).
    pub fog_table: [u32; 128],
    /// Minimum color clamp RGBA (`FOG_CLAMP_MIN`).
    pub fog_clamp_min: [f32; 4],
    /// Maximum color clamp RGBA (`FOG_CLAMP_MAX`).
    pub fog_clamp_max: [f32; 4],
    /// Palette RAM format (`PAL_RAM_CTRL`).
    pub palette_format: PaletteFormat,
    /// Non-twiddled texture stride in pixels (`TEXT_CONTROL`).
    pub text_stride_pixels: u32,
    /// Render target field 1 start address in VRAM (`FB_W_SOF1 & 0x007F_FFFC`).
    pub fb_w_sof1: u32,
    /// Render target field 2 start address in VRAM (`FB_W_SOF2 & 0x007F_FFFC`).
    pub fb_w_sof2: u32,
    /// True when `FB_W_SOF1` bit 24 (`0x0100_0000`) routes writeback to 64-bit
    /// interleaved texture VRAM (Render-To-Texture).
    pub fb_w_64bit: bool,
    /// Render target write format control (`FB_W_CTRL`).
    pub fb_w_ctrl: FbWriteCtrl,
    /// Render target row stride in bytes (`FB_W_LINESTRIDE * 8`).
    pub fb_w_linestride_bytes: usize,
    /// Interlaced render target mode (`SCALER_CTL` bit 16).
    pub scaler_interlace: bool,
    /// Flags recording which of the 5 lists received an End-of-List packet.
    pub list_completed: [bool; 5],
}

impl Default for PvrScene {
    fn default() -> Self {
        Self::new()
    }
}

impl PvrScene {
    /// Returns `true` when at least one triangle or modifier volume has been
    /// binned into this scene.
    #[inline]
    #[must_use]
    pub fn has_geometry(&self) -> bool {
        !self.indices.is_empty()
            || !self.opaque_modifiers.is_empty()
            || !self.trans_modifiers.is_empty()
    }

    /// Creates an empty scene with default render parameters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            vertices: Vec::new(),
            indices: Vec::new(),
            opaque: Vec::new(),
            translucent: Vec::new(),
            punch_through: Vec::new(),
            opaque_mod_triangles: Vec::new(),
            opaque_modifiers: Vec::new(),
            trans_mod_triangles: Vec::new(),
            trans_modifiers: Vec::new(),
            background: BackgroundPlane { clear_color: [0.0, 0.0, 0.0, 1.0], ..Default::default() },
            clip_x: (0, 639),
            clip_y: (0, 479),
            tile_clip: (20, 15),
            tile_clip_programmed: false,
            fb_r_height: 0,
            autosort: true,
            pt_alpha_ref: 0xFF,
            simple_shadow: false,
            shadow_scale: 0.5,
            cull_val: 0.0,
            fog_col_ram: [0.0; 3],
            fog_col_vert: [0.0; 3],
            fog_density: 0.0,
            fog_table: [0; 128],
            fog_clamp_min: [0.0; 4],
            fog_clamp_max: [1.0; 4],
            palette_format: PaletteFormat::Argb1555,
            text_stride_pixels: 0,
            fb_w_sof1: 0,
            fb_w_sof2: 0,
            fb_w_64bit: false,
            fb_w_ctrl: FbWriteCtrl::default(),
            fb_w_linestride_bytes: 0,
            scaler_interlace: false,
            list_completed: [false; 5],
        }
    }

    /// Clears all geometry and list completion flags for a new frame (`TA_LIST_INIT`).
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
        self.opaque.clear();
        self.translucent.clear();
        self.punch_through.clear();
        self.opaque_mod_triangles.clear();
        self.opaque_modifiers.clear();
        self.trans_mod_triangles.clear();
        self.trans_modifiers.clear();
        self.list_completed = [false; 5];
    }

    /// Returns the number of triangles currently binned in `list`.
    #[must_use]
    pub fn triangle_count(&self, list: ListType) -> usize {
        match list {
            ListType::Opaque => self.opaque.iter().map(|g| g.index_count as usize / 3).sum(),
            ListType::Translucent => {
                self.translucent.iter().map(|g| g.index_count as usize / 3).sum()
            }
            ListType::PunchThrough => {
                self.punch_through.iter().map(|g| g.index_count as usize / 3).sum()
            }
            ListType::OpaqueModifier => self.opaque_mod_triangles.len(),
            ListType::TranslucentModifier => self.trans_mod_triangles.len(),
        }
    }

    /// Returns the total number of triangles across all 5 lists.
    #[must_use]
    pub fn total_triangles(&self) -> usize {
        self.indices.len() / 3 + self.opaque_mod_triangles.len() + self.trans_mod_triangles.len()
    }

    /// Evaluates the scene's snapshotted logarithmic Fog Table at depth `inv_w`.
    #[inline]
    #[must_use]
    pub fn fog_table_lookup(&self, inv_w: f32) -> f32 {
        fog_table_lookup_raw(&self.fog_table, self.fog_density, inv_w)
    }

    /// Snapshots all relevant PowerVR2 render registers and parses the background
    /// plane (`ISP_BACKGND_T` / `ISP_BACKGND_D`) from 64-bit VRAM.
    pub fn populate_render_state(&mut self, regs: &PvrRegs, vram: &[u8]) {
        self.clip_x = regs.fb_x_clip();
        self.clip_y = regs.fb_y_clip();
        self.tile_clip = regs.ta_glob_tile_clip();
        self.tile_clip_programmed = regs.ta_glob_tile_clip_programmed();
        self.fb_r_height = if regs.get(crate::regs::reg_offset::FB_R_SIZE) != 0 {
            let (_, h, _) = regs.fb_r_size();
            if regs.spg_interlace() && h <= 288 && !regs.fb_r_ctrl().line_double {
                h * 2
            } else {
                h
            }
        } else {
            0
        };
        self.autosort = regs.autosort_enabled();
        self.pt_alpha_ref = regs.pt_alpha_ref();
        let (simple_shadow, shadow_scale) = regs.fpu_shad_scale();
        self.simple_shadow = simple_shadow;
        self.shadow_scale = shadow_scale;
        self.cull_val = regs.fpu_cull_val();
        self.fog_col_ram = regs.fog_col_ram_rgb();
        self.fog_col_vert = regs.fog_col_vert_rgb();
        self.fog_density = regs.fog_density_scale();
        self.fog_table = regs.fog_table;
        self.fog_clamp_min = regs.fog_clamp_min_rgba();
        self.fog_clamp_max = regs.fog_clamp_max_rgba();
        self.palette_format = regs.palette_format();
        self.text_stride_pixels = regs.text_stride_pixels();
        self.fb_w_sof1 = regs.fb_w_sof1();
        self.fb_w_sof2 = regs.fb_w_sof2();
        self.fb_w_64bit = regs.fb_w_is_64bit();
        self.fb_w_ctrl = regs.fb_w_ctrl();
        self.fb_w_linestride_bytes = regs.fb_w_linestride_bytes();
        self.scaler_interlace = regs.scaler_interlace();

        self.background = parse_background_plane(regs, vram);
    }
}

/// Resolves exact inclusive render clip bounds `(min_x, max_x, min_y, max_y)` and
/// 1x render target dimensions `(fb_w, fb_h)` from `FB_X_CLIP`, `FB_Y_CLIP`,
/// `TA_GLOB_TILE_CLIP`, and `FB_W_LINESTRIDE`.
///
/// On PowerVR2 TBDR hardware, the TA only bins 32x32 tiles inside
/// `TA_GLOB_TILE_CLIP` (`0..tiles_x*32`, `0..tiles_y*32`) and writes rows bounded
/// by `FB_W_LINESTRIDE`. Clamping `FB_X_CLIP`/`FB_Y_CLIP` against those hardware
/// limits ensures games that write exclusive upper bounds (e.g. `max_x = 640`,
/// `max_y = 480` on a 20x15 tile grid) render at exact `640x480` without
/// overflowing row 480 into adjacent textures in VRAM.
#[must_use]
pub fn resolve_render_bounds(
    scene: &PvrScene,
    ws_scale: Option<f32>,
) -> (u32, u32, u32, u32, u32, u32) {
    let (mut min_x, mut max_x) = scene.clip_x;
    let (mut min_y, mut max_y) = scene.clip_y;
    let tile_w = scene.tile_clip.0.saturating_mul(32);
    let tile_h = scene.tile_clip.1.saturating_mul(32);
    // Only fall back to full tile-grid bounds when TA_GLOB_TILE_CLIP has never been
    // programmed (uninitialized test/boot state). Games such as Soulcalibur intentionally
    // write FB_X_CLIP = 0 and FB_Y_CLIP = 0 during scene transitions (while streaming new
    // stage textures over old VRAM addresses) to suppress full-screen rendering.
    if !scene.tile_clip_programmed {
        if min_x == 0 && max_x == 0 {
            max_x = tile_w.saturating_sub(1).clamp(63, 1023);
        }
        if min_y == 0 && max_y == 0 {
            max_y = tile_h.saturating_sub(1).clamp(63, 1023);
        }
    }
    if max_x < min_x {
        std::mem::swap(&mut min_x, &mut max_x);
    }
    if max_y < min_y {
        std::mem::swap(&mut min_y, &mut max_y);
    }
    if scene.tile_clip_programmed {
        if tile_w > 0 {
            max_x = max_x.min(tile_w - 1);
        }
        if tile_h > 0 {
            max_y = max_y.min(tile_h - 1);
        }
    }
    if scene.fb_w_linestride_bytes > 0 {
        let bpp = scene.fb_w_ctrl.pack_mode.bytes_per_pixel();
        let stride_px = (scene.fb_w_linestride_bytes / bpp) as u32;
        if stride_px > 0 {
            max_x = max_x.min(min_x.saturating_add(stride_px - 1));
        }
    }
    let mut min_x = min_x.min(1023);
    let mut max_x = max_x.clamp(min_x, 1023);
    let min_y = min_y.min(1023);
    let max_y = max_y.clamp(min_y, 1023);
    // Preserve stable viewport dimensions across animated FB_X_CLIP/FB_Y_CLIP scissor
    // wipes so Vulkan render targets and SharedRing buffers never resize mid-animation.
    let stride_cap_x = if scene.fb_w_linestride_bytes > 0 {
        let bpp = scene.fb_w_ctrl.pack_mode.bytes_per_pixel();
        let sp = (scene.fb_w_linestride_bytes / bpp) as u32;
        if sp > 0 { sp } else { 1024 }
    } else {
        1024
    };
    let fb_w = if !scene.fb_w_64bit && scene.tile_clip_programmed && tile_w > 0 {
        tile_w.min(stride_cap_x).max(max_x + 1).clamp(1, 1024)
    } else {
        (max_x + 1).clamp(1, 1024)
    };
    let fb_h = if !scene.fb_w_64bit && scene.tile_clip_programmed && tile_h > 0 {
        let target_h = if scene.fb_r_height > 0 { scene.fb_r_height } else { tile_h };
        target_h.max(max_y + 1).min(tile_h).clamp(1, 1024)
    } else {
        (max_y + 1).clamp(1, 1024)
    };
    let ws_scale = if scene.fb_w_64bit { None } else { ws_scale };
    if let Some(scale) = ws_scale {
        // Full-width clips expand across the entire framebuffer; partial clips scale around center.
        if min_x <= 1 && max_x + 2 >= fb_w {
            min_x = 0;
            max_x = fb_w - 1;
        } else {
            let center = fb_w as f32 * 0.5;
            min_x = (center + (min_x as f32 - center) * scale).floor().clamp(0.0, (fb_w - 1) as f32)
                as u32;
            max_x = (center + (max_x as f32 - center) * scale).ceil().clamp(0.0, (fb_w - 1) as f32)
                as u32;
        }
    }
    (min_x, max_x, min_y, max_y, fb_w, fb_h)
}

/// Reads the PowerVR2 background plane descriptor from 32-bit linear VRAM at
/// `PARAM_BASE + ((ISP_BACKGND_T >> 3) & 0x1F_FFFF) * 4`.
///
/// On Dreamcast hardware, ISP/TSP parameter buffers (`PARAM_BASE`, `REGION_BASE`,
/// `ISP_BACKGND_T`) reside in 32-bit linear VRAM (`0x0500_0000`), whereas textures
/// (`TCW`) and YUV output reside in 64-bit interleaved VRAM (`0x0400_0000`).
fn parse_background_plane(regs: &PvrRegs, vram: &[u8]) -> BackgroundPlane {
    let bg_t = regs.isp_backgnd_t();
    let depth = regs.isp_backgnd_d();
    let clear_color = regs.vo_border_rgba_f32();

    let word_off = (bg_t >> 3) & 0x001F_FFFF;
    let tag_off = (bg_t & 7) * 4;
    let skip = (bg_t >> 24) & 7;
    let shadow = (bg_t & (1 << 27)) != 0;
    let base_addr = regs.param_base().wrapping_add(word_off.wrapping_mul(4)).wrapping_add(tag_off)
        & 0x007F_FFFF;

    let isp_raw = vram_read_u32_32(vram, base_addr);
    let tsp_raw = vram_read_u32_32(vram, base_addr.wrapping_add(4));
    let tcw_raw = vram_read_u32_32(vram, base_addr.wrapping_add(8));

    // If ISP_BACKGND_T is unset and VRAM holds zeroes at base, fall back cleanly to border color.
    if bg_t == 0 && isp_raw == 0 && tsp_raw == 0 && tcw_raw == 0 {
        return BackgroundPlane { present: false, depth, clear_color, ..Default::default() };
    }

    let isp = IspWord::from_raw(isp_raw);
    let tsp = TspWord::from_raw(tsp_raw);
    let tcw = TcwWord::from_raw(tcw_raw);

    // Header is 3 words (12B) for single-volume, or 5 words (20B) when shadow/two-volume is set.
    let header_bytes = if shadow { 20u32 } else { 12u32 };
    // Each background vertex occupies (3 + skip) words, or (3 + skip * 2) when shadow is set.
    let stride_bytes = (3 + if shadow { skip * 2 } else { skip }) * 4;
    let mut vertices = [SceneVertex::default(); 3];
    let mut v_addr = base_addr.wrapping_add(header_bytes);
    for v in &mut vertices {
        let x = vram_read_f32_32(vram, v_addr);
        let y = vram_read_f32_32(vram, v_addr.wrapping_add(4));
        let z = vram_read_f32_32(vram, v_addr.wrapping_add(8));

        let mut u = 0.0f32;
        let mut vv = 0.0f32;
        let mut base_col = [1.0f32; 4];
        let mut off_col = [0.0f32; 4];

        if isp.texture {
            if isp.uv16 {
                let uv16 = vram_read_u32_32(vram, v_addr.wrapping_add(12));
                u = f32::from_bits(uv16 & 0xFFFF_0000);
                vv = f32::from_bits((uv16 & 0x0000_FFFF) << 16);
                if skip >= 2 {
                    base_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(16)));
                }
                if isp.offset && skip >= 3 {
                    off_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(20)));
                }
            } else {
                if skip >= 2 {
                    u = vram_read_f32_32(vram, v_addr.wrapping_add(12));
                    vv = vram_read_f32_32(vram, v_addr.wrapping_add(16));
                }
                if skip >= 3 {
                    base_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(20)));
                }
                if isp.offset && skip >= 4 {
                    off_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(24)));
                }
            }
        } else {
            if skip >= 1 {
                base_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(12)));
            }
            if isp.offset && skip >= 2 {
                off_col = unpack_argb8888_f32(vram_read_u32_32(vram, v_addr.wrapping_add(16)));
            }
        }

        *v = SceneVertex {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            inv_w: if z.is_finite() { z } else { depth },
            u: if u.is_finite() { u } else { 0.0 },
            v: if vv.is_finite() { vv } else { 0.0 },
            base_color: base_col,
            offset_color: off_col,
            ..Default::default()
        };
        v_addr = v_addr.wrapping_add(stride_bytes);
    }

    BackgroundPlane { present: true, isp, tsp, tcw, depth, vertices, clear_color }
}

#[inline]
fn state_f32_bits(val: &mut f32, io: &mut StateIo) {
    let mut bits = val.to_bits();
    bits.state(io);
    if io.loading() {
        *val = f32::from_bits(bits);
    }
}

impl Stateful for SceneVertex {
    fn state(&mut self, io: &mut StateIo) {
        state_f32_bits(&mut self.x, io);
        state_f32_bits(&mut self.y, io);
        state_f32_bits(&mut self.inv_w, io);
        state_f32_bits(&mut self.u, io);
        state_f32_bits(&mut self.v, io);
        for c in &mut self.base_color {
            state_f32_bits(c, io);
        }
        for c in &mut self.offset_color {
            state_f32_bits(c, io);
        }
        state_f32_bits(&mut self.u1, io);
        state_f32_bits(&mut self.v1, io);
        for c in &mut self.base_color1 {
            state_f32_bits(c, io);
        }
        for c in &mut self.offset_color1 {
            state_f32_bits(c, io);
        }
    }
}

impl Stateful for PolygonParams {
    fn state(&mut self, io: &mut StateIo) {
        let mut list_u8 = self.list_type as u8;
        list_u8.state(io);
        if io.loading() {
            self.list_type = ListType::from_bits(u32::from(list_u8)).unwrap_or(ListType::Opaque);
        }
        let mut isp_raw = self.isp.raw;
        let mut tsp_raw = self.tsp.raw;
        let mut tcw_raw = self.tcw.raw;
        isp_raw.state(io);
        tsp_raw.state(io);
        tcw_raw.state(io);
        if io.loading() {
            self.isp = IspWord::from_raw(isp_raw);
            self.tsp = TspWord::from_raw(tsp_raw);
            self.tcw = TcwWord::from_raw(tcw_raw);
        }
        // Preserve PCW ObjControl overrides (ta.rs overwrites these after IspWord::from_raw).
        self.isp.texture.state(io);
        self.isp.offset.state(io);
        self.isp.gouraud.state(io);
        self.isp.uv16.state(io);
        self.two_volume.state(io);
        self.shadow_affected.state(io);
        let mut tsp1_raw = self.tsp1.raw;
        let mut tcw1_raw = self.tcw1.raw;
        tsp1_raw.state(io);
        tcw1_raw.state(io);
        if io.loading() {
            self.tsp1 = TspWord::from_raw(tsp1_raw);
            self.tcw1 = TcwWord::from_raw(tcw1_raw);
        }
        let mut clip_u8 = self.user_clip_mode as u8;
        clip_u8.state(io);
        if io.loading() {
            self.user_clip_mode = UserClipMode::from_bits(u32::from(clip_u8));
        }
        self.user_clip_rect.min_x.state(io);
        self.user_clip_rect.min_y.state(io);
        self.user_clip_rect.max_x.state(io);
        self.user_clip_rect.max_y.state(io);
        self.is_sprite.state(io);
    }
}

impl Stateful for SceneDrawGroup {
    fn state(&mut self, io: &mut StateIo) {
        self.params.state(io);
        self.index_start.state(io);
        self.index_count.state(io);
    }
}

impl Stateful for ModifierTriangle {
    fn state(&mut self, io: &mut StateIo) {
        for v in &mut self.verts {
            for coord in v {
                state_f32_bits(coord, io);
            }
        }
    }
}

impl Stateful for ModifierVolumeDraw {
    fn state(&mut self, io: &mut StateIo) {
        let mut mode_u8 = self.mode as u8;
        let mut cull_u8 = self.culling_mode as u8;
        mode_u8.state(io);
        cull_u8.state(io);
        if io.loading() {
            self.mode = ModifierVolumeMode::from_bits(u32::from(mode_u8));
            self.culling_mode = CullingMode::from_bits(u32::from(cull_u8));
        }
        self.first_tri.state(io);
        self.tri_count.state(io);
    }
}

impl Stateful for PvrScene {
    fn state(&mut self, io: &mut StateIo) {
        self.vertices.state(io);
        self.indices.state(io);
        self.opaque.state(io);
        self.translucent.state(io);
        self.punch_through.state(io);
        self.opaque_mod_triangles.state(io);
        self.opaque_modifiers.state(io);
        self.trans_mod_triangles.state(io);
        self.trans_modifiers.state(io);
        self.list_completed.state(io);
    }
}

/// Splits a translucent [`SceneDrawGroup`] into sub-ranges `(first_index, count)`
/// whenever disconnected coplanar (constant `1/W`) triangles overlap in screen XY.
///
/// Per-pixel linked-list OIT breaks depth ties by ascending draw-sequence number.
/// Without splitting kerning-overlapping 2D glyph quads (such as HUD/menu text
/// batched under a single global polygon header at identical `1/W`), triangles
/// inside the same draw call share one sequence number and race in `atomicExchange`.
/// 3D meshes with varying `1/W` and non-overlapping 2D grids emit a single range.
pub fn split_coplanar_oit_ranges(
    scene: &PvrScene,
    base_first: u32,
    group: &SceneDrawGroup,
    out: &mut Vec<(u32, u32)>,
) {
    out.clear();
    let s = group.index_start as usize;
    let e = (s + group.index_count as usize).min(scene.indices.len());
    let total = ((e.saturating_sub(s)) / 3) * 3;
    if total == 0 {
        return;
    }
    if total <= 6 {
        out.push((base_first, total as u32));
        return;
    }

    let verts = &scene.vertices;
    let idxs = &scene.indices[s..s + total];
    let mut batch_start = 0usize;
    let mut batch_has_flat = false;
    let mut batch_z = 0.0f32;
    let mut batch_min_x = f32::INFINITY;
    let mut batch_max_x = f32::NEG_INFINITY;
    let mut batch_min_y = f32::INFINITY;
    let mut batch_max_y = f32::NEG_INFINITY;
    let mut prev_tri = [u32::MAX; 3];

    for (ti, tri) in idxs.as_chunks::<3>().0.iter().enumerate() {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
            prev_tri = *tri;
            continue;
        }
        let v0 = &verts[i0];
        let v1 = &verts[i1];
        let v2 = &verts[i2];
        let is_flat = v0.inv_w == v1.inv_w && v1.inv_w == v2.inv_w;
        if is_flat {
            let min_x = v0.x.min(v1.x).min(v2.x);
            let max_x = v0.x.max(v1.x).max(v2.x);
            let min_y = v0.y.min(v1.y).min(v2.y);
            let max_y = v0.y.max(v1.y).max(v2.y);
            let shares_vert = prev_tri.contains(&tri[0])
                || prev_tri.contains(&tri[1])
                || prev_tri.contains(&tri[2]);
            let overlaps = batch_has_flat
                && !shares_vert
                && v0.inv_w == batch_z
                && min_x < batch_max_x
                && max_x > batch_min_x
                && min_y < batch_max_y
                && max_y > batch_min_y;
            if overlaps {
                let split_off = ti * 3;
                if split_off > batch_start {
                    out.push((base_first + batch_start as u32, (split_off - batch_start) as u32));
                }
                batch_start = split_off;
                batch_z = v0.inv_w;
                batch_min_x = min_x;
                batch_max_x = max_x;
                batch_min_y = min_y;
                batch_max_y = max_y;
            } else if !batch_has_flat || v0.inv_w != batch_z {
                batch_has_flat = true;
                batch_z = v0.inv_w;
                batch_min_x = min_x;
                batch_max_x = max_x;
                batch_min_y = min_y;
                batch_max_y = max_y;
            } else {
                batch_min_x = batch_min_x.min(min_x);
                batch_max_x = batch_max_x.max(max_x);
                batch_min_y = batch_min_y.min(min_y);
                batch_max_y = batch_max_y.max(max_y);
            }
        } else {
            batch_has_flat = false;
        }
        prev_tri = *tri;
    }

    if total > batch_start {
        out.push((base_first + batch_start as u32, (total - batch_start) as u32));
    }
}
