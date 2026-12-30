//! Exact 1x CPU reference PowerVR2 CLX2 TBDR software rasterizer, VRAM
//! framebuffer packer, and display scanout engine.

use dc_bus::config::{DeinterlaceMode, PvrRenderConfig, TextureFilter};
use dc_bus::traits::PvrFrame;

use crate::regs::{FbReadDepth, FbWriteFormat, PvrRegs};
use crate::scene::{
    BlendFactor, CullingMode, FilterMode, FogMode, ModifierTriangle, ModifierVolumeDraw,
    ModifierVolumeMode, PolygonParams, PvrScene, SceneDrawGroup, ShadingMode, TspWord,
    UserClipMode,
};
use crate::texture::{
    DecodedTexture, RenderExtras, TextureCache, apply_widescreen_x, expand5, expand6,
};
use crate::vram::{
    VramDirtyTracker, vram_read_u8_32, vram_read_u16_32, vram_read_u32_32, vram_write_u8_32,
    vram_write_u8_64, vram_write_u16_32, vram_write_u16_64, vram_write_u32_32, vram_write_u32_64,
};

/// Pixel flag: surviving opaque pixel belongs to a `shadow_affected` polygon.
const PX_FLAG_SHADOW_AFFECTED: u8 = 1 << 0;
/// Pixel flag: surviving opaque pixel belongs to a two-volume polygon.
const PX_FLAG_TWO_VOLUME: u8 = 1 << 1;

/// 4x4 Bayer ordered dithering matrix (values `0..16`, scaled to `[-0.5, +0.5)`).
const BAYER_4X4: [[i32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// One translucent fragment stored in the per-pixel OIT sorting arena.
#[derive(Clone, Copy, Debug)]
struct OitFragment {
    /// Reciprocal depth `1/W` (sorted ascending = back-to-front).
    inv_w: f32,
    /// Submission sequence number for deterministic tie-breaking.
    seq: u32,
    /// Shaded RGBA color.
    color: [f32; 4],
    /// Source blend factor.
    src_blend: BlendFactor,
    /// Destination blend factor.
    dst_blend: BlendFactor,
    /// Source accumulation buffer select (false = primary, true = secondary).
    src_select: bool,
    /// Destination accumulation buffer select (false = primary, true = secondary).
    dst_select: bool,
    /// Next fragment index in the pixel's linked list (`u32::MAX` = end).
    next: u32,
}

/// Exact 1x software PowerVR2 TBDR rasterizer with reusable scratch buffers.
#[derive(Clone, Debug, Default)]
pub struct SoftwareRasterizer {
    /// Current internal render target width in pixels.
    width: usize,
    /// Current internal render target height in pixels.
    height: usize,
    /// Primary color accumulation buffer (linear float RGBA `0..=1`).
    primary: Vec<[f32; 4]>,
    /// Secondary color accumulation buffer (selected by `TSP.SrcSelect`/`DstSelect`).
    secondary: Vec<[f32; 4]>,
    /// Inside-volume shaded color buffer (used when two-volume polygons are present).
    inside_color: Vec<[f32; 4]>,
    /// Per-pixel `1/W` depth buffer (larger = closer).
    depth: Vec<f32>,
    /// Per-pixel shadow/two-volume eligibility flags.
    pixel_flags: Vec<u8>,
    /// Per-pixel modifier volume parity scratch buffer.
    mod_parity: Vec<u8>,
    /// Per-pixel resolved modifier volume inclusion mask (`bit 0`).
    shadow_mask: Vec<u8>,
    /// Per-pixel OIT linked list head indices (`u32::MAX` = empty).
    oit_head: Vec<u32>,
    /// Flat arena of OIT translucent fragments (zero per-pixel allocations).
    oit_arena: Vec<OitFragment>,
    /// Reusable per-pixel fragment sort buffer.
    oit_sort_buf: Vec<OitFragment>,
}

impl SoftwareRasterizer {
    /// Creates a new software rasterizer with lazily allocated buffers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_buffers(&mut self, width: usize, height: usize, need_inside: bool) {
        let count = width * height;
        self.width = width;
        self.height = height;
        if self.primary.len() != count {
            self.primary.resize(count, [0.0; 4]);
            self.secondary.resize(count, [0.0; 4]);
            self.depth.resize(count, 0.0);
            self.pixel_flags.resize(count, 0);
            self.mod_parity.resize(count, 0);
            self.shadow_mask.resize(count, 0);
            self.oit_head.resize(count, u32::MAX);
        }
        if need_inside && self.inside_color.len() != count {
            self.inside_color.resize(count, [0.0; 4]);
        }
    }

    /// Executes a complete PowerVR2 `STARTRENDER` pass over `scene`, writing
    /// the rendered pixels back into 32-bit VRAM at `scene.fb_w_sof1` (and
    /// `scene.fb_w_sof2` when interlaced).
    pub fn render_scene(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &mut [u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &mut VramDirtyTracker,
    ) {
        let mut none = RenderExtras::default();
        self.render_scene_with_extras(scene, config, vram, palette, tex_cache, dirty, &mut none);
    }

    /// Executes a complete PowerVR2 `STARTRENDER` pass over `scene` with optional
    /// zero-cost extra hooks (`WidescreenHook`, `TexUpscaleHook`, `HdPackHook`).
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene_with_extras(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        vram: &mut [u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &mut VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) {
        let ws_scale = extras.widescreen_scale();
        let (min_x, max_x, min_y, max_y, fb_w, fb_h) = resolve_clip_bounds(scene, ws_scale);
        let has_two_volume = scene.opaque.iter().any(|g| g.params.two_volume)
            || scene.punch_through.iter().any(|g| g.params.two_volume);

        self.ensure_buffers(fb_w, fb_h, has_two_volume);

        // 1. Background plane / clear pass.
        self.render_background(
            scene, config, min_x, max_x, min_y, max_y, vram, palette, tex_cache, dirty, extras,
        );

        // 2. Opaque polygon pass (List 0).
        for group in &scene.opaque {
            self.render_opaque_group(
                scene, group, config, min_x, max_x, min_y, max_y, false, vram, palette, tex_cache,
                dirty, extras, ws_scale,
            );
        }

        // 3. Punch-through pass (List 4, alpha-tested into opaque depth & color buffers).
        for group in &scene.punch_through {
            self.render_opaque_group(
                scene, group, config, min_x, max_x, min_y, max_y, true, vram, palette, tex_cache,
                dirty, extras, ws_scale,
            );
        }

        // 4. Opaque Modifier Volume pass (List 1: cheap shadow or two-volume shading).
        if !scene.opaque_modifiers.is_empty() {
            self.apply_opaque_modifiers(scene, min_x, max_x, min_y, max_y, ws_scale);
        }

        // 5. Translucent pass (List 2) + Translucent Modifier Volumes (List 3).
        if !scene.translucent.is_empty() {
            self.render_translucent(
                scene, config, min_x, max_x, min_y, max_y, vram, palette, tex_cache, dirty, extras,
                ws_scale,
            );
        }

        // 6. Write rendered color buffer back into 32-bit VRAM at FB_W_SOF1/2.
        self.writeback_vram(scene, min_x, max_x, min_y, max_y, vram, dirty);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_background(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
    ) {
        let bg = &scene.background;
        self.depth.fill(bg.depth);
        self.secondary.fill([0.0; 4]);
        self.pixel_flags.fill(0);
        self.shadow_mask.fill(0);
        self.mod_parity.fill(0);

        if !bg.present {
            self.primary.fill(bg.clear_color);
            return;
        }

        let v0 = bg.vertices[0];
        let v1 = bg.vertices[1];
        let v2 = bg.vertices[2];

        // Fast path: solid untextured background (standard BIOS/KOS/Katana clear).
        if !bg.isp.texture
            && colors_equal(v0.base_color, v1.base_color)
            && colors_equal(v0.base_color, v2.base_color)
            && bg.tsp.fog_mode == FogMode::Disabled
        {
            let mut col = v0.base_color;
            if !bg.tsp.use_alpha {
                col[3] = 1.0;
            }
            if bg.tsp.color_clamp {
                col = clamp_color(col, scene.fog_clamp_min, scene.fog_clamp_max);
            }
            self.primary.fill(col);
            return;
        }

        self.primary.fill(bg.clear_color);

        let tex = if bg.isp.texture {
            Some(
                tex_cache
                    .get_or_decode_with_extras(
                        bg.tcw,
                        bg.tsp,
                        scene.text_stride_pixels,
                        scene.palette_format,
                        vram,
                        palette,
                        dirty,
                        extras,
                    )
                    .clone(),
            )
        } else {
            None
        };

        // Affine plane interpolation across the entire clip rectangle using (v0, v1, v2).
        let det = edge_fn(v0.x, v0.y, v1.x, v1.y, v2.x, v2.y);
        let has_plane = det.abs() >= 1e-6;
        let inv_det = if has_plane { 1.0 / det } else { 0.0 };

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let row_base = y * self.width;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let (base_c, off_c, u, v, inv_w) = if has_plane {
                    let w0 = edge_fn(v1.x, v1.y, v2.x, v2.y, px, py) * inv_det;
                    let w1 = edge_fn(v2.x, v2.y, v0.x, v0.y, px, py) * inv_det;
                    let w2 = 1.0 - w0 - w1;
                    let z = bg.depth;
                    let c = if bg.isp.gouraud {
                        lerp3_rgba(v0.base_color, v1.base_color, v2.base_color, w0, w1, w2)
                    } else {
                        v2.base_color
                    };
                    let oc = if bg.isp.offset {
                        lerp3_rgba(v0.offset_color, v1.offset_color, v2.offset_color, w0, w1, w2)
                    } else {
                        [0.0; 4]
                    };
                    let u = w0 * v0.u + w1 * v1.u + w2 * v2.u;
                    let v = w0 * v0.v + w1 * v1.v + w2 * v2.v;
                    (c, oc, u, v, z)
                } else {
                    (v0.base_color, v0.offset_color, v0.u, v0.v, bg.depth)
                };

                let col = shade_fragment(
                    scene,
                    bg.isp.texture,
                    bg.isp.offset,
                    bg.tsp,
                    tex.as_ref(),
                    config.texture_filter,
                    base_c,
                    off_c,
                    u,
                    v,
                    inv_w,
                );
                self.primary[row_base + x] = col;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_opaque_group(
        &mut self,
        scene: &PvrScene,
        group: &SceneDrawGroup,
        config: PvrRenderConfig,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        is_punch_through: bool,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
        ws_scale: Option<f32>,
    ) {
        if group.index_count < 3 {
            return;
        }
        let params = group.params;
        let tex0 = if params.isp.texture {
            Some(
                tex_cache
                    .get_or_decode_with_extras(
                        params.tcw,
                        params.tsp,
                        scene.text_stride_pixels,
                        scene.palette_format,
                        vram,
                        palette,
                        dirty,
                        extras,
                    )
                    .clone(),
            )
        } else {
            None
        };
        let tex1 = if params.two_volume && params.isp.texture {
            Some(
                tex_cache
                    .get_or_decode_with_extras(
                        params.tcw1,
                        params.tsp1,
                        scene.text_stride_pixels,
                        scene.palette_format,
                        vram,
                        palette,
                        dirty,
                        extras,
                    )
                    .clone(),
            )
        } else {
            None
        };

        let mut px_flag = 0u8;
        if params.shadow_affected {
            px_flag |= PX_FLAG_SHADOW_AFFECTED;
        }
        if params.two_volume {
            px_flag |= PX_FLAG_TWO_VOLUME;
        }

        let vp_w = self.width as f32;
        let start = group.index_start as usize;
        let end = (start + group.index_count as usize).min(scene.indices.len());
        let indices = &scene.indices[start..end];

        for tri in indices.as_chunks::<3>().0 {
            let mut v0 = scene.vertices[tri[0] as usize];
            let mut v1 = scene.vertices[tri[1] as usize];
            let mut v2 = scene.vertices[tri[2] as usize];
            if ws_scale.is_some() {
                v0.x = apply_widescreen_x(v0.x, v0.inv_w, vp_w, params.is_sprite, ws_scale);
                v1.x = apply_widescreen_x(v1.x, v1.inv_w, vp_w, params.is_sprite, ws_scale);
                v2.x = apply_widescreen_x(v2.x, v2.inv_w, vp_w, params.is_sprite, ws_scale);
            }

            let Some(setup) = setup_triangle(
                v0.x,
                v0.y,
                v1.x,
                v1.y,
                v2.x,
                v2.y,
                if params.is_sprite { CullingMode::None } else { params.isp.culling_mode },
                scene.cull_val,
                min_x,
                max_x,
                min_y,
                max_y,
            ) else {
                continue;
            };

            let mut row_e0 = setup.e0_start;
            let mut row_e1 = setup.e1_start;
            let mut row_e2 = setup.e2_start;
            for y in setup.y0..=setup.y1 {
                let row_base = y * self.width;
                let mut e0 = row_e0;
                let mut e1 = row_e1;
                let mut e2 = row_e2;
                for x in setup.x0..=setup.x1 {
                    if (e0 + setup.bias0) >= 0
                        && (e1 + setup.bias1) >= 0
                        && (e2 + setup.bias2) >= 0
                        && passes_user_clip(x, y, params)
                    {
                        let w0 = e0 as f32 * setup.inv_det;
                        let w1 = e1 as f32 * setup.inv_det;
                        let w2 = e2 as f32 * setup.inv_det;
                        let inv_w = w0 * v0.inv_w + w1 * v1.inv_w + w2 * v2.inv_w;
                        let idx = row_base + x;

                        if params.isp.depth_mode.test(inv_w, self.depth[idx]) {
                            let (u, v) = interp_uv_perspective(
                                v0.u, v0.v, v0.inv_w, v1.u, v1.v, v1.inv_w, v2.u, v2.v, v2.inv_w,
                                w0, w1, w2, inv_w,
                            );
                            let base_c = if params.isp.gouraud && !params.is_sprite {
                                lerp3_rgba(v0.base_color, v1.base_color, v2.base_color, w0, w1, w2)
                            } else {
                                v2.base_color
                            };
                            let off_c = if params.isp.offset {
                                if params.isp.gouraud && !params.is_sprite {
                                    lerp3_rgba(
                                        v0.offset_color,
                                        v1.offset_color,
                                        v2.offset_color,
                                        w0,
                                        w1,
                                        w2,
                                    )
                                } else {
                                    v2.offset_color
                                }
                            } else {
                                [0.0; 4]
                            };

                            let col = shade_fragment(
                                scene,
                                params.isp.texture,
                                params.isp.offset,
                                params.tsp,
                                tex0.as_ref(),
                                config.texture_filter,
                                base_c,
                                off_c,
                                u,
                                v,
                                inv_w,
                            );

                            let pass_pt = !is_punch_through
                                || ((col[3].clamp(0.0, 1.0) * 255.0).round() as u8)
                                    >= scene.pt_alpha_ref;
                            if pass_pt {
                                if !params.isp.z_write_disable {
                                    self.depth[idx] = inv_w;
                                }
                                if params.tsp.dst_select {
                                    self.secondary[idx] = col;
                                } else {
                                    self.primary[idx] = col;
                                }
                                self.pixel_flags[idx] = px_flag;

                                if params.two_volume {
                                    let (u1, v1_coord) = interp_uv_perspective(
                                        v0.u1, v0.v1, v0.inv_w, v1.u1, v1.v1, v1.inv_w, v2.u1,
                                        v2.v1, v2.inv_w, w0, w1, w2, inv_w,
                                    );
                                    let base_c1 = if params.isp.gouraud && !params.is_sprite {
                                        lerp3_rgba(
                                            v0.base_color1,
                                            v1.base_color1,
                                            v2.base_color1,
                                            w0,
                                            w1,
                                            w2,
                                        )
                                    } else {
                                        v2.base_color1
                                    };
                                    let off_c1 = if params.isp.offset {
                                        if params.isp.gouraud && !params.is_sprite {
                                            lerp3_rgba(
                                                v0.offset_color1,
                                                v1.offset_color1,
                                                v2.offset_color1,
                                                w0,
                                                w1,
                                                w2,
                                            )
                                        } else {
                                            v2.offset_color1
                                        }
                                    } else {
                                        [0.0; 4]
                                    };
                                    self.inside_color[idx] = shade_fragment(
                                        scene,
                                        params.isp.texture,
                                        params.isp.offset,
                                        params.tsp1,
                                        tex1.as_ref(),
                                        config.texture_filter,
                                        base_c1,
                                        off_c1,
                                        u1,
                                        v1_coord,
                                        inv_w,
                                    );
                                }
                            }
                        }
                    }
                    e0 += setup.step_x0;
                    e1 += setup.step_x1;
                    e2 += setup.step_x2;
                }
                row_e0 += setup.step_y0;
                row_e1 += setup.step_y1;
                row_e2 += setup.step_y2;
            }
        }
    }

    fn apply_opaque_modifiers(
        &mut self,
        scene: &PvrScene,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        ws_scale: Option<f32>,
    ) {
        self.shadow_mask.fill(0);
        self.mod_parity.fill(0);
        let mut parity_dirty = false;

        for draw in &scene.opaque_modifiers {
            let start = draw.first_tri as usize;
            let end = (start + draw.tri_count as usize).min(scene.opaque_mod_triangles.len());
            let tris = &scene.opaque_mod_triangles[start..end];
            match draw.mode {
                ModifierVolumeMode::Normal => {
                    for tri in tris {
                        self.raster_modifier_triangle(
                            tri,
                            draw.culling_mode,
                            scene.cull_val,
                            min_x,
                            max_x,
                            min_y,
                            max_y,
                            ws_scale,
                            ModifierOp::Parity,
                        );
                        parity_dirty = true;
                    }
                }
                ModifierVolumeMode::InclusionLast => {
                    let mut iter = tris.iter();
                    if parity_dirty {
                        if let Some(first) = iter.next() {
                            self.raster_modifier_triangle(
                                first,
                                draw.culling_mode,
                                scene.cull_val,
                                min_x,
                                max_x,
                                min_y,
                                max_y,
                                ws_scale,
                                ModifierOp::Parity,
                            );
                        }
                        for (mask, parity) in
                            self.shadow_mask.iter_mut().zip(self.mod_parity.iter_mut())
                        {
                            if *parity != 0 {
                                *mask |= 1;
                                *parity = 0;
                            }
                        }
                        parity_dirty = false;
                    }
                    // On PowerVR2 ISP hardware, InclusionLast resolves after each polygon:
                    // any remaining triangles (or all triangles when no Normal volume is open,
                    // as in Soulcalibur's projected character shadows) act as independent
                    // single-triangle inclusion volumes whose union sets the shadow bit.
                    for tri in iter {
                        self.raster_modifier_triangle(
                            tri,
                            draw.culling_mode,
                            scene.cull_val,
                            min_x,
                            max_x,
                            min_y,
                            max_y,
                            ws_scale,
                            ModifierOp::Include,
                        );
                    }
                }
                ModifierVolumeMode::ExclusionLast => {
                    let mut iter = tris.iter();
                    if parity_dirty {
                        if let Some(first) = iter.next() {
                            self.raster_modifier_triangle(
                                first,
                                draw.culling_mode,
                                scene.cull_val,
                                min_x,
                                max_x,
                                min_y,
                                max_y,
                                ws_scale,
                                ModifierOp::Parity,
                            );
                        }
                        for (mask, parity) in
                            self.shadow_mask.iter_mut().zip(self.mod_parity.iter_mut())
                        {
                            if *parity != 0 {
                                *mask &= !1;
                                *parity = 0;
                            }
                        }
                        parity_dirty = false;
                    }
                    for tri in iter {
                        self.raster_modifier_triangle(
                            tri,
                            draw.culling_mode,
                            scene.cull_val,
                            min_x,
                            max_x,
                            min_y,
                            max_y,
                            ws_scale,
                            ModifierOp::Exclude,
                        );
                    }
                }
            }
        }

        let scale = scene.shadow_scale;
        let simple = scene.simple_shadow;
        for idx in 0..self.primary.len() {
            if (self.shadow_mask[idx] & 1) == 0 {
                continue;
            }
            let flags = self.pixel_flags[idx];
            if !simple && (flags & PX_FLAG_TWO_VOLUME) != 0 {
                self.primary[idx] = self.inside_color[idx];
            } else if simple && (flags & PX_FLAG_SHADOW_AFFECTED) != 0 {
                self.primary[idx][0] *= scale;
                self.primary[idx][1] *= scale;
                self.primary[idx][2] *= scale;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn raster_modifier_triangle(
        &mut self,
        tri: &ModifierTriangle,
        culling: CullingMode,
        cull_val: f32,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        ws_scale: Option<f32>,
        op: ModifierOp,
    ) {
        let vp_w = self.width as f32;
        let [mut a, mut b, mut c] = tri.verts;
        if ws_scale.is_some() {
            a[0] = apply_widescreen_x(a[0], a[2], vp_w, false, ws_scale);
            b[0] = apply_widescreen_x(b[0], b[2], vp_w, false, ws_scale);
            c[0] = apply_widescreen_x(c[0], c[2], vp_w, false, ws_scale);
        }
        let Some(setup) = setup_triangle(
            a[0], a[1], b[0], b[1], c[0], c[1], culling, cull_val, min_x, max_x, min_y, max_y,
        ) else {
            return;
        };

        let mut row_e0 = setup.e0_start;
        let mut row_e1 = setup.e1_start;
        let mut row_e2 = setup.e2_start;
        for y in setup.y0..=setup.y1 {
            let row_base = y * self.width;
            let mut e0 = row_e0;
            let mut e1 = row_e1;
            let mut e2 = row_e2;
            for x in setup.x0..=setup.x1 {
                if (e0 + setup.bias0) >= 0 && (e1 + setup.bias1) >= 0 && (e2 + setup.bias2) >= 0 {
                    let w0 = e0 as f32 * setup.inv_det;
                    let w1 = e1 as f32 * setup.inv_det;
                    let w2 = e2 as f32 * setup.inv_det;
                    let z_mod = w0 * a[2] + w1 * b[2] + w2 * c[2];
                    let idx = row_base + x;
                    // Count intersections strictly in front of the stored scene pixel (1/W > depth).
                    if z_mod > self.depth[idx] {
                        match op {
                            ModifierOp::Parity => self.mod_parity[idx] ^= 1,
                            ModifierOp::Include => self.shadow_mask[idx] |= 1,
                            ModifierOp::Exclude => self.shadow_mask[idx] &= !1,
                        }
                    }
                }
                e0 += setup.step_x0;
                e1 += setup.step_x1;
                e2 += setup.step_x2;
            }
            row_e0 += setup.step_y0;
            row_e1 += setup.step_y1;
            row_e2 += setup.step_y2;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_translucent(
        &mut self,
        scene: &PvrScene,
        config: PvrRenderConfig,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        vram: &[u8],
        palette: &[u32; 1024],
        tex_cache: &mut TextureCache,
        dirty: &VramDirtyTracker,
        extras: &mut RenderExtras<'_>,
        ws_scale: Option<f32>,
    ) {
        let use_oit = scene.autosort && config.per_pixel_oit;
        if use_oit {
            self.oit_head.fill(u32::MAX);
            self.oit_arena.clear();
        }
        let has_trans_mods = !scene.trans_modifiers.is_empty();
        let vp_w = self.width as f32;
        let mut seq = 0u32;

        for group in &scene.translucent {
            if group.index_count < 3 {
                continue;
            }
            let params = group.params;
            let tex0 = if params.isp.texture {
                Some(
                    tex_cache
                        .get_or_decode_with_extras(
                            params.tcw,
                            params.tsp,
                            scene.text_stride_pixels,
                            scene.palette_format,
                            vram,
                            palette,
                            dirty,
                            extras,
                        )
                        .clone(),
                )
            } else {
                None
            };
            let tex1 = if params.two_volume && params.isp.texture && has_trans_mods {
                Some(
                    tex_cache
                        .get_or_decode_with_extras(
                            params.tcw1,
                            params.tsp1,
                            scene.text_stride_pixels,
                            scene.palette_format,
                            vram,
                            palette,
                            dirty,
                            extras,
                        )
                        .clone(),
                )
            } else {
                None
            };

            let start = group.index_start as usize;
            let end = (start + group.index_count as usize).min(scene.indices.len());
            let indices = &scene.indices[start..end];

            for tri in indices.as_chunks::<3>().0 {
                let mut v0 = scene.vertices[tri[0] as usize];
                let mut v1 = scene.vertices[tri[1] as usize];
                let mut v2 = scene.vertices[tri[2] as usize];
                if ws_scale.is_some() {
                    v0.x = apply_widescreen_x(v0.x, v0.inv_w, vp_w, params.is_sprite, ws_scale);
                    v1.x = apply_widescreen_x(v1.x, v1.inv_w, vp_w, params.is_sprite, ws_scale);
                    v2.x = apply_widescreen_x(v2.x, v2.inv_w, vp_w, params.is_sprite, ws_scale);
                }

                let Some(setup) = setup_triangle(
                    v0.x,
                    v0.y,
                    v1.x,
                    v1.y,
                    v2.x,
                    v2.y,
                    if params.is_sprite { CullingMode::None } else { params.isp.culling_mode },
                    scene.cull_val,
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                ) else {
                    continue;
                };

                let mut row_e0 = setup.e0_start;
                let mut row_e1 = setup.e1_start;
                let mut row_e2 = setup.e2_start;
                for y in setup.y0..=setup.y1 {
                    let py = y as f32 + 0.5;
                    let row_base = y * self.width;
                    let mut e0 = row_e0;
                    let mut e1 = row_e1;
                    let mut e2 = row_e2;
                    for x in setup.x0..=setup.x1 {
                        if (e0 + setup.bias0) >= 0
                            && (e1 + setup.bias1) >= 0
                            && (e2 + setup.bias2) >= 0
                            && passes_user_clip(x, y, params)
                        {
                            let px = x as f32 + 0.5;
                            let w0 = e0 as f32 * setup.inv_det;
                            let w1 = e1 as f32 * setup.inv_det;
                            let w2 = e2 as f32 * setup.inv_det;
                            let inv_w = w0 * v0.inv_w + w1 * v1.inv_w + w2 * v2.inv_w;
                            let idx = row_base + x;

                            // In hardware autosort mode, translucent polygons test >= opaque depth.
                            let depth_ok = if use_oit {
                                inv_w >= self.depth[idx]
                            } else {
                                params.isp.depth_mode.test(inv_w, self.depth[idx])
                            };
                            if depth_ok {
                                let in_trans_mod = has_trans_mods
                                    && (params.shadow_affected || params.two_volume)
                                    && point_inside_modifiers(
                                        px,
                                        py,
                                        inv_w,
                                        &scene.trans_modifiers,
                                        &scene.trans_mod_triangles,
                                        vp_w,
                                        ws_scale,
                                    );

                                let mut col = if in_trans_mod
                                    && params.two_volume
                                    && !scene.simple_shadow
                                {
                                    let (u1, v1_c) = interp_uv_perspective(
                                        v0.u1, v0.v1, v0.inv_w, v1.u1, v1.v1, v1.inv_w, v2.u1,
                                        v2.v1, v2.inv_w, w0, w1, w2, inv_w,
                                    );
                                    let bc1 = if params.isp.gouraud && !params.is_sprite {
                                        lerp3_rgba(
                                            v0.base_color1,
                                            v1.base_color1,
                                            v2.base_color1,
                                            w0,
                                            w1,
                                            w2,
                                        )
                                    } else {
                                        v2.base_color1
                                    };
                                    let oc1 = if params.isp.offset {
                                        lerp3_rgba(
                                            v0.offset_color1,
                                            v1.offset_color1,
                                            v2.offset_color1,
                                            w0,
                                            w1,
                                            w2,
                                        )
                                    } else {
                                        [0.0; 4]
                                    };
                                    shade_fragment(
                                        scene,
                                        params.isp.texture,
                                        params.isp.offset,
                                        params.tsp1,
                                        tex1.as_ref(),
                                        config.texture_filter,
                                        bc1,
                                        oc1,
                                        u1,
                                        v1_c,
                                        inv_w,
                                    )
                                } else {
                                    let (u, v) = interp_uv_perspective(
                                        v0.u, v0.v, v0.inv_w, v1.u, v1.v, v1.inv_w, v2.u, v2.v,
                                        v2.inv_w, w0, w1, w2, inv_w,
                                    );
                                    let bc = if params.isp.gouraud && !params.is_sprite {
                                        lerp3_rgba(
                                            v0.base_color,
                                            v1.base_color,
                                            v2.base_color,
                                            w0,
                                            w1,
                                            w2,
                                        )
                                    } else {
                                        v2.base_color
                                    };
                                    let oc = if params.isp.offset {
                                        if params.isp.gouraud && !params.is_sprite {
                                            lerp3_rgba(
                                                v0.offset_color,
                                                v1.offset_color,
                                                v2.offset_color,
                                                w0,
                                                w1,
                                                w2,
                                            )
                                        } else {
                                            v2.offset_color
                                        }
                                    } else {
                                        [0.0; 4]
                                    };
                                    let mut c = shade_fragment(
                                        scene,
                                        params.isp.texture,
                                        params.isp.offset,
                                        params.tsp,
                                        tex0.as_ref(),
                                        config.texture_filter,
                                        bc,
                                        oc,
                                        u,
                                        v,
                                        inv_w,
                                    );
                                    if in_trans_mod && params.shadow_affected && scene.simple_shadow
                                    {
                                        c[0] *= scene.shadow_scale;
                                        c[1] *= scene.shadow_scale;
                                        c[2] *= scene.shadow_scale;
                                    }
                                    c
                                };

                                if in_trans_mod
                                    && params.shadow_affected
                                    && scene.simple_shadow
                                    && params.two_volume
                                {
                                    col[0] *= scene.shadow_scale;
                                    col[1] *= scene.shadow_scale;
                                    col[2] *= scene.shadow_scale;
                                }

                                if use_oit {
                                    let frag_idx = self.oit_arena.len() as u32;
                                    self.oit_arena.push(OitFragment {
                                        inv_w,
                                        seq,
                                        color: col,
                                        src_blend: params.tsp.src_blend,
                                        dst_blend: params.tsp.dst_blend,
                                        src_select: params.tsp.src_select,
                                        dst_select: params.tsp.dst_select,
                                        next: self.oit_head[idx],
                                    });
                                    self.oit_head[idx] = frag_idx;
                                    seq = seq.wrapping_add(1);
                                } else {
                                    if !params.isp.z_write_disable {
                                        self.depth[idx] = inv_w;
                                    }
                                    blend_pixel(
                                        &mut self.primary[idx],
                                        &mut self.secondary[idx],
                                        col,
                                        params.tsp.src_blend,
                                        params.tsp.dst_blend,
                                        params.tsp.src_select,
                                        params.tsp.dst_select,
                                    );
                                }
                            }
                        }
                        e0 += setup.step_x0;
                        e1 += setup.step_x1;
                        e2 += setup.step_x2;
                    }
                    row_e0 += setup.step_y0;
                    row_e1 += setup.step_y1;
                    row_e2 += setup.step_y2;
                }
            }
        }

        if use_oit && !self.oit_arena.is_empty() {
            for idx in 0..self.oit_head.len() {
                let mut head = self.oit_head[idx];
                if head == u32::MAX {
                    continue;
                }
                self.oit_sort_buf.clear();
                while head != u32::MAX {
                    let f = self.oit_arena[head as usize];
                    self.oit_sort_buf.push(f);
                    head = f.next;
                }
                // Sort ascending by (inv_w, seq): smallest 1/W (farthest) blends first.
                self.oit_sort_buf
                    .sort_by(|a, b| a.inv_w.total_cmp(&b.inv_w).then_with(|| a.seq.cmp(&b.seq)));
                let mut prim = self.primary[idx];
                let mut sec = self.secondary[idx];
                for frag in &self.oit_sort_buf {
                    blend_pixel(
                        &mut prim,
                        &mut sec,
                        frag.color,
                        frag.src_blend,
                        frag.dst_blend,
                        frag.src_select,
                        frag.dst_select,
                    );
                }
                self.primary[idx] = prim;
                self.secondary[idx] = sec;
            }
        }
    }

    /// Packs the rendered primary accumulation buffer back into 32-bit VRAM at
    /// `FB_W_SOF1` (and `FB_W_SOF2` for interlaced render targets) according to
    /// `FB_W_CTRL` and `FB_W_LINESTRIDE`.
    #[allow(clippy::too_many_arguments)]
    fn writeback_vram(
        &self,
        scene: &PvrScene,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        vram: &mut [u8],
        dirty: &mut VramDirtyTracker,
    ) {
        let ctrl = scene.fb_w_ctrl;
        let bpp = ctrl.pack_mode.bytes_per_pixel();
        let clip_w = max_x - min_x + 1;
        let stride = if scene.fb_w_linestride_bytes > 0 {
            scene.fb_w_linestride_bytes
        } else {
            self.width * bpp
        };
        let sof1 = scene.fb_w_sof1;
        let sof2 = scene.fb_w_sof2;
        let is_64bit = scene.fb_w_64bit;
        let interlace = !is_64bit && scene.scaler_interlace && sof2 != 0 && sof2 != sof1;

        for y in min_y..=max_y {
            let row_addr = if interlace {
                let field_row = y >> 1;
                let base = if (y & 1) == 0 { sof1 } else { sof2 };
                base.wrapping_add((field_row * stride) as u32)
            } else {
                sof1.wrapping_add((y * stride) as u32)
            };

            let src_row = y * self.width;
            for x in min_x..=max_x {
                let col = self.primary[src_row + x];
                let dither_delta =
                    if ctrl.dither { (BAYER_4X4[y & 3][x & 3] - 8) as f32 / 16.0 } else { 0.0 };
                let dst_addr = row_addr.wrapping_add((x * bpp) as u32);
                pack_pixel_to_vram(vram, dst_addr, is_64bit, col, ctrl, dither_delta);
            }
            let dirty_addr = row_addr.wrapping_add((min_x * bpp) as u32);
            if is_64bit {
                dirty.mark_dirty_64(dirty_addr, (clip_w * bpp) as u32);
            } else {
                dirty.mark_dirty_32(dirty_addr, (clip_w * bpp) as u32);
            }
        }
    }
}

/// Scans out the Dreamcast display framebuffer directly from 32-bit VRAM into
/// `out` (`RGBA8888`), honoring `FB_R_CTRL`, `FB_R_SIZE`, `FB_R_SOF1/2`,
/// `VO_BORDER_COL`, `VO_CONTROL`, and `SPG_CONTROL` interlace settings.
///
/// Works identically for 3D frames written by `STARTRENDER` and direct 2D CPU
/// writes to 32-bit VRAM (`0x0500_0000`) when `STARTRENDER` is never called.
pub fn scanout_display_rgba(
    regs: &PvrRegs,
    config: PvrRenderConfig,
    vram: &[u8],
    out: &mut PvrFrame,
) {
    let fb_ctrl = regs.fb_r_ctrl();
    let border = regs.vo_border_rgba();
    let fb_r_size_raw = regs.get(crate::regs::reg_offset::FB_R_SIZE);

    let (width_words, raw_height, modulus) = if fb_r_size_raw == 0 {
        // Default 640x480 when FB_R_SIZE has not yet been programmed.
        let ww = match fb_ctrl.depth {
            FbReadDepth::Rgb0555 | FbReadDepth::Rgb565 => 320,
            FbReadDepth::Rgb888 => 480,
            FbReadDepth::Rgb0888 => 640,
        };
        (ww, 480, 1)
    } else {
        regs.fb_r_size()
    };

    let src_w = match fb_ctrl.depth {
        FbReadDepth::Rgb0555 | FbReadDepth::Rgb565 => width_words * 2,
        FbReadDepth::Rgb888 => (width_words * 4) / 3,
        FbReadDepth::Rgb0888 => width_words,
    }
    .clamp(1, 1024);

    let src_h = raw_height.clamp(1, 1024);
    let sof1 = regs.fb_r_sof1();
    let sof2 = regs.fb_r_sof2();
    let interlaced = regs.spg_interlace() && sof2 != 0 && sof2 != sof1 && !fb_ctrl.line_double;

    let out_w = src_w;
    let out_h = if fb_ctrl.line_double || (interlaced && src_h <= 288) {
        (src_h * 2).min(1024)
    } else {
        src_h
    };

    out.width = out_w;
    out.height = out_h;
    let needed = (out_w * out_h * 4) as usize;
    if out.rgba.len() != needed {
        out.rgba.resize(needed, 0);
    }

    if !fb_ctrl.enable || regs.vo_blank_video() {
        for px in out.rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&border);
        }
        return;
    }

    let line_stride_bytes = (width_words.saturating_add(modulus.saturating_sub(1))) as usize * 4;
    let bpp = fb_ctrl.depth.bytes_per_pixel();

    if interlaced && out_h == src_h * 2 {
        // Interlaced dual-field scanout (480i/576i): weave, blend, or bob fields.
        for y in 0..src_h {
            let addr_even = sof1.wrapping_add((y as usize * line_stride_bytes) as u32);
            let addr_odd = sof2.wrapping_add((y as usize * line_stride_bytes) as u32);
            let dst_even = ((y * 2) * out_w * 4) as usize;
            let dst_odd = ((y * 2 + 1) * out_w * 4) as usize;
            for x in 0..out_w {
                let c0 = unpack_display_pixel(
                    vram,
                    addr_even.wrapping_add((x as usize * bpp) as u32),
                    fb_ctrl.depth,
                    fb_ctrl.concat,
                );
                let c1 = unpack_display_pixel(
                    vram,
                    addr_odd.wrapping_add((x as usize * bpp) as u32),
                    fb_ctrl.depth,
                    fb_ctrl.concat,
                );
                let dx = (x * 4) as usize;
                match config.deinterlace {
                    DeinterlaceMode::Weave => {
                        out.rgba[dst_even + dx..dst_even + dx + 4].copy_from_slice(&c0);
                        out.rgba[dst_odd + dx..dst_odd + dx + 4].copy_from_slice(&c1);
                    }
                    DeinterlaceMode::Blend => {
                        let blended = [
                            ((u16::from(c0[0]) + u16::from(c1[0])) >> 1) as u8,
                            ((u16::from(c0[1]) + u16::from(c1[1])) >> 1) as u8,
                            ((u16::from(c0[2]) + u16::from(c1[2])) >> 1) as u8,
                            255,
                        ];
                        out.rgba[dst_even + dx..dst_even + dx + 4].copy_from_slice(&blended);
                        out.rgba[dst_odd + dx..dst_odd + dx + 4].copy_from_slice(&blended);
                    }
                    DeinterlaceMode::Bob => {
                        out.rgba[dst_even + dx..dst_even + dx + 4].copy_from_slice(&c0);
                        out.rgba[dst_odd + dx..dst_odd + dx + 4].copy_from_slice(&c0);
                    }
                }
            }
        }
        return;
    }

    for y in 0..src_h {
        let row_addr = sof1.wrapping_add((y as usize * line_stride_bytes) as u32);
        let dst_y = if fb_ctrl.line_double { y * 2 } else { y };
        let dst_row = (dst_y * out_w * 4) as usize;
        for x in 0..out_w {
            let c = unpack_display_pixel(
                vram,
                row_addr.wrapping_add((x as usize * bpp) as u32),
                fb_ctrl.depth,
                fb_ctrl.concat,
            );
            let dst = dst_row + (x * 4) as usize;
            out.rgba[dst..dst + 4].copy_from_slice(&c);
        }
        if fb_ctrl.line_double {
            let next_row = ((dst_y + 1) * out_w * 4) as usize;
            let row_bytes = (out_w * 4) as usize;
            out.rgba.copy_within(dst_row..dst_row + row_bytes, next_row);
        }
    }
}

#[inline]
fn unpack_display_pixel(vram: &[u8], addr32: u32, depth: FbReadDepth, concat: u8) -> [u8; 4] {
    match depth {
        FbReadDepth::Rgb0555 => {
            let px = vram_read_u16_32(vram, addr32);
            let r = expand5_concat(px >> 10, concat);
            let g = expand5_concat(px >> 5, concat);
            let b = expand5_concat(px, concat);
            [r, g, b, 255]
        }
        FbReadDepth::Rgb565 => {
            let px = vram_read_u16_32(vram, addr32);
            let r = expand5_concat(px >> 11, concat);
            let g = if concat == 0 {
                expand6(px >> 5)
            } else {
                (((px >> 5) & 0x3F) as u8) << 2 | (concat & 3)
            };
            let b = expand5_concat(px, concat);
            [r, g, b, 255]
        }
        FbReadDepth::Rgb888 => {
            // Packed 24-bit BGR in little-endian VRAM.
            let b = vram_read_u8_32(vram, addr32);
            let g = vram_read_u8_32(vram, addr32.wrapping_add(1));
            let r = vram_read_u8_32(vram, addr32.wrapping_add(2));
            [r, g, b, 255]
        }
        FbReadDepth::Rgb0888 => {
            let word = vram_read_u32_32(vram, addr32);
            let r = ((word >> 16) & 0xFF) as u8;
            let g = ((word >> 8) & 0xFF) as u8;
            let b = (word & 0xFF) as u8;
            [r, g, b, 255]
        }
    }
}

#[inline]
const fn expand5_concat(v: u16, concat: u8) -> u8 {
    if concat == 0 { expand5(v) } else { (((v & 0x1F) as u8) << 3) | (concat & 7) }
}

#[inline]
fn pack_pixel_to_vram(
    vram: &mut [u8],
    addr: u32,
    is_64bit: bool,
    col: [f32; 4],
    ctrl: crate::regs::FbWriteCtrl,
    dither: f32,
) {
    let r8 = (col[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g8 = (col[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b8 = (col[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    let a8 = (col[3].clamp(0.0, 1.0) * 255.0).round() as u8;

    let write_u8 = |vram: &mut [u8], a: u32, v: u8| {
        if is_64bit {
            vram_write_u8_64(vram, a, v);
        } else {
            vram_write_u8_32(vram, a, v);
        }
    };
    let write_u16 = |vram: &mut [u8], a: u32, v: u16| {
        if is_64bit {
            vram_write_u16_64(vram, a, v);
        } else {
            vram_write_u16_32(vram, a, v);
        }
    };
    let write_u32 = |vram: &mut [u8], a: u32, v: u32| {
        if is_64bit {
            vram_write_u32_64(vram, a, v);
        } else {
            vram_write_u32_32(vram, a, v);
        }
    };

    match ctrl.pack_mode {
        FbWriteFormat::Krgb0555 => {
            let r5 = quantize_channel(col[0], 31.0, dither);
            let g5 = quantize_channel(col[1], 31.0, dither);
            let b5 = quantize_channel(col[2], 31.0, dither);
            let k = u16::from(ctrl.k_val & 0x80) << 8;
            write_u16(vram, addr, k | (r5 << 10) | (g5 << 5) | b5);
        }
        FbWriteFormat::Rgb565 => {
            let r5 = quantize_channel(col[0], 31.0, dither);
            let g6 = quantize_channel(col[1], 63.0, dither);
            let b5 = quantize_channel(col[2], 31.0, dither);
            write_u16(vram, addr, (r5 << 11) | (g6 << 5) | b5);
        }
        FbWriteFormat::Argb4444 => {
            let a4 = quantize_channel(col[3], 15.0, dither);
            let r4 = quantize_channel(col[0], 15.0, dither);
            let g4 = quantize_channel(col[1], 15.0, dither);
            let b4 = quantize_channel(col[2], 15.0, dither);
            write_u16(vram, addr, (a4 << 12) | (r4 << 8) | (g4 << 4) | b4);
        }
        FbWriteFormat::Argb1555 => {
            let r5 = quantize_channel(col[0], 31.0, dither);
            let g5 = quantize_channel(col[1], 31.0, dither);
            let b5 = quantize_channel(col[2], 31.0, dither);
            let a1 = if a8 >= ctrl.alpha_threshold { 0x8000u16 } else { 0 };
            write_u16(vram, addr, a1 | (r5 << 10) | (g5 << 5) | b5);
        }
        FbWriteFormat::Rgb888 => {
            write_u8(vram, addr, b8);
            write_u8(vram, addr.wrapping_add(1), g8);
            write_u8(vram, addr.wrapping_add(2), r8);
        }
        FbWriteFormat::Krgb0888 => {
            let word = (u32::from(ctrl.k_val) << 24)
                | (u32::from(r8) << 16)
                | (u32::from(g8) << 8)
                | u32::from(b8);
            write_u32(vram, addr, word);
        }
        FbWriteFormat::Argb8888 => {
            let word = (u32::from(a8) << 24)
                | (u32::from(r8) << 16)
                | (u32::from(g8) << 8)
                | u32::from(b8);
            write_u32(vram, addr, word);
        }
    }
}

#[inline]
fn quantize_channel(v: f32, max_val: f32, dither: f32) -> u16 {
    (v.clamp(0.0, 1.0) * max_val + dither).round().clamp(0.0, max_val) as u16
}

fn resolve_clip_bounds(
    scene: &PvrScene,
    ws_scale: Option<f32>,
) -> (usize, usize, usize, usize, usize, usize) {
    let (min_x, max_x, min_y, max_y, fb_w, fb_h) =
        crate::scene::resolve_render_bounds(scene, ws_scale);
    (min_x as usize, max_x as usize, min_y as usize, max_y as usize, fb_w as usize, fb_h as usize)
}

/// Precomputed 4-bit subpixel (`1/16` px) integer triangle edge setup with exact
/// Top-Left Fill Rule biases so shared edges in strips and quads have zero 1px
/// gaps and zero double-blended seams.
struct TriSetup {
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    e0_start: i64,
    e1_start: i64,
    e2_start: i64,
    step_x0: i64,
    step_x1: i64,
    step_x2: i64,
    step_y0: i64,
    step_y1: i64,
    step_y2: i64,
    bias0: i64,
    bias1: i64,
    bias2: i64,
    inv_det: f32,
}

#[inline]
fn to_subpixel(v: f32) -> i64 {
    (v.clamp(-32768.0, 32768.0) * 16.0).round() as i64
}

#[inline]
const fn top_left_bias(dx: i64, dy: i64) -> i64 {
    // In screen space (+X right, +Y down) with CW winding (interior on right):
    // top edge has dy == 0 && dx > 0; left edge has dy < 0.
    if dy < 0 || (dy == 0 && dx > 0) { 0 } else { -1 }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn setup_triangle(
    v0x: f32,
    v0y: f32,
    v1x: f32,
    v1y: f32,
    v2x: f32,
    v2y: f32,
    culling: CullingMode,
    cull_val: f32,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
) -> Option<TriSetup> {
    if !v0x.is_finite()
        || !v0y.is_finite()
        || !v1x.is_finite()
        || !v1y.is_finite()
        || !v2x.is_finite()
        || !v2y.is_finite()
    {
        return None;
    }

    let sx0 = to_subpixel(v0x);
    let sy0 = to_subpixel(v0y);
    let sx1 = to_subpixel(v1x);
    let sy1 = to_subpixel(v1y);
    let sx2 = to_subpixel(v2x);
    let sy2 = to_subpixel(v2y);

    let det = (sx1 - sx0) * (sy2 - sy0) - (sx2 - sx0) * (sy1 - sy0);
    if det == 0 {
        return None;
    }
    let det_px = det as f32 / 256.0;

    match culling {
        CullingMode::None => {}
        CullingMode::Small => {
            if det_px.abs() < cull_val {
                return None;
            }
        }
        CullingMode::NegativeCcw => {
            if det_px < cull_val {
                return None;
            }
        }
        CullingMode::PositiveCw => {
            if -det_px < cull_val {
                return None;
            }
        }
    }

    let bx0 = (v0x.min(v1x).min(v2x).floor() as i32).max(min_x as i32);
    let bx1 = (v0x.max(v1x).max(v2x).ceil() as i32).min(max_x as i32);
    let by0 = (v0y.min(v1y).min(v2y).floor() as i32).max(min_y as i32);
    let by1 = (v0y.max(v1y).max(v2y).ceil() as i32).min(max_y as i32);
    if bx1 < bx0 || by1 < by0 {
        return None;
    }

    let (a0x, a0y, b0x, b0y, a1x, a1y, b1x, b1y, a2x, a2y, b2x, b2y) = if det > 0 {
        (sx1, sy1, sx2, sy2, sx2, sy2, sx0, sy0, sx0, sy0, sx1, sy1)
    } else {
        (sx2, sy2, sx1, sy1, sx0, sy0, sx2, sy2, sx1, sy1, sx0, sy0)
    };

    let dx0 = b0x - a0x;
    let dy0 = b0y - a0y;
    let dx1 = b1x - a1x;
    let dy1 = b1y - a1y;
    let dx2 = b2x - a2x;
    let dy2 = b2y - a2y;

    let px0 = i64::from(bx0) * 16 + 8;
    let py0 = i64::from(by0) * 16 + 8;

    let e0_start = dx0 * (py0 - a0y) - (px0 - a0x) * dy0;
    let e1_start = dx1 * (py0 - a1y) - (px0 - a1x) * dy1;
    let e2_start = dx2 * (py0 - a2y) - (px0 - a2x) * dy2;

    Some(TriSetup {
        x0: bx0 as usize,
        x1: bx1 as usize,
        y0: by0 as usize,
        y1: by1 as usize,
        e0_start,
        e1_start,
        e2_start,
        step_x0: -dy0 * 16,
        step_x1: -dy1 * 16,
        step_x2: -dy2 * 16,
        step_y0: dx0 * 16,
        step_y1: dx1 * 16,
        step_y2: dx2 * 16,
        bias0: top_left_bias(dx0, dy0),
        bias1: top_left_bias(dx1, dy1),
        bias2: top_left_bias(dx2, dy2),
        inv_det: 1.0 / (det.unsigned_abs() as f32),
    })
}

#[inline]
fn passes_user_clip(x: usize, y: usize, params: PolygonParams) -> bool {
    match params.user_clip_mode {
        UserClipMode::Disabled => true,
        UserClipMode::Inside => {
            let tx = (x >> 5) as u32;
            let ty = (y >> 5) as u32;
            let r = params.user_clip_rect;
            tx >= r.min_x && tx <= r.max_x && ty >= r.min_y && ty <= r.max_y
        }
        UserClipMode::Outside => {
            let tx = (x >> 5) as u32;
            let ty = (y >> 5) as u32;
            let r = params.user_clip_rect;
            !(tx >= r.min_x && tx <= r.max_x && ty >= r.min_y && ty <= r.max_y)
        }
    }
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    (bx - ax) * (cy - ay) - (cx - ax) * (by - ay)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn interp_uv_perspective(
    u0: f32,
    v0: f32,
    z0: f32,
    u1: f32,
    v1: f32,
    z1: f32,
    u2: f32,
    v2: f32,
    z2: f32,
    w0: f32,
    w1: f32,
    w2: f32,
    inv_w: f32,
) -> (f32, f32) {
    if inv_w.abs() > 1e-12 {
        let inv = 1.0 / inv_w;
        let u = (w0 * u0 * z0 + w1 * u1 * z1 + w2 * u2 * z2) * inv;
        let v = (w0 * v0 * z0 + w1 * v1 * z1 + w2 * v2 * z2) * inv;
        (u, v)
    } else {
        (w0 * u0 + w1 * u1 + w2 * u2, w0 * v0 + w1 * v1 + w2 * v2)
    }
}

#[inline]
fn lerp3_rgba(c0: [f32; 4], c1: [f32; 4], c2: [f32; 4], w0: f32, w1: f32, w2: f32) -> [f32; 4] {
    [
        (w0 * c0[0] + w1 * c1[0] + w2 * c2[0]).clamp(0.0, 1.0),
        (w0 * c0[1] + w1 * c1[1] + w2 * c2[1]).clamp(0.0, 1.0),
        (w0 * c0[2] + w1 * c1[2] + w2 * c2[2]).clamp(0.0, 1.0),
        (w0 * c0[3] + w1 * c1[3] + w2 * c2[3]).clamp(0.0, 1.0),
    ]
}

#[inline]
fn colors_equal(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-6
        && (a[1] - b[1]).abs() < 1e-6
        && (a[2] - b[2]).abs() < 1e-6
        && (a[3] - b[3]).abs() < 1e-6
}

#[allow(clippy::too_many_arguments)]
fn shade_fragment(
    scene: &PvrScene,
    textured: bool,
    has_offset: bool,
    tsp: TspWord,
    tex: Option<&DecodedTexture>,
    filter_override: TextureFilter,
    mut base: [f32; 4],
    offset: [f32; 4],
    u: f32,
    v: f32,
    inv_w: f32,
) -> [f32; 4] {
    if !tsp.use_alpha {
        base[3] = 1.0;
    }

    let mut out = if textured {
        let mut t = if let Some(tex) = tex {
            sample_texture(tex, u, v, tsp, filter_override)
        } else {
            [1.0; 4]
        };
        if tsp.ignore_tex_alpha {
            t[3] = 1.0;
        }
        let mut combined = match tsp.shading_mode {
            ShadingMode::Decal => [t[0], t[1], t[2], t[3]],
            ShadingMode::Modulate => [t[0] * base[0], t[1] * base[1], t[2] * base[2], t[3]],
            ShadingMode::DecalAlpha => {
                let ta = t[3];
                let inv_ta = 1.0 - ta;
                [
                    t[0] * ta + base[0] * inv_ta,
                    t[1] * ta + base[1] * inv_ta,
                    t[2] * ta + base[2] * inv_ta,
                    base[3],
                ]
            }
            ShadingMode::ModulateAlpha => {
                [t[0] * base[0], t[1] * base[1], t[2] * base[2], t[3] * base[3]]
            }
        };
        if has_offset {
            combined[0] = (combined[0] + offset[0]).clamp(0.0, 1.0);
            combined[1] = (combined[1] + offset[1]).clamp(0.0, 1.0);
            combined[2] = (combined[2] + offset[2]).clamp(0.0, 1.0);
        }
        combined
    } else {
        base
    };

    if tsp.color_clamp {
        out = clamp_color(out, scene.fog_clamp_min, scene.fog_clamp_max);
    }

    // Apply PowerVR2 table or per-vertex fog.
    match tsp.fog_mode {
        FogMode::Disabled => {}
        FogMode::LookupTable => {
            let f = scene.fog_table_lookup(inv_w).clamp(0.0, 1.0);
            let inv_f = 1.0 - f;
            out[0] = out[0] * inv_f + scene.fog_col_ram[0] * f;
            out[1] = out[1] * inv_f + scene.fog_col_ram[1] * f;
            out[2] = out[2] * inv_f + scene.fog_col_ram[2] * f;
        }
        FogMode::PerVertex => {
            let f = offset[3].clamp(0.0, 1.0);
            let inv_f = 1.0 - f;
            out[0] = out[0] * inv_f + scene.fog_col_vert[0] * f;
            out[1] = out[1] * inv_f + scene.fog_col_vert[1] * f;
            out[2] = out[2] * inv_f + scene.fog_col_vert[2] * f;
        }
        FogMode::LookupTableMode2 => {
            let f = scene.fog_table_lookup(inv_w).clamp(0.0, 1.0);
            out[0] = scene.fog_col_ram[0];
            out[1] = scene.fog_col_ram[1];
            out[2] = scene.fog_col_ram[2];
            out[3] = f;
        }
    }

    out
}

#[inline]
fn clamp_color(c: [f32; 4], min: [f32; 4], max: [f32; 4]) -> [f32; 4] {
    [
        c[0].clamp(min[0], max[0]),
        c[1].clamp(min[1], max[1]),
        c[2].clamp(min[2], max[2]),
        c[3].clamp(min[3], max[3]),
    ]
}

fn sample_texture(
    tex: &DecodedTexture,
    u: f32,
    v: f32,
    tsp: TspWord,
    override_mode: TextureFilter,
) -> [f32; 4] {
    let bilinear = match override_mode {
        TextureFilter::Native => tsp.filter_mode != FilterMode::Point,
        TextureFilter::Bilinear => true,
        TextureFilter::Nearest => false,
    };

    let w = tex.width as i32;
    let h = tex.height as i32;

    if !bilinear {
        let su = wrap_coord(u, tsp.clamp_u, tsp.flip_u);
        let sv = wrap_coord(v, tsp.clamp_v, tsp.flip_v);
        let tx = ((su * w as f32).floor() as i32).clamp(0, w - 1) as u32;
        let ty = ((sv * h as f32).floor() as i32).clamp(0, h - 1) as u32;
        return fetch_texel(tex, tx, ty);
    }

    // Bilinear 2x2 filtering in texel-center space.
    let fu = u * w as f32 - 0.5;
    let fv = v * h as f32 - 0.5;
    let ix0 = fu.floor() as i32;
    let iy0 = fv.floor() as i32;
    let fx = fu - ix0 as f32;
    let fy = fv - iy0 as f32;

    let x0 = wrap_texel_idx(ix0, w, tsp.clamp_u, tsp.flip_u);
    let x1 = wrap_texel_idx(ix0 + 1, w, tsp.clamp_u, tsp.flip_u);
    let y0 = wrap_texel_idx(iy0, h, tsp.clamp_v, tsp.flip_v);
    let y1 = wrap_texel_idx(iy0 + 1, h, tsp.clamp_v, tsp.flip_v);

    let c00 = fetch_texel(tex, x0, y0);
    let c10 = fetch_texel(tex, x1, y0);
    let c01 = fetch_texel(tex, x0, y1);
    let c11 = fetch_texel(tex, x1, y1);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    [
        c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
        c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
        c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
        c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11,
    ]
}

#[inline]
fn wrap_coord(c: f32, clamp: bool, flip: bool) -> f32 {
    if !c.is_finite() {
        return 0.0;
    }
    if clamp {
        c.clamp(0.0, 0.999_999_94)
    } else if flip {
        let floor = c.floor();
        let period = floor as i32;
        let frac = c - floor;
        if (period & 1) != 0 { (1.0 - frac).clamp(0.0, 0.999_999_94) } else { frac }
    } else {
        c.rem_euclid(1.0)
    }
}

#[inline]
fn wrap_texel_idx(idx: i32, dim: i32, clamp: bool, flip: bool) -> u32 {
    if clamp {
        idx.clamp(0, dim - 1) as u32
    } else if flip {
        let period = idx.div_euclid(dim);
        let rem = idx.rem_euclid(dim);
        if (period & 1) != 0 { (dim - 1 - rem) as u32 } else { rem as u32 }
    } else {
        idx.rem_euclid(dim) as u32
    }
}

#[inline]
fn fetch_texel(tex: &DecodedTexture, x: u32, y: u32) -> [f32; 4] {
    let off = ((y * tex.width + x) * 4) as usize;
    [
        f32::from(tex.rgba[off]) / 255.0,
        f32::from(tex.rgba[off + 1]) / 255.0,
        f32::from(tex.rgba[off + 2]) / 255.0,
        f32::from(tex.rgba[off + 3]) / 255.0,
    ]
}

#[inline]
fn blend_pixel(
    primary: &mut [f32; 4],
    secondary: &mut [f32; 4],
    frag: [f32; 4],
    src_blend: BlendFactor,
    dst_blend: BlendFactor,
    src_select: bool,
    dst_select: bool,
) {
    let src = if src_select { *secondary } else { frag };
    let dst = if dst_select { *secondary } else { *primary };

    let sf = eval_blend_factor(src_blend, src, dst, true);
    let df = eval_blend_factor(dst_blend, src, dst, false);

    let out = [
        (src[0] * sf[0] + dst[0] * df[0]).clamp(0.0, 1.0),
        (src[1] * sf[1] + dst[1] * df[1]).clamp(0.0, 1.0),
        (src[2] * sf[2] + dst[2] * df[2]).clamp(0.0, 1.0),
        (src[3] * sf[3] + dst[3] * df[3]).clamp(0.0, 1.0),
    ];

    if dst_select {
        *secondary = out;
    } else {
        *primary = out;
    }
}

#[inline]
fn eval_blend_factor(factor: BlendFactor, src: [f32; 4], dst: [f32; 4], is_src: bool) -> [f32; 4] {
    match factor {
        BlendFactor::Zero => [0.0; 4],
        BlendFactor::One => [1.0; 4],
        BlendFactor::OtherColor => {
            if is_src {
                dst
            } else {
                src
            }
        }
        BlendFactor::InvOtherColor => {
            let o = if is_src { dst } else { src };
            [1.0 - o[0], 1.0 - o[1], 1.0 - o[2], 1.0 - o[3]]
        }
        BlendFactor::SrcAlpha => [src[3]; 4],
        BlendFactor::InvSrcAlpha => [1.0 - src[3]; 4],
        BlendFactor::DstAlpha => [dst[3]; 4],
        BlendFactor::InvDstAlpha => [1.0 - dst[3]; 4],
    }
}

#[derive(Clone, Copy)]
enum ModifierOp {
    Parity,
    Include,
    Exclude,
}

/// Evaluates whether a translucent fragment at `(px, py, inv_w)` lies inside
/// the resolved set of translucent modifier volumes (`ListType::TranslucentModifier`).
fn point_inside_modifiers(
    px: f32,
    py: f32,
    inv_w: f32,
    draws: &[ModifierVolumeDraw],
    tris: &[ModifierTriangle],
    vp_w: f32,
    ws_scale: Option<f32>,
) -> bool {
    let spx = to_subpixel(px);
    let spy = to_subpixel(py);
    let mut inside = false;
    let mut parity = false;
    let mut parity_dirty = false;
    for draw in draws {
        let start = draw.first_tri as usize;
        let end = (start + draw.tri_count as usize).min(tris.len());
        let hit_tri = |tri: &ModifierTriangle| -> bool {
            let [mut a, mut b, mut c] = tri.verts;
            if ws_scale.is_some() {
                a[0] = apply_widescreen_x(a[0], a[2], vp_w, false, ws_scale);
                b[0] = apply_widescreen_x(b[0], b[2], vp_w, false, ws_scale);
                c[0] = apply_widescreen_x(c[0], c[2], vp_w, false, ws_scale);
            }
            let sx0 = to_subpixel(a[0]);
            let sy0 = to_subpixel(a[1]);
            let sx1 = to_subpixel(b[0]);
            let sy1 = to_subpixel(b[1]);
            let sx2 = to_subpixel(c[0]);
            let sy2 = to_subpixel(c[1]);
            let det = (sx1 - sx0) * (sy2 - sy0) - (sx2 - sx0) * (sy1 - sy0);
            if det == 0 {
                return false;
            }
            let (a0x, a0y, b0x, b0y, a1x, a1y, b1x, b1y, a2x, a2y, b2x, b2y) = if det > 0 {
                (sx1, sy1, sx2, sy2, sx2, sy2, sx0, sy0, sx0, sy0, sx1, sy1)
            } else {
                (sx2, sy2, sx1, sy1, sx0, sy0, sx2, sy2, sx1, sy1, sx0, sy0)
            };
            let dx0 = b0x - a0x;
            let dy0 = b0y - a0y;
            let dx1 = b1x - a1x;
            let dy1 = b1y - a1y;
            let dx2 = b2x - a2x;
            let dy2 = b2y - a2y;
            let e0 = dx0 * (spy - a0y) - (spx - a0x) * dy0;
            let e1 = dx1 * (spy - a1y) - (spx - a1x) * dy1;
            let e2 = dx2 * (spy - a2y) - (spx - a2x) * dy2;
            if (e0 + top_left_bias(dx0, dy0)) >= 0
                && (e1 + top_left_bias(dx1, dy1)) >= 0
                && (e2 + top_left_bias(dx2, dy2)) >= 0
            {
                let inv_det = 1.0 / (det.unsigned_abs() as f32);
                let z_mod = (e0 as f32 * a[2] + e1 as f32 * b[2] + e2 as f32 * c[2]) * inv_det;
                z_mod > inv_w
            } else {
                false
            }
        };
        let slice = &tris[start..end];
        match draw.mode {
            ModifierVolumeMode::Normal => {
                for tri in slice {
                    if hit_tri(tri) {
                        parity = !parity;
                    }
                    parity_dirty = true;
                }
            }
            ModifierVolumeMode::InclusionLast => {
                let mut iter = slice.iter();
                if parity_dirty {
                    if let Some(first) = iter.next()
                        && hit_tri(first)
                    {
                        parity = !parity;
                    }
                    if parity {
                        inside = true;
                        parity = false;
                    }
                    parity_dirty = false;
                }
                for tri in iter {
                    if hit_tri(tri) {
                        inside = true;
                    }
                }
            }
            ModifierVolumeMode::ExclusionLast => {
                let mut iter = slice.iter();
                if parity_dirty {
                    if let Some(first) = iter.next()
                        && hit_tri(first)
                    {
                        parity = !parity;
                    }
                    if parity {
                        inside = false;
                        parity = false;
                    }
                    parity_dirty = false;
                }
                for tri in iter {
                    if hit_tri(tri) {
                        inside = false;
                    }
                }
            }
        }
    }
    inside
}
