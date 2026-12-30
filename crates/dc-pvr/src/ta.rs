//! PowerVR2 Tile Accelerator (TA) 32-byte and 64-byte FIFO packet parser.
//!
//! Decodes all TA parameter types written to `0x1000_0000..=0x107F_FFFF`:
//! - Control parameters: End of List (`ParaType=0`), User Tile Clip (`ParaType=1`),
//!   Object List Set (`ParaType=2`).
//! - Global parameters: Polygon / Modifier Volume (`ParaType=4`, 32B & 64B
//!   variants including Intensity Mode 1/2, Offset, and Two-Volume) and Sprite
//!   (`ParaType=5`, 32B).
//! - Vertex parameters (`ParaType=7`): all Vertex Types 0 through 16 (32B & 64B,
//!   packed/floating/intensity color, 32-bit & 16-bit UV, two-volume, 4-corner
//!   sprites, modifier volume triangles, and `EndOfStrip` strip continuation).
//!
//! Reference: Marcus Comstedt (`mc.pp.se/dc/ta.html`), KallistiOS (Modified BSD)
//! `dc/pvr.h`, and `dreamcast.wiki` (facts only).

use forge_state::{StateIo, Stateful};

use crate::regs::unpack_argb8888_f32;
use crate::scene::{
    IspWord, ListType, ModifierTriangle, ModifierVolumeDraw, PolygonParams, PvrScene,
    SceneDrawGroup, SceneVertex, TcwWord, TileClipRect, TspWord, UserClipMode,
};

/// Result returned by [`TaParser::submit_packet`] after processing one 32-byte burst.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaPacketEvent {
    /// Packet processed (or first half of a 64-byte packet buffered).
    None,
    /// End-of-List received for the specified [`ListType`]; caller should raise
    /// the corresponding `ISTNRM` `END_OF_TRANSFER_*` interrupt.
    EndOfList(ListType),
    /// Reserved or unrecognized parameter control word encountered.
    IllegalParameter,
}

/// Active global parameter state governing how subsequent Vertex packets (`ParaType=7`)
/// are decoded.
#[derive(Clone, Debug, Default)]
struct ActiveGlobal {
    /// Active polygon/modifier list (`None` until a Global Parameter is submitted).
    list_type: Option<ListType>,
    /// True if the active Global Parameter was a Sprite (`ParaType=5`).
    is_sprite: bool,
    /// True if `PCW.ObjControl.Volume` was set (`bit 6`).
    volume: bool,
    /// Color format (`PCW[5:4]`: 0=Packed, 1=Float, 2=Intensity1, 3=Intensity2).
    col_type: u8,
    /// True if `PCW.ObjControl.Texture` (`bit 3`) was set.
    texture: bool,
    /// True if `PCW.ObjControl.Offset` (`bit 2`) was set.
    offset: bool,
    /// True if `PCW.ObjControl.UV16bit` (`bit 0`) was set.
    uv16: bool,
    /// Sprite constant base color (from Sprite Global `+0x10`).
    sprite_base_color: [f32; 4],
    /// Sprite constant offset color (from Sprite Global `+0x14`).
    sprite_offset_color: [f32; 4],
    /// Current `SceneDrawGroup` index in the active list (`Opaque`, `Translucent`, `PunchThrough`).
    active_group_idx: Option<usize>,
    /// Current `ModifierVolumeDraw` index in the active modifier list.
    active_mod_idx: Option<usize>,
}

/// Stateful Tile Accelerator FIFO packet decoder populating a [`PvrScene`].
#[derive(Clone, Debug)]
pub struct TaParser {
    /// Buffered first 32 bytes when awaiting the second half of a 64-byte packet.
    pending_first_half: [u8; 32],
    /// True while awaiting the second 32-byte burst of a 64-byte packet.
    expecting_second_half: bool,
    /// Currently open global parameter and draw group state.
    global: ActiveGlobal,
    /// Current User Tile Clip rectangle (set by `ParaType=1`).
    user_clip_rect: TileClipRect,
    /// Active User Tile Clip mode (updated when `PCW.GroupEn == 1`).
    user_clip_mode: UserClipMode,
    /// Persisted Intensity Mode face base color (volume 0, set by `ColType=2`).
    face_base0: [f32; 4],
    /// Persisted Intensity Mode face offset color (volume 0, set by `ColType=2` + `Offset=1`).
    face_offset0: [f32; 4],
    /// Persisted Intensity Mode face base color (volume 1, set by two-volume `ColType=2`).
    face_base1: [f32; 4],
    /// Persisted Intensity Mode face offset color (volume 1).
    face_offset1: [f32; 4],
    /// Last two vertex indices in the active triangle strip (`[prev2, prev1]`).
    strip_prev: [u32; 2],
    /// Number of vertices submitted in the current strip since last `EndOfStrip` or Global.
    strip_count: u32,
    /// Total 32-byte packets processed (diagnostic counter).
    packets_processed: u64,
}

impl Default for TaParser {
    fn default() -> Self {
        Self::new()
    }
}

impl TaParser {
    /// Creates a fresh TA parser in its initial reset state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending_first_half: [0; 32],
            expecting_second_half: false,
            global: ActiveGlobal::default(),
            user_clip_rect: TileClipRect { min_x: 0, min_y: 0, max_x: 63, max_y: 63 },
            user_clip_mode: UserClipMode::Disabled,
            face_base0: [1.0; 4],
            face_offset0: [0.0; 4],
            face_base1: [1.0; 4],
            face_offset1: [0.0; 4],
            strip_prev: [0; 2],
            strip_count: 0,
            packets_processed: 0,
        }
    }

    /// Resets TA parser state and clears `scene` (called on `TA_LIST_INIT` or TA soft reset).
    pub fn list_init(&mut self, scene: &mut PvrScene) {
        scene.clear();
        self.pending_first_half.fill(0);
        self.expecting_second_half = false;
        self.global = ActiveGlobal::default();
        self.user_clip_rect = TileClipRect { min_x: 0, min_y: 0, max_x: 63, max_y: 63 };
        self.user_clip_mode = UserClipMode::Disabled;
        self.face_base0 = [1.0; 4];
        self.face_offset0 = [0.0; 4];
        self.face_base1 = [1.0; 4];
        self.face_offset1 = [0.0; 4];
        self.strip_prev = [0; 2];
        self.strip_count = 0;
    }

    /// Prepares the TA parser to continue appending lists to an existing scene (`TA_LIST_CONT`).
    pub fn list_continue(&mut self) {
        self.pending_first_half.fill(0);
        self.expecting_second_half = false;
        self.global.list_type = None;
        self.global.active_group_idx = None;
        self.global.active_mod_idx = None;
        self.strip_count = 0;
    }

    /// Resolves the active list type for a Global Parameter.
    ///
    /// On PowerVR2 TA hardware, `PCW[26:24]` is only latched on the FIRST Global
    /// Parameter of an open list (when `self.global.list_type` is `None`).
    /// Subsequent Global Parameters inside an already-open list reuse the latched
    /// list type until `EndOfList` (`ParaType=0`) closes it.
    #[inline]
    fn resolve_list_type(&self, pcw: u32) -> Option<ListType> {
        self.global.list_type.or_else(|| ListType::from_bits(pcw >> 24))
    }

    /// Returns the total number of 32-byte TA packets processed since creation.
    #[inline]
    #[must_use]
    pub const fn packets_processed(&self) -> u64 {
        self.packets_processed
    }

    /// Feeds one 32-byte burst written to `TA_FIFO_POLY` (`0x1000_0000`) into the parser,
    /// appending decoded geometry into `scene`.
    pub fn submit_packet(&mut self, packet: &[u8; 32], scene: &mut PvrScene) -> TaPacketEvent {
        self.packets_processed = self.packets_processed.wrapping_add(1);

        if self.expecting_second_half {
            self.expecting_second_half = false;
            let mut full = [0u8; 64];
            full[0..32].copy_from_slice(&self.pending_first_half);
            full[32..64].copy_from_slice(packet);
            return self.process_64(&full, scene);
        }

        let pcw = read_u32(packet, 0);
        let para_type = (pcw >> 29) & 7;

        if self.needs_64_bytes(para_type, pcw) {
            self.pending_first_half = *packet;
            self.expecting_second_half = true;
            return TaPacketEvent::None;
        }

        self.process_32(packet, para_type, pcw, scene)
    }

    /// Determines whether an incoming packet starting with `pcw` requires a second
    /// 32-byte burst (64 bytes total).
    fn needs_64_bytes(&self, para_type: u32, pcw: u32) -> bool {
        match para_type {
            // Polygon Global Parameter (ParaType=4):
            // 64B when non-modifier list AND:
            //   - Volume=0 && ColType=2 (Intensity1) && Offset=1, OR
            //   - Volume=1 (Two-Volume) && ColType=2 (Intensity1)
            4 => {
                let list_type = self.resolve_list_type(pcw);
                if list_type.is_none_or(ListType::is_modifier) {
                    return false;
                }
                let volume = (pcw & (1 << 6)) != 0;
                let col_type = (pcw >> 4) & 3;
                let offset = (pcw & (1 << 2)) != 0;
                col_type == 2 && (volume || offset)
            }
            // Vertex Parameter (ParaType=7): size depends on active Global Parameter.
            7 => self.vertex_is_64_bytes(),
            _ => false,
        }
    }

    /// Returns whether the currently active Global Parameter expects 64-byte Vertex packets.
    fn vertex_is_64_bytes(&self) -> bool {
        let Some(list_type) = self.global.list_type else {
            return false;
        };
        if list_type.is_modifier() || self.global.is_sprite {
            return true;
        }
        if self.global.volume {
            // Two-volume: textured (Types 11..=14) are 64B; non-textured (Types 9..=10) are 32B.
            self.global.texture
        } else {
            // Single-volume: only Textured + Floating Color (Types 5..=6) are 64B.
            self.global.texture && self.global.col_type == 1
        }
    }

    fn process_32(
        &mut self,
        pkt: &[u8; 32],
        para_type: u32,
        pcw: u32,
        scene: &mut PvrScene,
    ) -> TaPacketEvent {
        match para_type {
            // End of List
            0 => {
                let finished = self
                    .global
                    .list_type
                    .or_else(|| ListType::from_bits(pcw >> 24))
                    .unwrap_or(ListType::Opaque);
                scene.list_completed[finished.index()] = true;
                self.global.list_type = None;
                self.global.active_group_idx = None;
                self.global.active_mod_idx = None;
                self.strip_count = 0;
                TaPacketEvent::EndOfList(finished)
            }
            // User Tile Clip
            1 => {
                self.user_clip_rect = TileClipRect {
                    min_x: read_u32(pkt, 16) & 0x3F,
                    min_y: read_u32(pkt, 20) & 0x1F,
                    max_x: read_u32(pkt, 24) & 0x3F,
                    max_y: read_u32(pkt, 28) & 0x1F,
                };
                TaPacketEvent::None
            }
            // Object List Set (manual OPB pointer; no geometry generated)
            2 => TaPacketEvent::None,
            // Polygon / Modifier Volume Global (32-byte variant)
            4 => self.process_poly_global_32(pkt, pcw, scene),
            // Sprite Global (32-byte)
            5 => self.process_sprite_global(pkt, pcw, scene),
            // Vertex Parameter (32-byte variants: Types 0, 1, 2, 3, 4, 7, 8, 9, 10)
            7 => {
                self.process_vertex_32(pkt, pcw, scene);
                TaPacketEvent::None
            }
            _ => TaPacketEvent::IllegalParameter,
        }
    }

    fn process_64(&mut self, pkt: &[u8; 64], scene: &mut PvrScene) -> TaPacketEvent {
        let pcw = read_u32(pkt, 0);
        let para_type = (pcw >> 29) & 7;
        match para_type {
            // Extended 64-byte Polygon Global Parameter (Intensity Mode 1 + Offset / Two-Volume)
            4 => self.process_poly_global_64(pkt, pcw, scene),
            // 64-byte Vertex Parameters (Types 5, 6, 11..=16, Modifier Volume)
            7 => {
                self.process_vertex_64(pkt, pcw, scene);
                TaPacketEvent::None
            }
            _ => TaPacketEvent::IllegalParameter,
        }
    }

    fn apply_group_control(&mut self, pcw: u32) {
        if (pcw & (1 << 23)) != 0 {
            self.user_clip_mode = UserClipMode::from_bits(pcw >> 16);
        }
    }

    fn start_polygon_group(
        &mut self,
        list_type: ListType,
        params: PolygonParams,
        scene: &mut PvrScene,
    ) {
        self.strip_count = 0;
        let group =
            SceneDrawGroup { params, index_start: scene.indices.len() as u32, index_count: 0 };
        let list_vec = match list_type {
            ListType::Opaque => &mut scene.opaque,
            ListType::Translucent => &mut scene.translucent,
            ListType::PunchThrough => &mut scene.punch_through,
            ListType::OpaqueModifier | ListType::TranslucentModifier => return,
        };
        let idx = list_vec.len();
        list_vec.push(group);
        self.global.active_group_idx = Some(idx);
        self.global.active_mod_idx = None;
    }

    fn start_modifier_group(&mut self, list_type: ListType, isp: IspWord, scene: &mut PvrScene) {
        self.strip_count = 0;
        let (tris_len, mods) = match list_type {
            ListType::OpaqueModifier => {
                (scene.opaque_mod_triangles.len() as u32, &mut scene.opaque_modifiers)
            }
            ListType::TranslucentModifier => {
                (scene.trans_mod_triangles.len() as u32, &mut scene.trans_modifiers)
            }
            _ => return,
        };
        let idx = mods.len();
        mods.push(ModifierVolumeDraw {
            mode: isp.volume_instr,
            culling_mode: isp.culling_mode,
            first_tri: tris_len,
            tri_count: 0,
        });
        self.global.active_mod_idx = Some(idx);
        self.global.active_group_idx = None;
    }

    fn process_poly_global_32(
        &mut self,
        pkt: &[u8; 32],
        pcw: u32,
        scene: &mut PvrScene,
    ) -> TaPacketEvent {
        let Some(list_type) = self.resolve_list_type(pcw) else {
            return TaPacketEvent::IllegalParameter;
        };
        self.apply_group_control(pcw);

        let shadow_affected = (pcw & (1 << 7)) != 0;
        let volume = (pcw & (1 << 6)) != 0;
        let col_type = ((pcw >> 4) & 3) as u8;
        let texture = (pcw & (1 << 3)) != 0;
        let offset = (pcw & (1 << 2)) != 0;
        let gouraud = (pcw & (1 << 1)) != 0;
        let uv16 = (pcw & 1) != 0;

        let mut isp = IspWord::from_raw(read_u32(pkt, 4));
        // On PowerVR2 TA hardware, PCW ObjControl bits [3:0] are authoritative
        // and overwrite the corresponding ISP/TSP instruction word flags.
        isp.texture = texture;
        isp.offset = offset;
        isp.gouraud = gouraud;
        isp.uv16 = uv16;

        self.global.list_type = Some(list_type);
        self.global.is_sprite = false;
        self.global.volume = volume;
        self.global.col_type = col_type;
        self.global.texture = texture;
        self.global.offset = offset;
        self.global.uv16 = uv16;

        if list_type.is_modifier() {
            self.start_modifier_group(list_type, isp, scene);
            return TaPacketEvent::None;
        }

        let tsp = TspWord::from_raw(read_u32(pkt, 8));
        let tcw = TcwWord::from_raw(read_u32(pkt, 12));

        let (tsp1, tcw1) = if volume {
            (TspWord::from_raw(read_u32(pkt, 16)), TcwWord::from_raw(read_u32(pkt, 20)))
        } else {
            if col_type == 2 {
                // Intensity Mode 1 (non-offset, single-volume): Face ARGB at +0x10..+0x1C.
                self.face_base0 = read_float_argb(pkt, 16);
                self.face_offset0 = [0.0; 4];
            }
            (tsp, tcw)
        };

        let params = PolygonParams {
            list_type,
            isp,
            tsp,
            tcw,
            two_volume: volume,
            shadow_affected,
            tsp1,
            tcw1,
            user_clip_mode: self.user_clip_mode,
            user_clip_rect: self.user_clip_rect,
            is_sprite: false,
        };
        self.start_polygon_group(list_type, params, scene);
        TaPacketEvent::None
    }

    fn process_poly_global_64(
        &mut self,
        pkt: &[u8; 64],
        pcw: u32,
        scene: &mut PvrScene,
    ) -> TaPacketEvent {
        let Some(list_type) = self.resolve_list_type(pcw) else {
            return TaPacketEvent::IllegalParameter;
        };
        self.apply_group_control(pcw);

        let shadow_affected = (pcw & (1 << 7)) != 0;
        let volume = (pcw & (1 << 6)) != 0;
        let col_type = ((pcw >> 4) & 3) as u8;
        let texture = (pcw & (1 << 3)) != 0;
        let offset = (pcw & (1 << 2)) != 0;
        let gouraud = (pcw & (1 << 1)) != 0;
        let uv16 = (pcw & 1) != 0;

        let mut isp = IspWord::from_raw(read_u32(pkt, 4));
        isp.texture = texture;
        isp.offset = offset;
        isp.gouraud = gouraud;
        isp.uv16 = uv16;

        let tsp = TspWord::from_raw(read_u32(pkt, 8));
        let tcw = TcwWord::from_raw(read_u32(pkt, 12));

        let (tsp1, tcw1) = if volume {
            let tsp1 = TspWord::from_raw(read_u32(pkt, 16));
            let tcw1 = TcwWord::from_raw(read_u32(pkt, 20));
            // Two-Volume Intensity Mode 1: Face0 ARGB at +0x20, Face1 ARGB at +0x30.
            self.face_base0 = read_float_argb(pkt, 32);
            self.face_base1 = read_float_argb(pkt, 48);
            self.face_offset0 = [0.0; 4];
            self.face_offset1 = [0.0; 4];
            (tsp1, tcw1)
        } else {
            // Single-Volume Intensity Mode 1 with Offset: Base at +0x20, Offset at +0x30.
            self.face_base0 = read_float_argb(pkt, 32);
            self.face_offset0 = read_float_argb(pkt, 48);
            (tsp, tcw)
        };

        self.global.list_type = Some(list_type);
        self.global.is_sprite = false;
        self.global.volume = volume;
        self.global.col_type = col_type;
        self.global.texture = texture;
        self.global.offset = offset;
        self.global.uv16 = uv16;

        let params = PolygonParams {
            list_type,
            isp,
            tsp,
            tcw,
            two_volume: volume,
            shadow_affected,
            tsp1,
            tcw1,
            user_clip_mode: self.user_clip_mode,
            user_clip_rect: self.user_clip_rect,
            is_sprite: false,
        };
        self.start_polygon_group(list_type, params, scene);
        TaPacketEvent::None
    }

    fn process_sprite_global(
        &mut self,
        pkt: &[u8; 32],
        pcw: u32,
        scene: &mut PvrScene,
    ) -> TaPacketEvent {
        let Some(list_type) = self.resolve_list_type(pcw) else {
            return TaPacketEvent::IllegalParameter;
        };
        if list_type.is_modifier() {
            return TaPacketEvent::IllegalParameter;
        }
        self.apply_group_control(pcw);

        let shadow_affected = (pcw & (1 << 7)) != 0;
        let texture = (pcw & (1 << 3)) != 0;
        let offset = (pcw & (1 << 2)) != 0;

        let mut isp = IspWord::from_raw(read_u32(pkt, 4));
        isp.texture = texture;
        isp.offset = offset;
        isp.uv16 = texture;
        let tsp = TspWord::from_raw(read_u32(pkt, 8));
        let tcw = TcwWord::from_raw(read_u32(pkt, 12));

        self.global.list_type = Some(list_type);
        self.global.is_sprite = true;
        self.global.volume = false;
        self.global.col_type = 0;
        self.global.texture = texture;
        self.global.offset = offset;
        self.global.uv16 = texture;
        self.global.sprite_base_color = unpack_argb8888_f32(read_u32(pkt, 16));
        self.global.sprite_offset_color = unpack_argb8888_f32(read_u32(pkt, 20));

        let params = PolygonParams {
            list_type,
            isp,
            tsp,
            tcw,
            two_volume: false,
            shadow_affected,
            tsp1: tsp,
            tcw1: tcw,
            user_clip_mode: self.user_clip_mode,
            user_clip_rect: self.user_clip_rect,
            is_sprite: true,
        };
        self.start_polygon_group(list_type, params, scene);
        TaPacketEvent::None
    }

    /// Decodes 32-byte polygon vertices: Types 0, 1, 2, 3, 4, 7, 8, 9, 10.
    fn process_vertex_32(&mut self, pkt: &[u8; 32], pcw: u32, scene: &mut PvrScene) {
        let Some(list_type) = self.global.list_type else {
            return;
        };
        if list_type.is_modifier() || self.global.is_sprite {
            return;
        }

        let x = read_f32_raw(pkt, 4);
        let y = read_f32_raw(pkt, 8);
        let inv_w = read_f32_raw(pkt, 12);

        let mut vert = SceneVertex { x, y, inv_w, ..Default::default() };

        if self.global.volume {
            // Two-volume non-textured: Type 9 (packed) or Type 10 (intensity).
            if self.global.col_type == 0 {
                // Type 9: +0x10 BaseCol0, +0x14 BaseCol1
                vert.base_color = unpack_argb8888_f32(read_u32(pkt, 16));
                vert.base_color1 = unpack_argb8888_f32(read_u32(pkt, 20));
            } else {
                // Type 10: +0x10 BaseInt0, +0x14 BaseInt1
                let i0 = read_f32(pkt, 16);
                let i1 = read_f32(pkt, 20);
                vert.base_color = scale_intensity(self.face_base0, i0);
                vert.base_color1 = scale_intensity(self.face_base1, i1);
            }
        } else if !self.global.texture {
            match self.global.col_type {
                // Type 0: Non-Textured Packed
                0 => {
                    vert.base_color = unpack_argb8888_f32(read_u32(pkt, 24));
                }
                // Type 1: Non-Textured Floating-Point ARGB
                1 => {
                    vert.base_color = read_float_argb(pkt, 16);
                }
                // Type 2: Non-Textured Intensity
                _ => {
                    let bi = read_f32(pkt, 24);
                    vert.base_color = scale_intensity(self.face_base0, bi);
                }
            }
        } else {
            // Textured 32-byte: Types 3, 4 (Packed) or Types 7, 8 (Intensity).
            if self.global.uv16 {
                let (u, v) = decode_uv16(read_u32(pkt, 16));
                vert.u = u;
                vert.v = v;
            } else {
                vert.u = read_f32(pkt, 16);
                vert.v = read_f32(pkt, 20);
            }

            if self.global.col_type == 0 {
                // Types 3 & 4: Packed BaseCol (+0x18), OffCol (+0x1C)
                vert.base_color = unpack_argb8888_f32(read_u32(pkt, 24));
                if self.global.offset {
                    vert.offset_color = unpack_argb8888_f32(read_u32(pkt, 28));
                }
            } else {
                // Types 7 & 8: Intensity BaseInt (+0x18), OffInt (+0x1C)
                let bi = read_f32(pkt, 24);
                vert.base_color = scale_intensity(self.face_base0, bi);
                if self.global.offset {
                    let oi = read_f32(pkt, 28);
                    vert.offset_color = scale_intensity(self.face_offset0, oi);
                }
            }
        }

        let end_of_strip = (pcw & (1 << 28)) != 0;
        self.push_strip_vertex(list_type, vert, end_of_strip, scene);
    }

    /// Decodes 64-byte vertices: Types 5, 6, 11..=16, and Modifier Volume triangles.
    fn process_vertex_64(&mut self, pkt: &[u8; 64], pcw: u32, scene: &mut PvrScene) {
        let Some(list_type) = self.global.list_type else {
            return;
        };

        // Modifier Volume triangle (Lists 1 & 3)
        if list_type.is_modifier() {
            let tri = ModifierTriangle {
                verts: [
                    [read_f32_raw(pkt, 4), read_f32_raw(pkt, 8), read_f32_raw(pkt, 12)],
                    [read_f32_raw(pkt, 16), read_f32_raw(pkt, 20), read_f32_raw(pkt, 24)],
                    [read_f32_raw(pkt, 28), read_f32_raw(pkt, 32), read_f32_raw(pkt, 36)],
                ],
            };
            if !tri
                .verts
                .iter()
                .all(|v| v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[2] > 0.0)
            {
                return;
            }
            let (tris, mods) = match list_type {
                ListType::OpaqueModifier => {
                    (&mut scene.opaque_mod_triangles, &mut scene.opaque_modifiers)
                }
                ListType::TranslucentModifier => {
                    (&mut scene.trans_mod_triangles, &mut scene.trans_modifiers)
                }
                _ => return,
            };
            tris.push(tri);
            if let Some(idx) = self.global.active_mod_idx
                && let Some(draw) = mods.get_mut(idx)
            {
                draw.tri_count += 1;
            }
            return;
        }

        // Sprite Quad: Type 15 (non-textured) & Type 16 (textured)
        if self.global.is_sprite {
            self.process_sprite_vertex(list_type, pkt, scene);
            return;
        }

        let x = read_f32_raw(pkt, 4);
        let y = read_f32_raw(pkt, 8);
        let inv_w = read_f32_raw(pkt, 12);
        let mut vert = SceneVertex { x, y, inv_w, ..Default::default() };

        if !self.global.volume {
            // Types 5 & 6: Single-Volume Textured Floating-Point ARGB.
            if self.global.uv16 {
                let (u, v) = decode_uv16(read_u32(pkt, 16));
                vert.u = u;
                vert.v = v;
            } else {
                vert.u = read_f32(pkt, 16);
                vert.v = read_f32(pkt, 20);
            }
            vert.base_color = read_float_argb(pkt, 32);
            if self.global.offset {
                vert.offset_color = read_float_argb(pkt, 48);
            }
        } else {
            // Types 11..=14: Two-Volume Textured (Packed or Intensity, UV32 or UV16).
            if self.global.uv16 {
                let (u0, v0) = decode_uv16(read_u32(pkt, 16));
                let (u1, v1) = decode_uv16(read_u32(pkt, 32));
                vert.u = u0;
                vert.v = v0;
                vert.u1 = u1;
                vert.v1 = v1;
            } else {
                vert.u = read_f32(pkt, 16);
                vert.v = read_f32(pkt, 20);
                vert.u1 = read_f32(pkt, 32);
                vert.v1 = read_f32(pkt, 36);
            }

            if self.global.col_type == 0 {
                // Types 11 & 12: Packed Base0/Off0 (+0x18/+0x1C), Base1/Off1 (+0x28/+0x2C)
                vert.base_color = unpack_argb8888_f32(read_u32(pkt, 24));
                if self.global.offset {
                    vert.offset_color = unpack_argb8888_f32(read_u32(pkt, 28));
                }
                vert.base_color1 = unpack_argb8888_f32(read_u32(pkt, 40));
                if self.global.offset {
                    vert.offset_color1 = unpack_argb8888_f32(read_u32(pkt, 44));
                }
            } else {
                // Types 13 & 14: Intensity BaseInt0/OffInt0 (+0x18/+0x1C), BaseInt1/OffInt1 (+0x28/+0x2C)
                let bi0 = read_f32(pkt, 24);
                let oi0 = read_f32(pkt, 28);
                let bi1 = read_f32(pkt, 40);
                let oi1 = read_f32(pkt, 44);
                vert.base_color = scale_intensity(self.face_base0, bi0);
                if self.global.offset {
                    vert.offset_color = scale_intensity(self.face_offset0, oi0);
                }
                vert.base_color1 = scale_intensity(self.face_base1, bi1);
                if self.global.offset {
                    vert.offset_color1 = scale_intensity(self.face_offset1, oi1);
                }
            }
        }

        let end_of_strip = (pcw & (1 << 28)) != 0;
        self.push_strip_vertex(list_type, vert, end_of_strip, scene);
    }

    /// Decodes a 64-byte Sprite Vertex (Type 15 non-textured, Type 16 textured)
    /// into 4 vertices `(A, B, C, D)` and 2 coplanar triangles `(A, B, C)` and `(A, C, D)`.
    fn process_sprite_vertex(&mut self, list_type: ListType, pkt: &[u8; 64], scene: &mut PvrScene) {
        let ax = read_f32_raw(pkt, 4);
        let ay = read_f32_raw(pkt, 8);
        let az = read_f32_raw(pkt, 12);
        let bx = read_f32_raw(pkt, 16);
        let by = read_f32_raw(pkt, 20);
        let bz = read_f32_raw(pkt, 24);
        let cx = read_f32_raw(pkt, 28);
        let cy = read_f32_raw(pkt, 32);
        let cz = read_f32_raw(pkt, 36);
        let dx = read_f32_raw(pkt, 40);
        let dy = read_f32_raw(pkt, 44);
        let dz_raw = az + cz - bz;
        let dz = if dz_raw.is_finite() && dz_raw > 0.0 { dz_raw } else { az };

        if !(ax.is_finite()
            && ay.is_finite()
            && az.is_finite()
            && az > 0.0
            && bx.is_finite()
            && by.is_finite()
            && bz.is_finite()
            && bz > 0.0
            && cx.is_finite()
            && cy.is_finite()
            && cz.is_finite()
            && cz > 0.0
            && dx.is_finite()
            && dy.is_finite()
            && dz.is_finite()
            && dz > 0.0)
        {
            return;
        }

        let (au, av, bu, bv, cu, cv, du, dv) = if self.global.texture {
            let (au, av) = decode_uv16(read_u32(pkt, 52));
            let (bu, bv) = decode_uv16(read_u32(pkt, 56));
            let (cu, cv) = decode_uv16(read_u32(pkt, 60));
            (au, av, bu, bv, cu, cv, au + cu - bu, av + cv - bv)
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        };

        let base_color = self.global.sprite_base_color;
        let offset_color =
            if self.global.offset { self.global.sprite_offset_color } else { [0.0; 4] };

        let base_idx = scene.vertices.len() as u32;
        scene.vertices.push(SceneVertex {
            x: ax,
            y: ay,
            inv_w: az,
            u: au,
            v: av,
            base_color,
            offset_color,
            ..Default::default()
        });
        scene.vertices.push(SceneVertex {
            x: bx,
            y: by,
            inv_w: bz,
            u: bu,
            v: bv,
            base_color,
            offset_color,
            ..Default::default()
        });
        scene.vertices.push(SceneVertex {
            x: cx,
            y: cy,
            inv_w: cz,
            u: cu,
            v: cv,
            base_color,
            offset_color,
            ..Default::default()
        });
        scene.vertices.push(SceneVertex {
            x: dx,
            y: dy,
            inv_w: dz,
            u: du,
            v: dv,
            base_color,
            offset_color,
            ..Default::default()
        });

        scene.indices.extend_from_slice(&[
            base_idx,
            base_idx + 1,
            base_idx + 2,
            base_idx,
            base_idx + 2,
            base_idx + 3,
        ]);

        self.add_indices_to_active_group(list_type, 6, scene);
    }

    fn push_strip_vertex(
        &mut self,
        list_type: ListType,
        vert: SceneVertex,
        end_of_strip: bool,
        scene: &mut PvrScene,
    ) {
        let v_idx = scene.vertices.len() as u32;
        scene.vertices.push(vert);

        if self.strip_count >= 2 {
            // Reject triangles containing non-finite (+/-inf, NaN) or behind-camera
            // (inv_w <= 0) vertices, matching PowerVR2 TA/FPU hardware culling while
            // still advancing strip parity across the rest of the strip.
            let v0 = &scene.vertices[self.strip_prev[0] as usize];
            let v1 = &scene.vertices[self.strip_prev[1] as usize];
            if vertex_pos_valid(v0) && vertex_pos_valid(v1) && vertex_pos_valid(&vert) {
                // Keep provoking vertex (`v_idx`) last while alternating winding parity
                // so both flat shading and face culling match PowerVR2 strip behavior.
                let odd = (self.strip_count & 1) != 0;
                if odd {
                    scene.indices.extend_from_slice(&[
                        self.strip_prev[1],
                        self.strip_prev[0],
                        v_idx,
                    ]);
                } else {
                    scene.indices.extend_from_slice(&[
                        self.strip_prev[0],
                        self.strip_prev[1],
                        v_idx,
                    ]);
                }
                self.add_indices_to_active_group(list_type, 3, scene);
            }
        }

        if end_of_strip {
            self.strip_count = 0;
        } else {
            self.strip_prev = [self.strip_prev[1], v_idx];
            self.strip_count = self.strip_count.saturating_add(1);
        }
    }

    fn add_indices_to_active_group(&self, list_type: ListType, added: u32, scene: &mut PvrScene) {
        let Some(idx) = self.global.active_group_idx else {
            return;
        };
        let list_vec = match list_type {
            ListType::Opaque => &mut scene.opaque,
            ListType::Translucent => &mut scene.translucent,
            ListType::PunchThrough => &mut scene.punch_through,
            ListType::OpaqueModifier | ListType::TranslucentModifier => return,
        };
        if let Some(group) = list_vec.get_mut(idx) {
            group.index_count += added;
        }
    }
}

/// Decodes a packed 16-bit floating-point UV pair (`[31:16] = U`, `[15:0] = V`),
/// where each half is the upper 16 bits of an IEEE-754 `f32`.
#[inline]
#[must_use]
pub fn decode_uv16(word: u32) -> (f32, f32) {
    let u = f32::from_bits(word & 0xFFFF_0000);
    let v = f32::from_bits((word & 0x0000_FFFF) << 16);
    (if u.is_finite() { u } else { 0.0 }, if v.is_finite() { v } else { 0.0 })
}

/// Encodes `(u, v)` as a packed PowerVR2 16-bit floating-point UV word.
#[inline]
#[must_use]
pub fn encode_uv16(u: f32, v: f32) -> u32 {
    (u.to_bits() & 0xFFFF_0000) | (v.to_bits() >> 16)
}

#[inline]
fn read_u32(slice: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
}

#[inline]
fn vertex_pos_valid(v: &SceneVertex) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.inv_w.is_finite() && v.inv_w > 0.0
}

#[inline]
fn read_f32_raw(slice: &[u8], off: usize) -> f32 {
    f32::from_bits(read_u32(slice, off))
}

#[inline]
fn read_f32(slice: &[u8], off: usize) -> f32 {
    let v = f32::from_bits(read_u32(slice, off));
    if v.is_finite() { v } else { 0.0 }
}

/// Reads four IEEE-754 floats in PowerVR2 `(A, R, G, B)` order and returns `[r, g, b, a]`.
#[inline]
fn read_float_argb(slice: &[u8], off: usize) -> [f32; 4] {
    let a = read_f32(slice, off).clamp(0.0, 1.0);
    let r = read_f32(slice, off + 4).clamp(0.0, 1.0);
    let g = read_f32(slice, off + 8).clamp(0.0, 1.0);
    let b = read_f32(slice, off + 12).clamp(0.0, 1.0);
    [r, g, b, a]
}

#[inline]
fn scale_intensity(face: [f32; 4], intensity: f32) -> [f32; 4] {
    let k = intensity.clamp(0.0, 1.0);
    [
        (face[0] * k).clamp(0.0, 1.0),
        (face[1] * k).clamp(0.0, 1.0),
        (face[2] * k).clamp(0.0, 1.0),
        face[3].clamp(0.0, 1.0),
    ]
}

impl TaParser {
    /// Resets the active global parameter and triangle-strip cursor (used when
    /// loading legacy pre-v4 `PVR2` savestates that omitted these fields).
    pub fn reset_global_and_strip(&mut self) {
        self.global = ActiveGlobal::default();
        self.strip_prev = [0; 2];
        self.strip_count = 0;
    }

    /// Serializes or restores the active global parameter state and triangle-strip
    /// accumulator (`PVR2` v4+).
    pub fn state_global_and_strip(&mut self, io: &mut StateIo) {
        let mut list_u8 = self.global.list_type.map_or(0xFF, |l| l as u8);
        list_u8.state(io);
        if io.loading() {
            self.global.list_type =
                if list_u8 == 0xFF { None } else { ListType::from_bits(u32::from(list_u8)) };
        }
        self.global.is_sprite.state(io);
        self.global.volume.state(io);
        self.global.col_type.state(io);
        self.global.texture.state(io);
        self.global.offset.state(io);
        self.global.uv16.state(io);
        for c in &mut self.global.sprite_base_color {
            let mut bits = c.to_bits();
            bits.state(io);
            if io.loading() {
                *c = f32::from_bits(bits);
            }
        }
        for c in &mut self.global.sprite_offset_color {
            let mut bits = c.to_bits();
            bits.state(io);
            if io.loading() {
                *c = f32::from_bits(bits);
            }
        }
        let mut has_group = self.global.active_group_idx.is_some();
        let mut group_idx = self.global.active_group_idx.unwrap_or(0) as u32;
        has_group.state(io);
        group_idx.state(io);
        if io.loading() {
            self.global.active_group_idx = if has_group { Some(group_idx as usize) } else { None };
        }
        let mut has_mod = self.global.active_mod_idx.is_some();
        let mut mod_idx = self.global.active_mod_idx.unwrap_or(0) as u32;
        has_mod.state(io);
        mod_idx.state(io);
        if io.loading() {
            self.global.active_mod_idx = if has_mod { Some(mod_idx as usize) } else { None };
        }
        self.strip_prev.state(io);
        self.strip_count.state(io);
    }
}

impl Stateful for TaParser {
    fn state(&mut self, io: &mut StateIo) {
        self.pending_first_half.state(io);
        self.expecting_second_half.state(io);
        self.user_clip_rect.min_x.state(io);
        self.user_clip_rect.min_y.state(io);
        self.user_clip_rect.max_x.state(io);
        self.user_clip_rect.max_y.state(io);
        let mut clip_mode = self.user_clip_mode as u8;
        clip_mode.state(io);
        self.user_clip_mode = UserClipMode::from_bits(u32::from(clip_mode));
        for c in &mut self.face_base0 {
            c.state(io);
        }
        for c in &mut self.face_offset0 {
            c.state(io);
        }
        for c in &mut self.face_base1 {
            c.state(io);
        }
        for c in &mut self.face_offset1 {
            c.state(io);
        }
        self.packets_processed.state(io);
    }
}
