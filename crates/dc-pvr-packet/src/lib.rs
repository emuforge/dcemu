//! Zero-import PowerVR2 CLX2 GPU command-packet backend (`"PVR2"`) implementing
//! [`dc_bus::traits::PvrBackend`] for WebAssembly WebGPU / WebGL2 hosts.
//!
//! Reuses `dc-pvr`'s [`TaParser`], [`PvrScene`], [`TextureCache`], and
//! [`VramDirtyTracker`] directly so TA parsing, texture decoding (VQ, twiddled,
//! stride, ARGB1555/RGB565/ARGB4444/YUV422/PAL4/PAL8, mipmaps), and savestate
//! compatibility stay 100% shared with desktop `dc-pvr` and `dc-pvr-vk`.
#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::HashMap;

use dc_bus::config::{PvrRenderConfig, TextureFilter};
use dc_bus::extras::ExtraHooks;
use dc_bus::traits::{PvrBackend, PvrFrame};
use dc_pvr::{
    CullingMode, FilterMode, ModifierVolumeMode, PolygonParams, PvrRegs, PvrScene, PvrTaSnapshot,
    RenderExtras, SceneDrawGroup, SoftwareRasterizer, TaParser, TcwWord, TextureCache,
    TextureCacheKey, TspWord, VramDirtyTracker, apply_widescreen_x, fnv1a_hash64, reg_offset,
    resolve_render_bounds, scanout_display_rgba, split_coplanar_oit_ranges,
};

/// FourCC identifying binary Dreamcast PowerVR2 GPU command packets.
pub const PVR2_FORMAT: [u8; 4] = *b"PVR2";
/// Binary packet format version.
pub const PVR2_VERSION: u32 = 1;
/// Header byte size (40 x `u32` = 160 bytes).
pub const PVR2_HEADER_BYTES: usize = 160;
/// Fog table byte size (128 x `u32` = 512 bytes).
pub const PVR2_FOG_TABLE_BYTES: usize = 512;
/// Vertex stride in bytes (24 x `f32` = 96 bytes, matching `dc-pvr-vk` `GpuVertex`).
pub const PVR2_VERTEX_BYTES: usize = 96;
/// Draw op stride in bytes (9 x `u32` = 36 bytes).
pub const PVR2_DRAW_OP_BYTES: usize = 36;
/// Modifier op stride in bytes (3 x `u32` = 12 bytes).
pub const PVR2_MOD_OP_BYTES: usize = 12;

/// Packet flag: 3D `STARTRENDER` scene payload present.
pub const PVR2_FLAG_HAS_3D: u32 = 1 << 0;
/// Packet flag: reset host GPU texture cache before applying uploads.
pub const PVR2_FLAG_RESET_TEX_CACHE: u32 = 1 << 1;
/// Packet flag: enable FXAA post-processing in the host presenter.
pub const PVR2_FLAG_FXAA: u32 = 1 << 2;
/// Packet flag: background plane is a textured/gouraud quad (drawn as pass 0).
pub const PVR2_FLAG_HAS_BG_QUAD: u32 = 1 << 3;
/// Packet flag: opaque modifier volume stencil shadows are present.
pub const PVR2_FLAG_HAS_MODVOLS: u32 = 1 << 4;
/// Packet flag: enable per-pixel linked-list OIT on WebGPU hosts.
pub const PVR2_FLAG_PER_PIXEL_OIT: u32 = 1 << 5;
/// Packet flag: direct 2D CPU VRAM scanout RGBA image present.
pub const PVR2_FLAG_HAS_2D_FRAME: u32 = 1 << 6;
/// Packet flag: translucent autosort enabled (`ISP_FEED_CFG` / `scene.autosort`).
pub const PVR2_FLAG_AUTOSORT: u32 = 1 << 7;
/// Packet flag: cheap-shadow simple modifier volume mode (`FPU_SHAD_SCALE` bit 8).
pub const PVR2_FLAG_SIMPLE_SHADOW: u32 = 1 << 8;
/// Packet flag: trailing VMU LCD overlay block present after the 3D or 2D payload.
pub const PVR2_FLAG_HAS_VMU_OVERLAY: u32 = 1 << 9;

/// Draw pass identifiers inside `DrawOp::pass`.
pub const PASS_BG_QUAD: u32 = 0;
/// List 0: Opaque polygons and sprites.
pub const PASS_OPAQUE: u32 = 1;
/// List 4: Punch-through alpha-tested polygons and sprites.
pub const PASS_PUNCH_THROUGH: u32 = 2;
/// List 2: Translucent polygons and sprites.
pub const PASS_TRANSLUCENT: u32 = 3;
/// Two-volume opaque inside-shadow re-shade pass.
pub const PASS_OPAQUE_TWO_VOL: u32 = 4;

/// Maximum GPU texture slots mirrored in the browser renderer.
const MAX_GPU_TEXTURES: usize = 1024;

#[derive(Clone, Copy, Debug)]
struct TexSlot {
    slot: u32,
    content_hash: u64,
    width: u32,
    height: u32,
    last_used: u64,
}

#[derive(Clone, Debug)]
struct PendingTexUpload {
    slot: u32,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct PacketDrawOp {
    pass: u32,
    first_index: u32,
    index_count: u32,
    tex_slot: u32,
    flags: u32,
    user_clip: u32,
    oit_meta: u32,
    state_bits: u32,
    reserved: u32,
}

#[derive(Clone, Copy, Debug)]
struct PacketModOp {
    first_vertex: u32,
    vertex_count: u32,
    mode: u32,
}

/// Zero-import PowerVR2 packet backend emitting `"PVR2"` GPU command packets.
pub struct PacketPvrBackend {
    config: PvrRenderConfig,
    regs: PvrRegs,
    ta: TaParser,
    scene: PvrScene,
    active_ta_isp_base: u32,
    stashed_scenes: Vec<(u32, PvrScene)>,
    tex_cache: TextureCache,
    dirty: VramDirtyTracker,
    last_palette_sub_hashes: [u64; 64],
    palette_hashes_init: bool,
    palette_dirty: bool,
    /// Software rasterizer used for off-screen 64-bit RTT passes and CPU fallback.
    sw_raster: SoftwareRasterizer,
    /// Browser-mirrored GPU texture slot table (`0..MAX_GPU_TEXTURES`).
    gpu_textures: HashMap<TextureCacheKey, TexSlot>,
    slot_in_use: [bool; MAX_GPU_TEXTURES],
    tex_clock: u64,
    reset_tex_cache_flag: bool,
    /// True after a 3D display `STARTRENDER` until overwritten by a CPU write to `FB_R_SOF`.
    has_3d_frame: bool,
    fb_r_active_range: (u32, u32),
    /// Latest serialized 3D frame header/fog/geometry/ops (kept separate from
    /// incremental texture uploads so multiple STARTRENDERs never drop uploads
    /// and repeated 30fps presents never re-upload unchanged textures).
    last_3d_header: [u32; 40],
    last_3d_fog: [u32; 128],
    last_3d_body: Vec<u8>,
    last_3d_dims: (u32, u32),
    /// Scratch buffers reused across frames to avoid churn.
    sprite_verts: Vec<bool>,
    gpu_verts: Vec<[f32; 24]>,
    gpu_indices: Vec<u32>,
    mod_verts: Vec<[f32; 3]>,
    draw_ops: Vec<PacketDrawOp>,
    mod_ops: Vec<PacketModOp>,
    /// Slot-deduplicated texture uploads queued for the next `write_gpu_packet`.
    pending_tex_uploads: HashMap<u32, PendingTexUpload>,
    /// Recycled RGBA buffers from drained texture uploads to avoid repeated 1 MiB FMV allocs.
    upload_buf_pool: Vec<Vec<u8>>,
    scanout_2d: PvrFrame,
    ta_packets: u64,
    renders: u64,
}

impl PacketPvrBackend {
    /// Creates a new PowerVR2 packet backend with the given render configuration.
    #[must_use]
    pub fn new(config: PvrRenderConfig) -> Self {
        Self {
            config,
            regs: PvrRegs::default(),
            ta: TaParser::new(),
            scene: PvrScene::new(),
            active_ta_isp_base: 0,
            stashed_scenes: Vec::new(),
            tex_cache: TextureCache::new(),
            dirty: VramDirtyTracker::new(),
            last_palette_sub_hashes: [0; 64],
            palette_hashes_init: false,
            palette_dirty: true,
            sw_raster: SoftwareRasterizer::new(),
            gpu_textures: HashMap::new(),
            slot_in_use: [false; MAX_GPU_TEXTURES],
            tex_clock: 0,
            reset_tex_cache_flag: true,
            has_3d_frame: false,
            fb_r_active_range: (0, 0),
            last_3d_header: [0; 40],
            last_3d_fog: [0; 128],
            last_3d_body: Vec::new(),
            last_3d_dims: (640, 480),
            sprite_verts: Vec::new(),
            gpu_verts: Vec::new(),
            gpu_indices: Vec::new(),
            mod_verts: Vec::new(),
            draw_ops: Vec::new(),
            mod_ops: Vec::new(),
            pending_tex_uploads: HashMap::new(),
            upload_buf_pool: Vec::new(),
            scanout_2d: PvrFrame::default(),
            ta_packets: 0,
            renders: 0,
        }
    }

    /// Requests full browser texture-cache re-sync (e.g. after WebGPU context loss).
    pub fn request_full_sync(&mut self) {
        self.gpu_textures.clear();
        self.slot_in_use.fill(false);
        self.pending_tex_uploads.clear();
        self.reset_tex_cache_flag = true;
    }

    /// Returns the total number of 3D `STARTRENDER` passes encoded so far.
    #[inline]
    #[must_use]
    pub const fn renders(&self) -> u64 {
        self.renders
    }

    /// Returns the total number of 32-byte TA FIFO packets parsed so far.
    #[inline]
    #[must_use]
    pub const fn ta_packets(&self) -> u64 {
        self.ta_packets
    }

    fn update_fb_r_range(&mut self) {
        let fb_r_ctrl = self.regs.fb_r_ctrl();
        if !fb_r_ctrl.enable {
            self.fb_r_active_range = (0, 0);
            return;
        }
        let fb_r_size = self.regs.get(reg_offset::FB_R_SIZE);
        let h = ((fb_r_size >> 10) & 0x3FF) + 1;
        let mod_words = ((fb_r_size >> 20) & 0x3FF).max(1);
        let line_words = (fb_r_size & 0x3FF) + 1;
        let stride_bytes = (line_words + mod_words - 1) * 4;
        let sof1 = self.regs.get(reg_offset::FB_R_SOF1) & 0x007F_FFFC;
        self.fb_r_active_range = (sof1, h.saturating_mul(stride_bytes));
    }

    fn check_palette_hash(&mut self, palette: &[u32; 1024]) {
        for (bank, chunk) in palette.as_chunks::<16>().0.iter().enumerate() {
            let mut bytes = [0u8; 64];
            for (i, &w) in chunk.iter().enumerate() {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            let h = fnv1a_hash64(&bytes);
            if !self.palette_hashes_init || self.last_palette_sub_hashes[bank] != h {
                self.last_palette_sub_hashes[bank] = h;
                self.dirty.mark_palette_sub_dirty(bank);
            }
        }
        self.palette_hashes_init = true;
    }

    fn intern_texture(
        &mut self,
        (tcw, tsp): (TcwWord, TspWord),
        scene: &PvrScene,
        vram: &[u8],
        palette: &[u32; 1024],
        extras: &mut RenderExtras<'_>,
        frame_start_clock: u64,
    ) -> u32 {
        let key = TextureCacheKey::new(tcw, tsp, scene.text_stride_pixels, scene.palette_format);
        let decoded = self.tex_cache.get_or_decode_with_extras(
            tcw,
            tsp,
            scene.text_stride_pixels,
            scene.palette_format,
            vram,
            palette,
            &self.dirty,
            extras,
        );
        let hash = decoded.content_hash;
        let w = decoded.width;
        let h = decoded.height;
        self.tex_clock = self.tex_clock.wrapping_add(1);
        let now = self.tex_clock;

        if let Some(entry) = self.gpu_textures.get_mut(&key) {
            entry.last_used = now;
            if entry.content_hash == hash && entry.width == w && entry.height == h {
                return entry.slot;
            }
            entry.content_hash = hash;
            entry.width = w;
            entry.height = h;
            let slot = entry.slot;
            let mut rgba = self.upload_buf_pool.pop().unwrap_or_default();
            rgba.clear();
            rgba.extend_from_slice(&decoded.rgba);
            if let Some(old) = self
                .pending_tex_uploads
                .insert(slot, PendingTexUpload { slot, width: w, height: h, rgba })
                && self.upload_buf_pool.len() < 8
            {
                self.upload_buf_pool.push(old.rgba);
            }
            return slot;
        }

        // Allocate a free slot or evict the least-recently-used slot from a prior frame.
        let slot = if let Some(free) = self.slot_in_use.iter().position(|&used| !used) {
            self.slot_in_use[free] = true;
            free as u32
        } else if let Some((&evict_key, evict_slot)) = self
            .gpu_textures
            .iter()
            .filter(|(_, e)| e.last_used <= frame_start_clock)
            .min_by_key(|(_, e)| e.last_used)
            .map(|(k, e)| (k, e.slot))
        {
            self.gpu_textures.remove(&evict_key);
            evict_slot
        } else if let Some((&evict_key, evict_slot)) =
            self.gpu_textures.iter().min_by_key(|(_, e)| e.last_used).map(|(k, e)| (k, e.slot))
        {
            self.gpu_textures.remove(&evict_key);
            evict_slot
        } else {
            0
        };

        self.gpu_textures
            .insert(key, TexSlot { slot, content_hash: hash, width: w, height: h, last_used: now });
        let mut rgba = self.upload_buf_pool.pop().unwrap_or_default();
        rgba.clear();
        rgba.extend_from_slice(&decoded.rgba);
        if let Some(old) = self
            .pending_tex_uploads
            .insert(slot, PendingTexUpload { slot, width: w, height: h, rgba })
            && self.upload_buf_pool.len() < 8
        {
            self.upload_buf_pool.push(old.rgba);
        }
        slot
    }

    fn encode_3d_scene(
        &mut self,
        scene: &PvrScene,
        vram: &[u8],
        palette: &[u32; 1024],
        extras: &mut RenderExtras<'_>,
    ) {
        let ws_scale = extras.widescreen_scale();
        let (min_x, max_x, min_y, max_y, base_w, base_h) = resolve_render_bounds(scene, ws_scale);
        let scale = u32::from(self.config.render_scale.clamp(1, 8));
        let scaled_w = (base_w * scale).min(4096);
        let scaled_h = (base_h * scale).min(4096);
        let eff_scale_x = scaled_w as f32 / base_w.max(1) as f32;

        self.sprite_verts.clear();
        self.gpu_verts.clear();
        self.gpu_indices.clear();
        self.mod_verts.clear();
        self.draw_ops.clear();
        self.mod_ops.clear();

        let has_ws = ws_scale.is_some();
        if has_ws {
            self.sprite_verts.resize(scene.vertices.len(), false);
            for g in scene
                .opaque
                .iter()
                .chain(scene.punch_through.iter())
                .chain(scene.translucent.iter())
            {
                if g.params.is_sprite {
                    let s = g.index_start as usize;
                    let e = (s + g.index_count as usize).min(scene.indices.len());
                    for &vi in &scene.indices[s..e] {
                        if let Some(slot) = self.sprite_verts.get_mut(vi as usize) {
                            *slot = true;
                        }
                    }
                }
            }
        }

        // Exact power-of-two screen-linear 1/W -> [0, 1] normalization (matches dc-pvr-vk).
        let mut max_inv_w = 1.0_f32;
        for v in &scene.vertices {
            if v.inv_w.is_finite() && v.inv_w > max_inv_w {
                max_inv_w = v.inv_w;
            }
        }
        for t in &scene.opaque_mod_triangles {
            for v in t.verts {
                if v[2].is_finite() && v[2] > max_inv_w {
                    max_inv_w = v[2];
                }
            }
        }
        if scene.background.present
            && scene.background.depth.is_finite()
            && scene.background.depth > max_inv_w
        {
            max_inv_w = scene.background.depth;
        }
        let max_clamped = max_inv_w.clamp(1.0, 1.0e6);
        let exp = (((max_clamped.to_bits() >> 23) & 0xFF) as i32) - 127;
        let mut inv_z_scale = 0.5_f32.powi(exp + 1);
        if max_clamped * inv_z_scale > 0.999 {
            inv_z_scale *= 0.5;
        }

        let vp_w = base_w as f32;
        self.gpu_verts.reserve(scene.vertices.len() + 4);
        for (vi, v) in scene.vertices.iter().enumerate() {
            let x = if has_ws {
                apply_widescreen_x(v.x, v.inv_w, vp_w, self.sprite_verts[vi], ws_scale)
            } else {
                v.x
            };
            let ndc_z = (v.inv_w.max(0.0) * inv_z_scale).clamp(0.0, 1.0);
            self.gpu_verts.push([
                x,
                v.y,
                v.inv_w,
                ndc_z,
                v.u,
                v.v,
                v.u1,
                v.v1,
                v.base_color[0],
                v.base_color[1],
                v.base_color[2],
                v.base_color[3],
                v.offset_color[0],
                v.offset_color[1],
                v.offset_color[2],
                v.offset_color[3],
                v.base_color1[0],
                v.base_color1[1],
                v.base_color1[2],
                v.base_color1[3],
                v.offset_color1[0],
                v.offset_color1[1],
                v.offset_color1[2],
                v.offset_color1[3],
            ]);
        }

        // Background plane: either solid clear or textured/gouraud fullscreen quad.
        let (clear_color, has_bg_quad, bg_range) = if scene.background.present {
            let bg = &scene.background;
            let solid_untex = !bg.isp.texture
                && colors_equal(bg.vertices[0].base_color, bg.vertices[1].base_color)
                && colors_equal(bg.vertices[0].base_color, bg.vertices[2].base_color);
            if solid_untex {
                let mut c = bg.vertices[0].base_color;
                if !bg.tsp.use_alpha {
                    c[3] = 1.0;
                }
                (c, false, (0u32, 0u32))
            } else {
                let b_idx = self.gpu_verts.len() as u32;
                let z = bg.depth.max(0.0);
                let ndc_z = (z * inv_z_scale).clamp(0.0, 1.0);
                let push_bg_v = |dst: &mut Vec<[f32; 24]>,
                                 x: f32,
                                 y: f32,
                                 u: f32,
                                 v: f32,
                                 base: [f32; 4],
                                 off: [f32; 4]| {
                    dst.push([
                        x, y, z, ndc_z, u, v, 0.0, 0.0, base[0], base[1], base[2], base[3], off[0],
                        off[1], off[2], off[3], 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                    ]);
                };
                push_bg_v(
                    &mut self.gpu_verts,
                    0.0,
                    0.0,
                    bg.vertices[0].u,
                    bg.vertices[0].v,
                    bg.vertices[0].base_color,
                    bg.vertices[0].offset_color,
                );
                push_bg_v(
                    &mut self.gpu_verts,
                    base_w as f32,
                    0.0,
                    bg.vertices[1].u,
                    bg.vertices[1].v,
                    bg.vertices[1].base_color,
                    bg.vertices[1].offset_color,
                );
                push_bg_v(
                    &mut self.gpu_verts,
                    base_w as f32,
                    base_h as f32,
                    bg.vertices[2].u,
                    bg.vertices[2].v,
                    bg.vertices[2].base_color,
                    bg.vertices[2].offset_color,
                );
                push_bg_v(
                    &mut self.gpu_verts,
                    0.0,
                    base_h as f32,
                    bg.vertices[0].u,
                    bg.vertices[2].v,
                    bg.vertices[2].base_color,
                    bg.vertices[2].offset_color,
                );
                let first = self.gpu_indices.len() as u32;
                self.gpu_indices.extend_from_slice(&[
                    b_idx,
                    b_idx + 1,
                    b_idx + 2,
                    b_idx,
                    b_idx + 2,
                    b_idx + 3,
                ]);
                (bg.clear_color, true, (first, 6u32))
            }
        } else {
            (scene.background.clear_color, false, (0u32, 0u32))
        };

        let frame_start_clock = self.tex_clock;
        if has_bg_quad {
            let bg = &scene.background;
            let tex_slot = if bg.isp.texture {
                self.intern_texture(
                    (bg.tcw, bg.tsp),
                    scene,
                    vram,
                    palette,
                    extras,
                    frame_start_clock,
                )
            } else {
                u32::MAX
            };
            let bg_params =
                PolygonParams { isp: bg.isp, tsp: bg.tsp, tcw: bg.tcw, ..PolygonParams::default() };
            let (flags, clip_packed, oit_meta, state_bits) =
                pack_draw_params(bg_params, self.config, false, false, 0);
            self.draw_ops.push(PacketDrawOp {
                pass: PASS_BG_QUAD,
                first_index: bg_range.0,
                index_count: bg_range.1,
                tex_slot,
                flags,
                user_clip: clip_packed,
                oit_meta,
                state_bits,
                reserved: 0,
            });
        }

        // Helper to append indices (rotating flat provoking vertex to first) + draw op.
        let mut draw_seq = 0u32;
        let mut two_vol_ops: Vec<PacketDrawOp> = Vec::new();
        for g in &scene.opaque {
            let (first, count) = append_group_indices(scene, g, &mut self.gpu_indices);
            if count == 0 {
                continue;
            }
            let tex_slot = if g.params.isp.texture {
                self.intern_texture(
                    (g.params.tcw, g.params.tsp),
                    scene,
                    vram,
                    palette,
                    extras,
                    frame_start_clock,
                )
            } else {
                u32::MAX
            };
            let (flags, clip_packed, oit_meta, state_bits) =
                pack_draw_params(g.params, self.config, false, false, draw_seq);
            draw_seq = draw_seq.wrapping_add(1);
            self.draw_ops.push(PacketDrawOp {
                pass: PASS_OPAQUE,
                first_index: first,
                index_count: count,
                tex_slot,
                flags,
                user_clip: clip_packed,
                oit_meta,
                state_bits,
                reserved: 0,
            });
            if g.params.two_volume {
                let tex1_slot = if g.params.isp.texture {
                    self.intern_texture(
                        (g.params.tcw1, g.params.tsp1),
                        scene,
                        vram,
                        palette,
                        extras,
                        frame_start_clock,
                    )
                } else {
                    u32::MAX
                };
                let (flags1, clip1, oit1, state1) =
                    pack_draw_params(g.params, self.config, false, true, draw_seq);
                draw_seq = draw_seq.wrapping_add(1);
                two_vol_ops.push(PacketDrawOp {
                    pass: PASS_OPAQUE_TWO_VOL,
                    first_index: first,
                    index_count: count,
                    tex_slot: tex1_slot,
                    flags: flags1,
                    user_clip: clip1,
                    oit_meta: oit1,
                    state_bits: state1,
                    reserved: 0,
                });
            }
        }

        for g in &scene.punch_through {
            let (first, count) = append_group_indices(scene, g, &mut self.gpu_indices);
            if count == 0 {
                continue;
            }
            let tex_slot = if g.params.isp.texture {
                self.intern_texture(
                    (g.params.tcw, g.params.tsp),
                    scene,
                    vram,
                    palette,
                    extras,
                    frame_start_clock,
                )
            } else {
                u32::MAX
            };
            let (flags, clip_packed, oit_meta, state_bits) =
                pack_draw_params(g.params, self.config, true, false, draw_seq);
            draw_seq = draw_seq.wrapping_add(1);
            self.draw_ops.push(PacketDrawOp {
                pass: PASS_PUNCH_THROUGH,
                first_index: first,
                index_count: count,
                tex_slot,
                flags,
                user_clip: clip_packed,
                oit_meta,
                state_bits,
                reserved: 0,
            });
        }

        // Opaque modifier volumes (hardware stencil shadows).
        let has_modvols =
            !scene.opaque_modifiers.is_empty() && !scene.opaque_mod_triangles.is_empty();
        if has_modvols {
            for t in &scene.opaque_mod_triangles {
                for v in t.verts {
                    let x = if has_ws {
                        apply_widescreen_x(v[0], v[2], vp_w, false, ws_scale)
                    } else {
                        v[0]
                    };
                    let ndc_z = (v[2].max(0.0) * inv_z_scale).clamp(0.0, 1.0);
                    self.mod_verts.push([x, v[1], ndc_z]);
                }
            }
            for m in &scene.opaque_modifiers {
                let first_v = m.first_tri * 3;
                let count_v = m.tri_count * 3;
                let kind_bits = match m.mode {
                    ModifierVolumeMode::Normal => 0u32,
                    ModifierVolumeMode::InclusionLast => 1u32,
                    ModifierVolumeMode::ExclusionLast => 2u32,
                };
                let cull_bits = (m.culling_mode as u32 & 3) << 2;
                self.mod_ops.push(PacketModOp {
                    first_vertex: first_v,
                    vertex_count: count_v,
                    mode: kind_bits | cull_bits,
                });
            }
            if !scene.simple_shadow {
                self.draw_ops.extend_from_slice(&two_vol_ops);
            }
        }

        // Translucent list (List 2).
        let mut sub_ranges: Vec<(u32, u32)> = Vec::new();
        for g in &scene.translucent {
            let (first, count) = append_group_indices(scene, g, &mut self.gpu_indices);
            if count == 0 {
                continue;
            }
            let tex_slot = if g.params.isp.texture {
                self.intern_texture(
                    (g.params.tcw, g.params.tsp),
                    scene,
                    vram,
                    palette,
                    extras,
                    frame_start_clock,
                )
            } else {
                u32::MAX
            };
            if scene.autosort && self.config.per_pixel_oit {
                split_coplanar_oit_ranges(scene, first, g, &mut sub_ranges);
            } else {
                sub_ranges.clear();
                sub_ranges.push((first, count));
            }
            for &(sub_first, sub_count) in &sub_ranges {
                let (flags, clip_packed, oit_meta, state_bits) =
                    pack_draw_params(g.params, self.config, false, false, draw_seq);
                draw_seq = draw_seq.wrapping_add(1);
                self.draw_ops.push(PacketDrawOp {
                    pass: PASS_TRANSLUCENT,
                    first_index: sub_first,
                    index_count: sub_count,
                    tex_slot,
                    flags,
                    user_clip: clip_packed,
                    oit_meta,
                    state_bits,
                    reserved: 0,
                });
            }
        }

        // Serialize 3D header, fog table, and geometry/ops body separately from
        // `pending_tex_uploads`, which drains only when `write_gpu_packet` emits.
        let mut pkt_flags = PVR2_FLAG_HAS_3D;
        if self.config.fxaa {
            pkt_flags |= PVR2_FLAG_FXAA;
        }
        if has_bg_quad {
            pkt_flags |= PVR2_FLAG_HAS_BG_QUAD;
        }
        if has_modvols {
            pkt_flags |= PVR2_FLAG_HAS_MODVOLS;
        }
        if self.config.per_pixel_oit {
            pkt_flags |= PVR2_FLAG_PER_PIXEL_OIT;
        }
        if scene.autosort {
            pkt_flags |= PVR2_FLAG_AUTOSORT;
        }
        if scene.simple_shadow {
            pkt_flags |= PVR2_FLAG_SIMPLE_SHADOW;
        }
        let bg_depth_ndc = if scene.background.present {
            (scene.background.depth.max(0.0) * inv_z_scale).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let sc_x = (min_x * scale).min(scaled_w.saturating_sub(1));
        let sc_y = (min_y * scale).min(scaled_h.saturating_sub(1));
        let sc_w = ((max_x - min_x + 1) * scale).min(scaled_w.saturating_sub(sc_x)).max(1);
        let sc_h = ((max_y - min_y + 1) * scale).min(scaled_h.saturating_sub(sc_y)).max(1);

        let h = &mut self.last_3d_header;
        h[0] = u32::from_le_bytes(PVR2_FORMAT);
        h[1] = PVR2_VERSION;
        h[2] = pkt_flags;
        h[3] = base_w;
        h[4] = base_h;
        h[5] = scaled_w;
        h[6] = scaled_h;
        h[7] = scale;
        h[8] = clear_color[0].to_bits();
        h[9] = clear_color[1].to_bits();
        h[10] = clear_color[2].to_bits();
        h[11] = clear_color[3].to_bits();
        h[12] = scene.fog_density.to_bits();
        h[13] = (f32::from(scene.pt_alpha_ref) / 255.0).to_bits();
        h[14] = scene.shadow_scale.to_bits();
        h[15] = u32::from(self.config.anisotropy.max(1));
        h[16] = scene.fog_col_ram[0].to_bits();
        h[17] = scene.fog_col_ram[1].to_bits();
        h[18] = scene.fog_col_ram[2].to_bits();
        h[19] = bg_depth_ndc.to_bits();
        h[20] = scene.fog_col_vert[0].to_bits();
        h[21] = scene.fog_col_vert[1].to_bits();
        h[22] = scene.fog_col_vert[2].to_bits();
        h[23] = eff_scale_x.to_bits();
        h[24] = scene.fog_clamp_min[0].to_bits();
        h[25] = scene.fog_clamp_min[1].to_bits();
        h[26] = scene.fog_clamp_min[2].to_bits();
        h[27] = scene.fog_clamp_min[3].to_bits();
        h[28] = scene.fog_clamp_max[0].to_bits();
        h[29] = scene.fog_clamp_max[1].to_bits();
        h[30] = scene.fog_clamp_max[2].to_bits();
        h[31] = scene.fog_clamp_max[3].to_bits();
        h[32] = 0; // tex_upload_count filled dynamically in write_gpu_packet
        h[33] = self.gpu_verts.len() as u32;
        h[34] = self.gpu_indices.len() as u32;
        h[35] = self.mod_verts.len() as u32;
        h[36] = self.draw_ops.len() as u32;
        h[37] = self.mod_ops.len() as u32;
        h[38] = (sc_x & 0xFFFF) | ((sc_y & 0xFFFF) << 16);
        h[39] = (sc_w & 0xFFFF) | ((sc_h & 0xFFFF) << 16);

        self.last_3d_fog = scene.fog_table;

        let body_bytes = self.gpu_verts.len() * PVR2_VERTEX_BYTES
            + self.gpu_indices.len() * 4
            + self.mod_verts.len() * 12
            + self.draw_ops.len() * PVR2_DRAW_OP_BYTES
            + self.mod_ops.len() * PVR2_MOD_OP_BYTES;
        self.last_3d_body.clear();
        self.last_3d_body.resize(body_bytes, 0);
        let mut cursor = 0usize;
        let dst = &mut self.last_3d_body;

        // Vertices (96 bytes each)
        for v in &self.gpu_verts {
            let chunk = &mut dst[cursor..cursor + PVR2_VERTEX_BYTES];
            for (i, &f) in v.iter().enumerate() {
                chunk[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
            }
            cursor += PVR2_VERTEX_BYTES;
        }

        // Indices
        for &idx in &self.gpu_indices {
            dst[cursor..cursor + 4].copy_from_slice(&idx.to_le_bytes());
            cursor += 4;
        }

        // Modifier volume vertices (12 bytes each)
        for mv in &self.mod_verts {
            dst[cursor..cursor + 4].copy_from_slice(&mv[0].to_le_bytes());
            dst[cursor + 4..cursor + 8].copy_from_slice(&mv[1].to_le_bytes());
            dst[cursor + 8..cursor + 12].copy_from_slice(&mv[2].to_le_bytes());
            cursor += 12;
        }

        // Draw ops (36 bytes each)
        for op in &self.draw_ops {
            let c = &mut dst[cursor..cursor + PVR2_DRAW_OP_BYTES];
            c[0..4].copy_from_slice(&op.pass.to_le_bytes());
            c[4..8].copy_from_slice(&op.first_index.to_le_bytes());
            c[8..12].copy_from_slice(&op.index_count.to_le_bytes());
            c[12..16].copy_from_slice(&op.tex_slot.to_le_bytes());
            c[16..20].copy_from_slice(&op.flags.to_le_bytes());
            c[20..24].copy_from_slice(&op.user_clip.to_le_bytes());
            c[24..28].copy_from_slice(&op.oit_meta.to_le_bytes());
            c[28..32].copy_from_slice(&op.state_bits.to_le_bytes());
            c[32..36].copy_from_slice(&op.reserved.to_le_bytes());
            cursor += PVR2_DRAW_OP_BYTES;
        }

        // Modifier ops (12 bytes each)
        for mo in &self.mod_ops {
            dst[cursor..cursor + 4].copy_from_slice(&mo.first_vertex.to_le_bytes());
            dst[cursor + 4..cursor + 8].copy_from_slice(&mo.vertex_count.to_le_bytes());
            dst[cursor + 8..cursor + 12].copy_from_slice(&mo.mode.to_le_bytes());
            cursor += 12;
        }
        debug_assert_eq!(cursor, body_bytes);

        self.last_3d_dims = (scaled_w, scaled_h);
    }

    /// Writes the latest `"PVR2"` GPU command packet (3D scene or direct 2D CPU
    /// VRAM scanout) into `out`, returning the target `(width, height)`.
    pub fn write_gpu_packet(&mut self, vram: &[u8], out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.write_gpu_packet_with_vmu(vram, 0, &[], out)
    }

    /// Writes the latest `"PVR2"` GPU command packet plus an optional trailing
    /// VMU LCD overlay payload (`vmu_mode` in `1..=4`, up to 4 active 48x32
    /// 1bpp LCD bitmaps) into `out`, returning the target `(width, height)`.
    pub fn write_gpu_packet_with_vmu(
        &mut self,
        vram: &[u8],
        vmu_mode: u8,
        vmu_lcds: &[[u8; 192]],
        out: &mut Vec<u8>,
    ) -> Option<(u32, u32)> {
        out.clear();
        let vmu_count = if (1..=4).contains(&vmu_mode) { vmu_lcds.len().min(4) } else { 0 };
        let vmu_bytes = if vmu_count > 0 { 4 + vmu_count * 192 } else { 0 };

        let fb_ctrl = self.regs.fb_r_ctrl();
        if self.has_3d_frame
            && !self.regs.vo_blank_video()
            && (fb_ctrl.enable || self.renders > 0)
            && self.last_3d_header[0] == u32::from_le_bytes(PVR2_FORMAT)
        {
            let mut hdr = self.last_3d_header;
            if self.reset_tex_cache_flag {
                hdr[2] |= PVR2_FLAG_RESET_TEX_CACHE;
                self.reset_tex_cache_flag = false;
            }
            if vmu_count > 0 {
                hdr[2] |= PVR2_FLAG_HAS_VMU_OVERLAY;
            }
            let upload_count = self.pending_tex_uploads.len();
            hdr[32] = upload_count as u32;
            let tex_bytes: usize =
                self.pending_tex_uploads.values().map(|u| 16 + u.rgba.len()).sum();
            out.reserve(
                PVR2_HEADER_BYTES
                    + PVR2_FOG_TABLE_BYTES
                    + tex_bytes
                    + self.last_3d_body.len()
                    + vmu_bytes,
            );
            for w in hdr {
                push_u32(out, w);
            }
            for &fw in &self.last_3d_fog {
                push_u32(out, fw);
            }
            for (_, u) in self.pending_tex_uploads.drain() {
                push_u32(out, u.slot);
                push_u32(out, u.width);
                push_u32(out, u.height);
                push_u32(out, u.rgba.len() as u32);
                out.extend_from_slice(&u.rgba);
                if self.upload_buf_pool.len() < 8 {
                    self.upload_buf_pool.push(u.rgba);
                }
            }
            out.extend_from_slice(&self.last_3d_body);
            if vmu_count > 0 {
                push_u32(out, u32::from(vmu_mode & 7) | ((vmu_count as u32 & 7) << 8));
                for lcd in &vmu_lcds[..vmu_count] {
                    out.extend_from_slice(lcd);
                }
            }
            return Some(self.last_3d_dims);
        }

        // Direct 2D CPU VRAM scanout fallback (Dreamcast HLE BIOS / 2D titles / FMV).
        scanout_display_rgba(&self.regs, self.config, vram, &mut self.scanout_2d);
        let w = self.scanout_2d.width.max(1);
        let h = self.scanout_2d.height.max(1);
        let scale = u32::from(self.config.render_scale.clamp(1, 8));
        let mut pkt_flags = PVR2_FLAG_HAS_2D_FRAME;
        if self.reset_tex_cache_flag {
            pkt_flags |= PVR2_FLAG_RESET_TEX_CACHE;
            self.reset_tex_cache_flag = false;
        }
        if vmu_count > 0 {
            pkt_flags |= PVR2_FLAG_HAS_VMU_OVERLAY;
        }

        out.reserve(
            PVR2_HEADER_BYTES + PVR2_FOG_TABLE_BYTES + self.scanout_2d.rgba.len() + vmu_bytes,
        );
        out.extend_from_slice(&PVR2_FORMAT); // 0
        push_u32(out, PVR2_VERSION); // 1
        push_u32(out, pkt_flags); // 2
        push_u32(out, w); // 3
        push_u32(out, h); // 4
        push_u32(out, w); // 5
        push_u32(out, h); // 6
        push_u32(out, scale); // 7
        for _ in 8..38 {
            push_u32(out, 0);
        }
        push_u32(out, w); // 38 fb2d_w
        push_u32(out, h); // 39 fb2d_h
        for &fw in &self.regs.fog_table {
            push_u32(out, fw);
        }
        out.extend_from_slice(&self.scanout_2d.rgba);
        if vmu_count > 0 {
            push_u32(out, u32::from(vmu_mode & 7) | ((vmu_count as u32 & 7) << 8));
            for lcd in &vmu_lcds[..vmu_count] {
                out.extend_from_slice(lcd);
            }
        }
        Some((w, h))
    }
}

impl PvrBackend for PacketPvrBackend {
    fn name(&self) -> &'static str {
        "WebGPU/WebGL2"
    }

    fn set_config(&mut self, config: PvrRenderConfig) {
        self.config = config;
    }

    fn config(&self) -> PvrRenderConfig {
        self.config
    }

    fn on_vram_write(&mut self, offset: u32, len: u32) {
        self.dirty.mark_dirty_32(offset, len);
        if self.has_3d_frame {
            let (sof, fb_bytes) = self.fb_r_active_range;
            if fb_bytes > 0
                && offset < sof.saturating_add(fb_bytes)
                && offset.saturating_add(len) > sof
            {
                self.has_3d_frame = false;
            }
        }
    }

    fn submit_ta_packet(&mut self, packet: &[u8; 32], _vram: &[u8]) {
        self.ta_packets = self.ta_packets.wrapping_add(1);
        let _ = self.ta.submit_packet(packet, &mut self.scene);
    }

    fn start_render(&mut self, vram: &mut [u8], palette: &[u32; 1024]) {
        let mut none = ExtraHooks::default();
        PvrBackend::start_render_with_extras(self, vram, palette, &mut none);
    }

    fn start_render_with_extras(
        &mut self,
        vram: &mut [u8],
        palette: &[u32; 1024],
        extras: &mut ExtraHooks,
    ) {
        if self.palette_dirty || !self.palette_hashes_init {
            self.check_palette_hash(palette);
            self.palette_dirty = false;
        }
        let param_base = self.regs.get(reg_offset::PARAM_BASE) & 0x007F_FFFC;
        let use_stashed = param_base != self.active_ta_isp_base
            && self.stashed_scenes.iter().any(|(b, _)| *b == param_base);
        let mut render_scene = if use_stashed {
            self.stashed_scenes
                .iter_mut()
                .find(|(b, _)| *b == param_base)
                .map_or_else(|| std::mem::take(&mut self.scene), |(_, s)| std::mem::take(s))
        } else {
            std::mem::take(&mut self.scene)
        };
        render_scene.populate_render_state(&self.regs, vram);
        let mut render_extras = RenderExtras::from_hooks(extras);

        if render_scene.fb_w_64bit {
            // Off-screen 64-bit Render-To-Texture: rasterize synchronously into 64-bit VRAM
            // on CPU so subsequent display passes sample the exact RTT texture immediately.
            self.sw_raster.render_scene_with_extras(
                &render_scene,
                self.config,
                vram,
                palette,
                &mut self.tex_cache,
                &mut self.dirty,
                &mut render_extras,
            );
            let (min_x, max_x, min_y, max_y, _, _) = resolve_render_bounds(&render_scene, None);
            let bpp = render_scene.fb_w_ctrl.pack_mode.bytes_per_pixel();
            let clip_h = (max_y.saturating_sub(min_y) + 1) as usize;
            let stride = if render_scene.fb_w_linestride_bytes > 0 {
                render_scene.fb_w_linestride_bytes
            } else {
                (max_x.saturating_sub(min_x) + 1) as usize * bpp
            };
            let span = (clip_h * stride).max(bpp) as u32;
            self.dirty.mark_dirty_64(render_scene.fb_w_sof1, span);
        } else {
            self.encode_3d_scene(&render_scene, vram, palette, &mut render_extras);
            self.has_3d_frame = true;
            self.renders = self.renders.wrapping_add(1);
        }

        // Put scene back so TA state & savestates stay intact.
        if use_stashed {
            if let Some((_, slot)) = self.stashed_scenes.iter_mut().find(|(b, _)| *b == param_base)
            {
                *slot = render_scene;
            }
        } else {
            self.scene = render_scene;
        }
    }

    fn sync_regs(&mut self, regs: &[u32; 128], fog_table: &[u32; 128]) {
        let new_regs = PvrRegs { core: *regs, fog_table: *fog_table };
        if self.regs.palette_format() != new_regs.palette_format() {
            self.dirty.mark_palette_dirty();
            self.palette_dirty = true;
        }
        self.regs = new_regs;
        self.update_fb_r_range();
    }

    fn list_init(&mut self) {
        let new_base = self.regs.get(reg_offset::TA_ISP_BASE) & 0x007F_FFFC;
        if new_base != self.active_ta_isp_base && self.scene.has_geometry() {
            let finished = std::mem::take(&mut self.scene);
            let base = self.active_ta_isp_base;
            if let Some(pos) = self.stashed_scenes.iter().position(|(b, _)| *b == base) {
                self.stashed_scenes.remove(pos);
            }
            if self.stashed_scenes.len() >= 8 {
                self.stashed_scenes.remove(0);
            }
            self.stashed_scenes.push((base, finished));
        }
        self.stashed_scenes.retain(|(b, _)| *b != new_base);
        self.active_ta_isp_base = new_base;
        self.ta.list_init(&mut self.scene);
    }

    fn ta_soft_reset(&mut self) {
        if self.scene.has_geometry() {
            let finished = std::mem::take(&mut self.scene);
            let base = self.active_ta_isp_base;
            if let Some(pos) = self.stashed_scenes.iter().position(|(b, _)| *b == base) {
                self.stashed_scenes.remove(pos);
            }
            if self.stashed_scenes.len() >= 8 {
                self.stashed_scenes.remove(0);
            }
            self.stashed_scenes.push((base, finished));
        }
        self.ta.list_init(&mut self.scene);
    }

    fn list_continue(&mut self) {
        self.ta.list_continue();
    }

    fn notify_palette_write(&mut self) {
        self.palette_dirty = true;
    }

    fn invalidate_caches(&mut self) {
        self.ta.list_init(&mut self.scene);
        self.active_ta_isp_base = 0;
        self.stashed_scenes.clear();
        self.dirty.invalidate_all();
        self.tex_cache.clear();
        self.gpu_textures.clear();
        self.slot_in_use.fill(false);
        self.pending_tex_uploads.clear();
        self.reset_tex_cache_flag = true;
        self.last_palette_sub_hashes.fill(0);
        self.palette_hashes_init = false;
        self.palette_dirty = true;
        self.has_3d_frame = false;
        self.last_3d_header.fill(0);
        self.last_3d_body.clear();
    }

    fn restore_ta_state(&mut self, snapshot: &dyn Any) {
        if let Some(snap) = snapshot.downcast_ref::<PvrTaSnapshot>() {
            self.ta = snap.ta.clone();
            self.scene = snap.scene.clone();
            self.active_ta_isp_base = snap.active_ta_isp_base;
            self.stashed_scenes = snap.stashed_scenes.clone();
        }
    }

    fn read_display_rgba(&mut self, vram: &[u8], out: &mut PvrFrame) {
        scanout_display_rgba(&self.regs, self.config, vram, out);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn append_group_indices(scene: &PvrScene, g: &SceneDrawGroup, dst: &mut Vec<u32>) -> (u32, u32) {
    let first = dst.len() as u32;
    let s = g.index_start as usize;
    let e = (s + g.index_count as usize).min(scene.indices.len());
    let flat = !g.params.isp.gouraud || g.params.is_sprite;
    for tri in scene.indices[s..e].as_chunks::<3>().0 {
        if flat {
            dst.extend_from_slice(&[tri[2], tri[0], tri[1]]);
        } else {
            dst.extend_from_slice(tri);
        }
    }
    (first, dst.len() as u32 - first)
}

fn pack_draw_params(
    params: PolygonParams,
    config: PvrRenderConfig,
    punch_through: bool,
    two_volume_pass: bool,
    draw_seq: u32,
) -> (u32, u32, u32, u32) {
    let tsp = if two_volume_pass { params.tsp1 } else { params.tsp };
    let mut f = 0u32;
    if params.isp.texture {
        f |= 1 << 0;
    }
    if params.isp.offset {
        f |= 1 << 1;
    }
    if tsp.use_alpha {
        f |= 1 << 2;
    }
    if tsp.ignore_tex_alpha {
        f |= 1 << 3;
    }
    if tsp.color_clamp {
        f |= 1 << 4;
    }
    if punch_through {
        f |= 1 << 5;
    }
    if tsp.flip_u {
        f |= 1 << 6;
    }
    if tsp.flip_v {
        f |= 1 << 7;
    }
    if tsp.clamp_u {
        f |= 1 << 8;
    }
    if tsp.clamp_v {
        f |= 1 << 9;
    }
    if params.shadow_affected {
        f |= 1 << 10;
    }
    if params.two_volume {
        f |= 1 << 11;
    }
    if !params.isp.gouraud || params.is_sprite {
        f |= 1 << 12;
    }
    f |= (tsp.shading_mode as u32 & 3) << 13;
    f |= (tsp.fog_mode as u32 & 3) << 15;
    f |= (params.user_clip_mode as u32 & 3) << 17;
    if two_volume_pass {
        f |= 1 << 19;
    }

    let r = params.user_clip_rect;
    let clip_packed = (r.min_x & 0xFF)
        | ((r.min_y & 0xFF) << 8)
        | ((r.max_x & 0xFF) << 16)
        | ((r.max_y & 0xFF) << 24);

    let oit_meta = (tsp.src_blend as u32 & 7)
        | ((tsp.dst_blend as u32 & 7) << 3)
        | (u32::from(tsp.src_select) << 6)
        | (u32::from(tsp.dst_select) << 7)
        | ((draw_seq & 0xFFFF) << 8);

    let bilinear = match config.texture_filter {
        TextureFilter::Native => tsp.filter_mode != FilterMode::Point,
        TextureFilter::Bilinear => true,
        TextureFilter::Nearest => false,
    };
    let cull = if params.is_sprite { CullingMode::None } else { params.isp.culling_mode };
    let state_bits = (params.isp.depth_mode as u32 & 7)
        | (u32::from(!params.isp.z_write_disable) << 3)
        | ((cull as u32 & 3) << 4)
        | (u32::from(bilinear) << 6)
        | (u32::from(params.shadow_affected) << 7);

    (f, clip_packed, oit_meta, state_bits)
}

#[inline]
fn colors_equal(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-4
        && (a[1] - b[1]).abs() < 1e-4
        && (a[2] - b[2]).abs() < 1e-4
        && (a[3] - b[3]).abs() < 1e-4
}

#[inline]
fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_pvr_encodes_aligned_2d_fallback_when_no_3d_scene() {
        let mut backend = PacketPvrBackend::new(PvrRenderConfig::default());
        let vram = vec![0u8; 8 << 20];
        let mut pkt = Vec::new();
        let (w, h) = backend.write_gpu_packet(&vram, &mut pkt).unwrap();
        assert!(w > 0 && h > 0);
        assert_eq!(&pkt[0..4], &PVR2_FORMAT);
        assert_eq!(u32::from_le_bytes(pkt[4..8].try_into().unwrap()), PVR2_VERSION);
        assert_ne!(u32::from_le_bytes(pkt[8..12].try_into().unwrap()) & PVR2_FLAG_HAS_2D_FRAME, 0);
        assert_eq!(pkt.len() % 4, 0);
    }
}
