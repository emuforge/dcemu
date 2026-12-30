//! Native headless OpenGL ES 3.0 runner executing the literal WebGL2 GLSL ES 3.00 shaders
//! from `apps/dcemu-wasm/dcemu-gpu.mjs` against `"PVR2"` binary command packets via EGL + `glow`.

#![cfg(target_os = "linux")]

use std::ffi::c_void;
use std::path::Path;

use dc_pvr_packet::{
    PASS_BG_QUAD, PASS_OPAQUE, PASS_OPAQUE_TWO_VOL, PASS_PUNCH_THROUGH, PASS_TRANSLUCENT,
};
use forge_wasm_compare::extract_js_template;
use glow::HasContext as _;
use khronos_egl as egl;

use crate::wgpu_pvr2::{ParsedPvr2, parse_pvr2};

const MAX_TEX_SLOTS: usize = 1024;

struct GlTexSlot {
    tex: glow::Texture,
    width: u32,
    height: u32,
}

pub struct Gl2Pvr2Runner {
    _egl: egl::DynamicInstance<egl::EGL1_4>,
    egl_display: egl::Display,
    egl_surface: egl::Surface,
    egl_context: egl::Context,
    gl: glow::Context,

    pvr_prog: glow::Program,
    mod_prog: glow::Program,
    shadow_prog: glow::Program,

    u_pvr_tex: Option<glow::UniformLocation>,
    u_pvr_vp_fog: Option<glow::UniformLocation>,
    u_pvr_fog_ram: Option<glow::UniformLocation>,
    u_pvr_fog_vert: Option<glow::UniformLocation>,
    u_pvr_clamp_min: Option<glow::UniformLocation>,
    u_pvr_clamp_max: Option<glow::UniformLocation>,
    u_pvr_flags: Option<glow::UniformLocation>,
    u_pvr_fb_h: Option<glow::UniformLocation>,
    u_pvr_z01: Option<glow::UniformLocation>,

    u_mod_vp: Option<glow::UniformLocation>,
    u_mod_z01: Option<glow::UniformLocation>,
    u_shadow_scale: Option<glow::UniformLocation>,

    fog_ubo: glow::Buffer,
    vtx_buf: glow::Buffer,
    idx_buf: glow::Buffer,
    trans_idx_buf: glow::Buffer,
    mod_vtx_buf: glow::Buffer,
    pvr_vao: glow::VertexArray,
    mod_vao: glow::VertexArray,
    empty_vao: glow::VertexArray,
    dummy_tex: glow::Texture,

    fbo: Option<glow::Framebuffer>,
    color_tex: Option<glow::Texture>,
    depth_rbo: Option<glow::Renderbuffer>,
    target_w: u32,
    target_h: u32,

    tex_slots: Vec<Option<GlTexSlot>>,
    idx_scratch: Vec<u32>,
}

fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
) -> Result<glow::Program, String> {
    // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
    unsafe {
        let vs = gl.create_shader(glow::VERTEX_SHADER).map_err(|e| format!("create VS: {e}"))?;
        gl.shader_source(vs, vs_src);
        gl.compile_shader(vs);
        if !gl.get_shader_compile_status(vs) {
            let log = gl.get_shader_info_log(vs);
            gl.delete_shader(vs);
            return Err(format!("WebGL2 VS compile failed: {log}"));
        }

        let fs = gl.create_shader(glow::FRAGMENT_SHADER).map_err(|e| format!("create FS: {e}"))?;
        gl.shader_source(fs, fs_src);
        gl.compile_shader(fs);
        if !gl.get_shader_compile_status(fs) {
            let log = gl.get_shader_info_log(fs);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            return Err(format!("WebGL2 FS compile failed: {log}"));
        }

        let prog = gl.create_program().map_err(|e| format!("create program: {e}"))?;
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("WebGL2 program link failed: {log}"));
        }
        Ok(prog)
    }
}

fn gl_depth_func(mode: u32) -> u32 {
    match mode & 7 {
        0 => glow::NEVER,
        1 => glow::LESS,
        2 => glow::EQUAL,
        3 => glow::LEQUAL,
        4 => glow::GREATER,
        5 => glow::NOTEQUAL,
        6 => glow::GEQUAL,
        _ => glow::ALWAYS,
    }
}

fn gl_blend_factor(code: u32, is_src: bool) -> u32 {
    match code & 7 {
        0 => glow::ZERO,
        1 => glow::ONE,
        2 => {
            if is_src {
                glow::DST_COLOR
            } else {
                glow::SRC_COLOR
            }
        }
        3 => {
            if is_src {
                glow::ONE_MINUS_DST_COLOR
            } else {
                glow::ONE_MINUS_SRC_COLOR
            }
        }
        4 => glow::SRC_ALPHA,
        5 => glow::ONE_MINUS_SRC_ALPHA,
        6 => glow::DST_ALPHA,
        _ => glow::ONE_MINUS_DST_ALPHA,
    }
}

fn apply_gl_cull(gl: &glow::Context, cull_mode: u32) {
    // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
    unsafe {
        let c = cull_mode & 3;
        if c == 2 {
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::BACK);
        } else if c == 3 {
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::FRONT);
        } else {
            gl.disable(glow::CULL_FACE);
        }
    }
}

impl Gl2Pvr2Runner {
    pub fn new(mjs_path: &Path) -> Result<Self, String> {
        let mjs = std::fs::read_to_string(mjs_path)
            .map_err(|e| format!("read {}: {e}", mjs_path.display()))?;
        let pvr_vs = extract_js_template(&mjs, "const GLSL_PVR_VERT = `")?;
        let pvr_fs = extract_js_template(&mjs, "const GLSL_PVR_FRAG = `")?;
        let mod_vs = extract_js_template(&mjs, "const GLSL_MODVOL_VERT = `")?;
        let fs_vs = extract_js_template(&mjs, "const GLSL_FULLSCREEN_VERT = `")?;
        let sh_fs = extract_js_template(&mjs, "const GLSL_SHADOW_FRAG = `")?;

        // SAFETY: Loading standard system `libEGL.so.1` via khronos-egl dynamic loader.
        let egl_inst = unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required() }
            .map_err(|e| format!("load libEGL failed: {e}"))?;

        // SAFETY: `EGL_DEFAULT_DISPLAY` is always a valid sentinel native display handle.
        let display = unsafe { egl_inst.get_display(egl::DEFAULT_DISPLAY) }
            .ok_or_else(|| "EGL get_display(DEFAULT_DISPLAY) failed".to_string())?;
        egl_inst.initialize(display).map_err(|e| format!("EGL initialize failed: {e}"))?;
        egl_inst
            .bind_api(egl::OPENGL_ES_API)
            .map_err(|e| format!("EGL bind_api(OPENGL_ES_API) failed: {e}"))?;

        let cfg_attribs = [
            egl::SURFACE_TYPE,
            egl::PBUFFER_BIT,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::ALPHA_SIZE,
            8,
            egl::DEPTH_SIZE,
            24,
            egl::STENCIL_SIZE,
            8,
            egl::NONE,
        ];
        let config = egl_inst
            .choose_first_config(display, &cfg_attribs)
            .map_err(|e| format!("EGL choose_config failed: {e}"))?
            .ok_or_else(|| "no matching EGL ES3 pbuffer config".to_string())?;

        let pb_attribs = [egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE];
        let surface = egl_inst
            .create_pbuffer_surface(display, config, &pb_attribs)
            .map_err(|e| format!("EGL create_pbuffer_surface failed: {e}"))?;

        let ctx_attribs = [egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 0, egl::NONE];
        let context = egl_inst
            .create_context(display, config, None, &ctx_attribs)
            .map_err(|e| format!("EGL create_context(ES 3.0) failed: {e}"))?;

        egl_inst
            .make_current(display, Some(surface), Some(surface), Some(context))
            .map_err(|e| format!("EGL make_current failed: {e}"))?;

        // SAFETY: EGL ES 3.0 context is current; resolving GLES3 entrypoints via eglGetProcAddress.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl_inst.get_proc_address(name).map_or(std::ptr::null(), |p| p as *const c_void)
            })
        };

        let pvr_prog = compile_program(&gl, &pvr_vs, &pvr_fs)?;
        let mod_prog = compile_program(&gl, &mod_vs, &sh_fs)?;
        let shadow_prog = compile_program(&gl, &fs_vs, &sh_fs)?;

        // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
        unsafe {
            let renderer = gl.get_parameter_string(glow::RENDERER);
            let version = gl.get_parameter_string(glow::VERSION);
            eprintln!("dcemu-wasm-compare: WebGL2 (GLES3) on `{renderer}` ({version})");

            let u_pvr_tex = gl.get_uniform_location(pvr_prog, "u_tex");
            let u_pvr_vp_fog = gl.get_uniform_location(pvr_prog, "u_vp_fog");
            let u_pvr_fog_ram = gl.get_uniform_location(pvr_prog, "u_fog_ram");
            let u_pvr_fog_vert = gl.get_uniform_location(pvr_prog, "u_fog_vert");
            let u_pvr_clamp_min = gl.get_uniform_location(pvr_prog, "u_clamp_min");
            let u_pvr_clamp_max = gl.get_uniform_location(pvr_prog, "u_clamp_max");
            let u_pvr_flags = gl.get_uniform_location(pvr_prog, "u_flags");
            let u_pvr_fb_h = gl.get_uniform_location(pvr_prog, "u_fb_h_scaled");
            let u_pvr_z01 = gl.get_uniform_location(pvr_prog, "u_z_zero_to_one");
            if let Some(fog_idx) = gl.get_uniform_block_index(pvr_prog, "FogTableUbo") {
                gl.uniform_block_binding(pvr_prog, fog_idx, 0);
            }

            let u_mod_vp = gl.get_uniform_location(mod_prog, "u_vp");
            let u_mod_z01 = gl.get_uniform_location(mod_prog, "u_z_zero_to_one");
            let u_shadow_scale = gl.get_uniform_location(shadow_prog, "u_shadow_scale");

            let fog_ubo = gl.create_buffer().map_err(|e| format!("create fog_ubo: {e}"))?;
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(fog_ubo));
            gl.buffer_data_size(glow::UNIFORM_BUFFER, 512, glow::DYNAMIC_DRAW);
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(fog_ubo));

            let vtx_buf = gl.create_buffer().map_err(|e| format!("create vtx_buf: {e}"))?;
            let idx_buf = gl.create_buffer().map_err(|e| format!("create idx_buf: {e}"))?;
            let trans_idx_buf =
                gl.create_buffer().map_err(|e| format!("create trans_idx_buf: {e}"))?;
            let mod_vtx_buf = gl.create_buffer().map_err(|e| format!("create mod_vtx_buf: {e}"))?;

            let pvr_vao = gl.create_vertex_array().map_err(|e| format!("create pvr_vao: {e}"))?;
            gl.bind_vertex_array(Some(pvr_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vtx_buf));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(idx_buf));
            for loc in 0..6u32 {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, 4, glow::FLOAT, false, 96, (loc * 16) as i32);
            }

            let mod_vao = gl.create_vertex_array().map_err(|e| format!("create mod_vao: {e}"))?;
            gl.bind_vertex_array(Some(mod_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(mod_vtx_buf));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);

            let empty_vao =
                gl.create_vertex_array().map_err(|e| format!("create empty_vao: {e}"))?;
            gl.bind_vertex_array(None);

            let dummy_tex = gl.create_texture().map_err(|e| format!("create dummy_tex: {e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(dummy_tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            let white = [255u8, 255, 255, 255];
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                1,
                1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&white)),
            );

            Ok(Self {
                _egl: egl_inst,
                egl_display: display,
                egl_surface: surface,
                egl_context: context,
                gl,
                pvr_prog,
                mod_prog,
                shadow_prog,
                u_pvr_tex,
                u_pvr_vp_fog,
                u_pvr_fog_ram,
                u_pvr_fog_vert,
                u_pvr_clamp_min,
                u_pvr_clamp_max,
                u_pvr_flags,
                u_pvr_fb_h,
                u_pvr_z01,
                u_mod_vp,
                u_mod_z01,
                u_shadow_scale,
                fog_ubo,
                vtx_buf,
                idx_buf,
                trans_idx_buf,
                mod_vtx_buf,
                pvr_vao,
                mod_vao,
                empty_vao,
                dummy_tex,
                fbo: None,
                color_tex: None,
                depth_rbo: None,
                target_w: 0,
                target_h: 0,
                tex_slots: (0..MAX_TEX_SLOTS).map(|_| None).collect(),
                idx_scratch: Vec::new(),
            })
        }
    }

    fn reset_tex_cache(&mut self) {
        // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
        unsafe {
            for slot in &mut self.tex_slots {
                if let Some(entry) = slot.take() {
                    self.gl.delete_texture(entry.tex);
                }
            }
        }
    }

    fn ensure_targets(&mut self, w: u32, h: u32) -> Result<(), String> {
        if self.target_w == w && self.target_h == h && self.fbo.is_some() {
            return Ok(());
        }
        // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
        unsafe {
            if let Some(f) = self.fbo.take() {
                self.gl.delete_framebuffer(f);
            }
            if let Some(t) = self.color_tex.take() {
                self.gl.delete_texture(t);
            }
            if let Some(r) = self.depth_rbo.take() {
                self.gl.delete_renderbuffer(r);
            }

            let color_tex =
                self.gl.create_texture().map_err(|e| format!("create color_tex: {e}"))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(color_tex));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w as i32,
                h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );

            let depth_rbo =
                self.gl.create_renderbuffer().map_err(|e| format!("create depth_rbo: {e}"))?;
            self.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth_rbo));
            self.gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::DEPTH32F_STENCIL8,
                w as i32,
                h as i32,
            );

            let fbo = self.gl.create_framebuffer().map_err(|e| format!("create fbo: {e}"))?;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(color_tex),
                0,
            );
            self.gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_STENCIL_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth_rbo),
            );
            let status = self.gl.check_framebuffer_status(glow::FRAMEBUFFER);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("WebGL2 FBO incomplete: 0x{status:X}"));
            }

            self.fbo = Some(fbo);
            self.color_tex = Some(color_tex);
            self.depth_rbo = Some(depth_rbo);
            self.target_w = w;
            self.target_h = h;
            Ok(())
        }
    }

    pub fn render(&mut self, packet_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
        self.render_prefix(packet_bytes, None)
    }

    pub fn render_prefix(
        &mut self,
        packet_bytes: &[u8],
        max_draw_ops: Option<usize>,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let p = parse_pvr2(packet_bytes)?;
        self.render_parsed(&p, max_draw_ops)
    }

    fn render_parsed(
        &mut self,
        p: &ParsedPvr2<'_>,
        max_draw_ops: Option<usize>,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        if p.reset_tex_cache {
            self.reset_tex_cache();
        }
        if p.has_2d {
            return Ok((p.fb2d_w, p.fb2d_h, p.fb2d_rgba.to_vec()));
        }

        let out_w = p.scaled_w;
        let out_h = p.scaled_h;
        self.ensure_targets(out_w, out_h)?;

        // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
        unsafe {
            for u in &p.tex_uploads {
                let slot_idx = u.slot as usize;
                if slot_idx >= MAX_TEX_SLOTS || u.width == 0 || u.height == 0 {
                    continue;
                }
                if let Some(entry) = self.tex_slots[slot_idx].as_mut() {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(entry.tex));
                    self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                    if entry.width != u.width || entry.height != u.height {
                        self.gl.tex_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            glow::RGBA8 as i32,
                            u.width as i32,
                            u.height as i32,
                            0,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(u.rgba)),
                        );
                        entry.width = u.width;
                        entry.height = u.height;
                    } else {
                        self.gl.tex_sub_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            0,
                            0,
                            u.width as i32,
                            u.height as i32,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(u.rgba)),
                        );
                    }
                } else {
                    let tex =
                        self.gl.create_texture().map_err(|e| format!("create tex slot: {e}"))?;
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    self.gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_WRAP_S,
                        glow::CLAMP_TO_EDGE as i32,
                    );
                    self.gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_WRAP_T,
                        glow::CLAMP_TO_EDGE as i32,
                    );
                    self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                    self.gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        u.width as i32,
                        u.height as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(u.rgba)),
                    );
                    self.tex_slots[slot_idx] =
                        Some(GlTexSlot { tex, width: u.width, height: u.height });
                }
            }

            self.gl.bind_vertex_array(None);
            self.gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.fog_ubo));
            self.gl.buffer_sub_data_u8_slice(glow::UNIFORM_BUFFER, 0, p.fog_table);

            if !p.verts.is_empty() {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vtx_buf));
                self.gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, p.verts, glow::STREAM_DRAW);
            }

            let op_limit =
                max_draw_ops.unwrap_or(p.draw_op_count as usize).min(p.draw_op_count as usize);

            if !p.indices.is_empty() {
                let idx_count = p.index_count as usize;
                self.idx_scratch.clear();
                self.idx_scratch.reserve(idx_count);
                for chunk in p.indices.as_chunks::<4>().0.iter().take(idx_count) {
                    self.idx_scratch.push(u32::from_le_bytes(*chunk));
                }
                // Un-rotate flat-shaded triangle indices (v2, v0, v1) -> (v0, v1, v2)
                // verbatim as in `WebGl2Pvr2Renderer.present()` in `dcemu-gpu.mjs`.
                for i in 0..p.draw_op_count as usize {
                    let b = i * 9;
                    let pass_id = p.draw_ops[b];
                    if pass_id == PASS_OPAQUE_TWO_VOL {
                        continue;
                    }
                    if (p.draw_ops[b + 4] & (1 << 12)) == 0 {
                        continue;
                    }
                    let start = p.draw_ops[b + 1] as usize;
                    let end = (start + p.draw_ops[b + 2] as usize).min(idx_count);
                    let mut k = start;
                    while k + 2 < end {
                        let v2 = self.idx_scratch[k];
                        self.idx_scratch[k] = self.idx_scratch[k + 1];
                        self.idx_scratch[k + 1] = self.idx_scratch[k + 2];
                        self.idx_scratch[k + 2] = v2;
                        k += 3;
                    }
                }
                let mut idx_bytes = Vec::with_capacity(self.idx_scratch.len() * 4);
                for &idx in &self.idx_scratch {
                    idx_bytes.extend_from_slice(&idx.to_le_bytes());
                }
                self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.idx_buf));
                self.gl.buffer_data_u8_slice(
                    glow::ELEMENT_ARRAY_BUFFER,
                    &idx_bytes,
                    glow::STREAM_DRAW,
                );
            }

            if !p.mod_verts.is_empty() {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.mod_vtx_buf));
                self.gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, p.mod_verts, glow::STREAM_DRAW);
            }

            self.gl.bind_framebuffer(glow::FRAMEBUFFER, self.fbo);
            self.gl.viewport(0, 0, out_w as i32, out_h as i32);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.color_mask(true, true, true, true);
            self.gl.depth_mask(true);
            self.gl.stencil_mask(0xff);
            self.gl.clear_color(
                p.clear_color[0],
                p.clear_color[1],
                p.clear_color[2],
                p.clear_color[3],
            );
            let clear_z = if p.bg_depth_ndc <= 0.0 {
                0.0
            } else {
                ((p.bg_depth_ndc.max(1e-30).log2() + 100.0) * 0.01 - 2e-7).clamp(0.0, 1.0)
            };
            self.gl.clear_depth_f32(clear_z);
            self.gl.clear_stencil(0);
            self.gl
                .clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT);

            let sc_x = p.scissor_x.min(out_w.saturating_sub(1));
            let sc_y_top = p.scissor_y.min(out_h.saturating_sub(1));
            let sc_w = p.scissor_w.min(out_w.saturating_sub(sc_x)).max(1);
            let sc_h = p.scissor_h.min(out_h.saturating_sub(sc_y_top)).max(1);
            self.gl.enable(glow::SCISSOR_TEST);
            self.gl.scissor(
                sc_x as i32,
                out_h.saturating_sub(sc_y_top + sc_h) as i32,
                sc_w as i32,
                sc_h as i32,
            );

            self.gl.front_face(glow::CW);
            self.gl.use_program(Some(self.pvr_prog));
            self.gl.uniform_1_i32(self.u_pvr_tex.as_ref(), 0);
            self.gl.uniform_4_f32(
                self.u_pvr_vp_fog.as_ref(),
                p.base_w as f32,
                p.base_h as f32,
                p.fog_density,
                p.pt_alpha_ref,
            );
            self.gl.uniform_4_f32(
                self.u_pvr_fog_ram.as_ref(),
                p.fog_col_ram[0],
                p.fog_col_ram[1],
                p.fog_col_ram[2],
                p.shadow_scale,
            );
            self.gl.uniform_4_f32(
                self.u_pvr_fog_vert.as_ref(),
                p.fog_col_vert[0],
                p.fog_col_vert[1],
                p.fog_col_vert[2],
                p.eff_scale_x,
            );
            self.gl.uniform_4_f32(
                self.u_pvr_clamp_min.as_ref(),
                p.fog_clamp_min[0],
                p.fog_clamp_min[1],
                p.fog_clamp_min[2],
                p.fog_clamp_min[3],
            );
            self.gl.uniform_4_f32(
                self.u_pvr_clamp_max.as_ref(),
                p.fog_clamp_max[0],
                p.fog_clamp_max[1],
                p.fog_clamp_max[2],
                p.fog_clamp_max[3],
            );
            self.gl.uniform_1_f32(self.u_pvr_fb_h.as_ref(), out_h as f32);
            self.gl.uniform_1_i32(self.u_pvr_z01.as_ref(), 0);

            let has_geom = p.vert_count > 0 && p.index_count > 0;

            let draw_one_op =
                |i: usize, mode: u8, override_range: Option<(u32, u32)>| {
                    let b = i * 9;
                    let (first_idx, idx_count) = override_range
                        .unwrap_or((p.draw_ops[b + 1], p.draw_ops[b + 2]));
                    if idx_count == 0 {
                        return;
                    }
                let tex_slot = p.draw_ops[b + 3];
                let mut flags_x = p.draw_ops[b + 4];
                let user_clip = p.draw_ops[b + 5];
                let oit_meta = p.draw_ops[b + 6];
                let state = p.draw_ops[b + 7];
                let depth_mode = state & 7;
                let depth_write = ((state >> 3) & 1) != 0;
                let cull_mode = (state >> 4) & 3;
                let bilinear = ((state >> 6) & 1) != 0;
                let shadow_aff = ((state >> 7) & 1) != 0;

                match mode {
                    0 => {
                        // bg
                        self.gl.disable(glow::BLEND);
                        self.gl.enable(glow::DEPTH_TEST);
                        self.gl.depth_func(glow::ALWAYS);
                        self.gl.depth_mask(false);
                        self.gl.disable(glow::CULL_FACE);
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl.stencil_func(glow::ALWAYS, 0x00, 0xff);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::REPLACE);
                        self.gl.stencil_mask(0x04);
                    }
                    1 => {
                        // opaque / punch-through
                        self.gl.disable(glow::BLEND);
                        self.gl.enable(glow::DEPTH_TEST);
                        self.gl.depth_func(gl_depth_func(depth_mode));
                        self.gl.depth_mask(depth_write);
                        apply_gl_cull(&self.gl, cull_mode);
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl.stencil_func(
                            glow::ALWAYS,
                            if shadow_aff { 0x04 } else { 0x00 },
                            0xff,
                        );
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::REPLACE);
                        self.gl.stencil_mask(0x04);
                    }
                    2 => {
                        // two_vol
                        self.gl.disable(glow::BLEND);
                        self.gl.enable(glow::DEPTH_TEST);
                        self.gl.depth_func(glow::EQUAL);
                        self.gl.depth_mask(false);
                        apply_gl_cull(&self.gl, cull_mode);
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl.stencil_func(glow::EQUAL, 0x02, 0x02);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                        self.gl.stencil_mask(0x00);
                    }
                    _ => {
                        // blend (translucent)
                        if depth_mode == 0 {
                            return;
                        }
                        self.gl.enable(glow::BLEND);
                        let src_code = oit_meta & 7;
                        let dst_code = (oit_meta >> 3) & 7;
                        self.gl.blend_func(
                            gl_blend_factor(src_code, true),
                            gl_blend_factor(dst_code, false),
                        );
                        self.gl.blend_equation(glow::FUNC_ADD);
                        self.gl.enable(glow::DEPTH_TEST);
                        if p.autosort {
                            self.gl.depth_func(glow::GEQUAL);
                            self.gl.depth_mask(false);
                        } else {
                            self.gl.depth_func(gl_depth_func(depth_mode));
                            self.gl.depth_mask(depth_write);
                            if depth_write && src_code == 4 && (dst_code == 5 || dst_code == 1) {
                                flags_x |= 1 << 21;
                            }
                        }
                        apply_gl_cull(&self.gl, cull_mode);
                        self.gl.disable(glow::STENCIL_TEST);
                    }
                }

                self.gl.active_texture(glow::TEXTURE0);
                let tex = if tex_slot != u32::MAX && (tex_slot as usize) < MAX_TEX_SLOTS {
                    self.tex_slots[tex_slot as usize].as_ref().map_or(self.dummy_tex, |e| e.tex)
                } else {
                    self.dummy_tex
                };
                self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                let filt = if bilinear { glow::LINEAR as i32 } else { glow::NEAREST as i32 };
                self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filt);
                self.gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filt);

                self.gl.uniform_4_u32(self.u_pvr_flags.as_ref(), flags_x, user_clip, oit_meta, 0);
                self.gl.draw_elements(
                    glow::TRIANGLES,
                    idx_count as i32,
                    glow::UNSIGNED_INT,
                    (first_idx * 4) as i32,
                );
            };

            let draw_pass = |target_pass: u32, mode: u8| {
                if !has_geom {
                    return;
                }
                self.gl.use_program(Some(self.pvr_prog));
                self.gl.bind_vertex_array(Some(self.pvr_vao));
                self.gl.color_mask(true, true, true, true);
                if mode == 3 && p.autosort && !p.verts.is_empty() {
                    // Per-triangle back-to-front painter's sort by ascending centroid 1/W,
                    // matching `WebGl2Pvr2Renderer.present()` in `dcemu-gpu.mjs`.
                    let mut tris: Vec<(f32, usize, usize, usize)> = Vec::new();
                    let mut prev_z = f32::NEG_INFINITY;
                    let mut already_sorted = true;
                    let idx_len = self.idx_scratch.len();
                    for i in 0..op_limit {
                        let b = i * 9;
                        if p.draw_ops[b] != target_pass {
                            continue;
                        }
                        if (p.draw_ops[b + 7] & 7) == 0 {
                            continue;
                        }
                        let first_idx = p.draw_ops[b + 1] as usize;
                        let idx_count = p.draw_ops[b + 2] as usize;
                        let end = (first_idx + idx_count).min(idx_len);
                        let mut k = first_idx;
                        while k + 2 < end {
                            let read_w = |vi: u32| -> f32 {
                                if vi < p.vert_count {
                                    let off = (vi as usize) * 96 + 8;
                                    if off + 4 <= p.verts.len() {
                                        let inv_w = f32::from_le_bytes([
                                            p.verts[off],
                                            p.verts[off + 1],
                                            p.verts[off + 2],
                                            p.verts[off + 3],
                                        ]);
                                        return 1.0 / inv_w.max(1e-7);
                                    }
                                }
                                1e7
                            };
                            let z = 3.0
                                / (read_w(self.idx_scratch[k])
                                    + read_w(self.idx_scratch[k + 1])
                                    + read_w(self.idx_scratch[k + 2]));
                            if z < prev_z {
                                already_sorted = false;
                            }
                            prev_z = z;
                            let ord = tris.len();
                            tris.push((z, ord, i, k));
                            k += 3;
                        }
                    }
                    if tris.is_empty() {
                        return;
                    }
                    if already_sorted {
                        for i in 0..op_limit {
                            if p.draw_ops[i * 9] != target_pass {
                                continue;
                            }
                            draw_one_op(i, mode, None);
                        }
                        return;
                    }
                    tris.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    let mut sorted_bytes = Vec::with_capacity(tris.len() * 12);
                    for &(_, _, _, k) in &tris {
                        sorted_bytes.extend_from_slice(&self.idx_scratch[k].to_le_bytes());
                        sorted_bytes.extend_from_slice(&self.idx_scratch[k + 1].to_le_bytes());
                        sorted_bytes.extend_from_slice(&self.idx_scratch[k + 2].to_le_bytes());
                    }
                    self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.trans_idx_buf));
                    self.gl.buffer_data_u8_slice(
                        glow::ELEMENT_ARRAY_BUFFER,
                        &sorted_bytes,
                        glow::STREAM_DRAW,
                    );
                    let mut run_start = 0usize;
                    while run_start < tris.len() {
                        let op_idx = tris[run_start].2;
                        let mut run_end = run_start + 1;
                        while run_end < tris.len() && tris[run_end].2 == op_idx {
                            run_end += 1;
                        }
                        draw_one_op(
                            op_idx,
                            mode,
                            Some(((run_start * 3) as u32, ((run_end - run_start) * 3) as u32)),
                        );
                        run_start = run_end;
                    }
                    self.gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.idx_buf));
                    return;
                }
                for i in 0..op_limit {
                    if p.draw_ops[i * 9] != target_pass {
                        continue;
                    }
                    draw_one_op(i, mode, None);
                }
            };

            if p.has_bg_quad {
                draw_pass(PASS_BG_QUAD, 0);
            }
            draw_pass(PASS_OPAQUE, 1);
            draw_pass(PASS_PUNCH_THROUGH, 1);

            if p.has_modvols && p.mod_op_count > 0 && p.mod_vert_count > 0 {
                self.gl.disable(glow::BLEND);
                self.gl.enable(glow::STENCIL_TEST);
                let mut parity_dirty = false;
                let draw_mod_tris = |first_v: u32,
                                     count_v: u32,
                                     cull: u32,
                                     direct: bool,
                                     inclusion: bool| {
                    self.gl.use_program(Some(self.mod_prog));
                    self.gl.uniform_2_f32(self.u_mod_vp.as_ref(), p.base_w as f32, p.base_h as f32);
                    self.gl.uniform_1_i32(self.u_mod_z01.as_ref(), 0);
                    self.gl.bind_vertex_array(Some(self.mod_vao));
                    self.gl.color_mask(false, false, false, false);
                    self.gl.enable(glow::DEPTH_TEST);
                    self.gl.depth_func(glow::GREATER);
                    self.gl.depth_mask(false);
                    apply_gl_cull(&self.gl, cull);
                    if direct {
                        self.gl.stencil_func(
                            glow::ALWAYS,
                            if inclusion { 0x02 } else { 0x00 },
                            0x02,
                        );
                        self.gl.stencil_op(
                            glow::KEEP,
                            glow::KEEP,
                            if inclusion { glow::REPLACE } else { glow::ZERO },
                        );
                        self.gl.stencil_mask(0x02);
                    } else {
                        self.gl.stencil_func(glow::ALWAYS, 0x01, 0x01);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::INVERT);
                        self.gl.stencil_mask(0x01);
                    }
                    self.gl.draw_arrays(glow::TRIANGLES, first_v as i32, count_v as i32);
                };

                for i in 0..p.mod_op_count as usize {
                    let b = i * 3;
                    let first_v = p.mod_ops[b];
                    let count_v = p.mod_ops[b + 1];
                    let mode = p.mod_ops[b + 2];
                    let kind = mode & 3;
                    let cull = (mode >> 2) & 3;
                    if kind == 0 {
                        if count_v > 0 {
                            draw_mod_tris(first_v, count_v, cull, false, false);
                            parity_dirty = true;
                        }
                    } else if kind == 1 || kind == 2 {
                        let inclusion = kind == 1;
                        let mut rem_first = first_v;
                        let mut rem_count = count_v;
                        if parity_dirty {
                            if rem_count >= 3 {
                                draw_mod_tris(rem_first, 3, cull, false, false);
                                rem_first += 3;
                                rem_count -= 3;
                            }
                            self.gl.use_program(Some(self.shadow_prog));
                            self.gl.bind_vertex_array(Some(self.empty_vao));
                            self.gl.color_mask(false, false, false, false);
                            self.gl.disable(glow::DEPTH_TEST);
                            self.gl.disable(glow::CULL_FACE);
                            if inclusion {
                                self.gl.stencil_func(glow::NOTEQUAL, 0x02, 0x01);
                                self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::REPLACE);
                            } else {
                                self.gl.stencil_func(glow::EQUAL, 0x01, 0x01);
                                self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::ZERO);
                            }
                            self.gl.stencil_mask(0x03);
                            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                            parity_dirty = false;
                        }
                        if rem_count > 0 {
                            draw_mod_tris(rem_first, rem_count, cull, true, inclusion);
                        }
                    }
                }

                if p.simple_shadow {
                    self.gl.use_program(Some(self.shadow_prog));
                    self.gl.uniform_1_f32(self.u_shadow_scale.as_ref(), p.shadow_scale);
                    self.gl.bind_vertex_array(Some(self.empty_vao));
                    self.gl.color_mask(true, true, true, true);
                    self.gl.disable(glow::DEPTH_TEST);
                    self.gl.disable(glow::CULL_FACE);
                    self.gl.enable(glow::BLEND);
                    self.gl.blend_func_separate(glow::DST_COLOR, glow::ZERO, glow::ZERO, glow::ONE);
                    self.gl.stencil_func(glow::EQUAL, 0x06, 0x06);
                    self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                    self.gl.stencil_mask(0x00);
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                } else {
                    draw_pass(PASS_OPAQUE_TWO_VOL, 2);
                }
            }

            draw_pass(PASS_TRANSLUCENT, 3);

            // Read back FBO color buffer and flip Y so row 0 is top-left (matching canvas).
            let row_bytes = (out_w * 4) as usize;
            let mut raw = vec![0u8; row_bytes * (out_h as usize)];
            self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            self.gl.read_pixels(
                0,
                0,
                out_w as i32,
                out_h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut raw)),
            );
            let mut out = vec![0u8; raw.len()];
            for y in 0..out_h as usize {
                let src_y = (out_h as usize - 1) - y;
                let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
                dst_row.copy_from_slice(&raw[src_y * row_bytes..(src_y + 1) * row_bytes]);
                // Match `GLSL_PRESENT_FRAG` (`out_color = vec4(rgb, 1.0)`) so alpha-blended
                // FBO pixels present opaque just like the WebGL2 canvas blit.
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
            Ok((out_w, out_h, out))
        }
    }
}

impl Drop for Gl2Pvr2Runner {
    fn drop(&mut self) {
        self.reset_tex_cache();
        // SAFETY: Active EGL OpenGL ES 3.0 context is current on this thread.
        unsafe {
            if let Some(f) = self.fbo.take() {
                self.gl.delete_framebuffer(f);
            }
            if let Some(t) = self.color_tex.take() {
                self.gl.delete_texture(t);
            }
            if let Some(r) = self.depth_rbo.take() {
                self.gl.delete_renderbuffer(r);
            }
            self.gl.delete_texture(self.dummy_tex);
            self.gl.delete_vertex_array(self.pvr_vao);
            self.gl.delete_vertex_array(self.mod_vao);
            self.gl.delete_vertex_array(self.empty_vao);
            self.gl.delete_buffer(self.fog_ubo);
            self.gl.delete_buffer(self.vtx_buf);
            self.gl.delete_buffer(self.idx_buf);
            self.gl.delete_buffer(self.trans_idx_buf);
            self.gl.delete_buffer(self.mod_vtx_buf);
            self.gl.delete_program(self.pvr_prog);
            self.gl.delete_program(self.mod_prog);
            self.gl.delete_program(self.shadow_prog);
        }
        let _ = self._egl.make_current(self.egl_display, None, None, None);
        let _ = self._egl.destroy_context(self.egl_display, self.egl_context);
        let _ = self._egl.destroy_surface(self.egl_display, self.egl_surface);
        let _ = self._egl.terminate(self.egl_display);
    }
}
