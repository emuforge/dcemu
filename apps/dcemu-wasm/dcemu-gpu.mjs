// Sega Dreamcast PowerVR2 CLX2 hardware GPU renderer plugin for emuforge WASM (`PVR2` packet format, MPL-2.0).
// Implements both WebGPU (primary, WGSL with per-pixel linked-list OIT, hardware stencil modifier volumes,
// 128-entry exponential fog table, user tile clip, two-volume shading, cheap shadow, and FXAA) and
// WebGL2 (fallback, GLSL ES 3.00 with hardware stencil modifier volumes, fog table UBO, and PVR2 blending).

export const PVR2_HEADER_BYTES = 160;
export const PVR2_FOG_TABLE_BYTES = 512;
export const PVR2_VERTEX_BYTES = 96;
export const PVR2_DRAW_OP_BYTES = 36;
export const PVR2_MOD_OP_BYTES = 12;

export const PVR2_FLAG_HAS_3D = 1 << 0;
export const PVR2_FLAG_RESET_TEX_CACHE = 1 << 1;
export const PVR2_FLAG_FXAA = 1 << 2;
export const PVR2_FLAG_HAS_BG_QUAD = 1 << 3;
export const PVR2_FLAG_HAS_MODVOLS = 1 << 4;
export const PVR2_FLAG_PER_PIXEL_OIT = 1 << 5;
export const PVR2_FLAG_HAS_2D_FRAME = 1 << 6;
export const PVR2_FLAG_AUTOSORT = 1 << 7;
export const PVR2_FLAG_SIMPLE_SHADOW = 1 << 8;
export const PVR2_FLAG_HAS_VMU_OVERLAY = 1 << 9;

const PASS_BG_QUAD = 0;
const PASS_OPAQUE = 1;
const PASS_PUNCH_THROUGH = 2;
const PASS_TRANSLUCENT = 3;
const PASS_OPAQUE_TWO_VOL = 4;

const MAX_TEX_SLOTS = 1024;
const UNIFORM_STRIDE = 256;

/**
 * Parses a `"PVR2"` binary frame packet into zero-copy views over the underlying ArrayBuffer.
 */
export function parsePvr2Packet(bytes) {
  const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  if (src.byteLength < PVR2_HEADER_BYTES + PVR2_FOG_TABLE_BYTES) {
    throw new Error(`PVR2 packet too short (${src.byteLength} bytes)`);
  }
  const view = new DataView(src.buffer, src.byteOffset, src.byteLength);
  const magic = String.fromCharCode(
    view.getUint8(0),
    view.getUint8(1),
    view.getUint8(2),
    view.getUint8(3),
  );
  if (magic !== "PVR2") {
    throw new Error(`unexpected packet magic "${magic}" (expected "PVR2")`);
  }

  const version = view.getUint32(4, true);
  const flags = view.getUint32(8, true);
  const baseW = Math.max(1, view.getUint32(12, true));
  const baseH = Math.max(1, view.getUint32(16, true));
  const scaledW = Math.max(1, view.getUint32(20, true));
  const scaledH = Math.max(1, view.getUint32(24, true));
  const scale = Math.max(1, Math.min(8, view.getUint32(28, true)));

  const clearColor = [
    view.getFloat32(32, true),
    view.getFloat32(36, true),
    view.getFloat32(40, true),
    view.getFloat32(44, true),
  ];
  const fogDensity = view.getFloat32(48, true);
  const ptAlphaRef = view.getFloat32(52, true);
  const shadowScale = view.getFloat32(56, true);
  const anisotropy = Math.max(1, Math.min(16, view.getUint32(60, true)));
  const fogColRam = [
    view.getFloat32(64, true),
    view.getFloat32(68, true),
    view.getFloat32(72, true),
  ];
  const bgDepthNdc = view.getFloat32(76, true);
  const fogColVert = [
    view.getFloat32(80, true),
    view.getFloat32(84, true),
    view.getFloat32(88, true),
  ];
  const effScaleX = view.getFloat32(92, true) || scale;
  const fogClampMin = [
    view.getFloat32(96, true),
    view.getFloat32(100, true),
    view.getFloat32(104, true),
    view.getFloat32(108, true),
  ];
  const fogClampMax = [
    view.getFloat32(112, true),
    view.getFloat32(116, true),
    view.getFloat32(120, true),
    view.getFloat32(124, true),
  ];

  const texUploadCount = view.getUint32(128, true);
  const vertCount = view.getUint32(132, true);
  const indexCount = view.getUint32(136, true);
  const modVertCount = view.getUint32(140, true);
  const drawOpCount = view.getUint32(144, true);
  const modOpCount = view.getUint32(148, true);
  const word38 = view.getUint32(152, true);
  const word39 = view.getUint32(156, true);

  let off = PVR2_HEADER_BYTES;
  const fogTable = src.subarray(off, off + PVR2_FOG_TABLE_BYTES);
  off += PVR2_FOG_TABLE_BYTES;

  const has2d = (flags & PVR2_FLAG_HAS_2D_FRAME) !== 0;
  const has3d = (flags & PVR2_FLAG_HAS_3D) !== 0;

  let fb2dW = 0;
  let fb2dH = 0;
  let fb2dRgba = null;
  let scissorX = 0;
  let scissorY = 0;
  let scissorW = scaledW;
  let scissorH = scaledH;

  const texUploads = [];
  let verts = null;
  let indices = null;
  let modVerts = null;
  let drawOps = null;
  let modOps = null;

  if (has2d) {
    fb2dW = Math.max(1, word38);
    fb2dH = Math.max(1, word39);
    const bytes2d = fb2dW * fb2dH * 4;
    fb2dRgba = src.subarray(off, off + bytes2d);
    off += bytes2d;
  } else if (has3d) {
    scissorX = word38 & 0xffff;
    scissorY = word38 >>> 16;
    scissorW = Math.max(1, word39 & 0xffff);
    scissorH = Math.max(1, word39 >>> 16);

    for (let i = 0; i < texUploadCount; i++) {
      const slot = view.getUint32(off, true);
      const w = view.getUint32(off + 4, true);
      const h = view.getUint32(off + 8, true);
      const byteLen = view.getUint32(off + 12, true);
      off += 16;
      const rgba = src.subarray(off, off + byteLen);
      off += byteLen;
      texUploads.push({ slot, width: w, height: h, rgba });
    }

    const vertsBytes = vertCount * PVR2_VERTEX_BYTES;
    verts = src.subarray(off, off + vertsBytes);
    off += vertsBytes;

    const indicesBytes = indexCount * 4;
    indices = src.subarray(off, off + indicesBytes);
    off += indicesBytes;

    const modVertsBytes = modVertCount * 12;
    modVerts = src.subarray(off, off + modVertsBytes);
    off += modVertsBytes;

    const drawOpsBytes = drawOpCount * PVR2_DRAW_OP_BYTES;
    drawOps = new Uint32Array(src.buffer, src.byteOffset + off, drawOpCount * 9);
    off += drawOpsBytes;

    const modOpsBytes = modOpCount * PVR2_MOD_OP_BYTES;
    modOps = new Uint32Array(src.buffer, src.byteOffset + off, modOpCount * 3);
    off += modOpsBytes;
  }

  let vmuMode = 0;
  const vmuLcds = [];
  if ((flags & PVR2_FLAG_HAS_VMU_OVERLAY) !== 0 && off + 4 <= src.byteLength) {
    const vmuMeta = view.getUint32(off, true);
    off += 4;
    vmuMode = vmuMeta & 7;
    const vmuCount = Math.min(4, (vmuMeta >>> 8) & 7);
    for (let i = 0; i < vmuCount && off + 192 <= src.byteLength; i++) {
      vmuLcds.push(src.subarray(off, off + 192));
      off += 192;
    }
  }

  return {
    magic,
    version,
    flags,
    has3d,
    has2d,
    resetTexCache: (flags & PVR2_FLAG_RESET_TEX_CACHE) !== 0,
    fxaa: (flags & PVR2_FLAG_FXAA) !== 0,
    hasBgQuad: (flags & PVR2_FLAG_HAS_BG_QUAD) !== 0,
    hasModvols: (flags & PVR2_FLAG_HAS_MODVOLS) !== 0,
    perPixelOit: (flags & PVR2_FLAG_PER_PIXEL_OIT) !== 0,
    autosort: (flags & PVR2_FLAG_AUTOSORT) !== 0,
    simpleShadow: (flags & PVR2_FLAG_SIMPLE_SHADOW) !== 0,
    baseW,
    baseH,
    scaledW,
    scaledH,
    scale,
    effScaleX,
    clearColor,
    fogDensity,
    ptAlphaRef,
    shadowScale,
    anisotropy,
    fogColRam,
    bgDepthNdc,
    fogColVert,
    fogClampMin,
    fogClampMax,
    scissorX,
    scissorY,
    scissorW,
    scissorH,
    fogTable,
    fb2dW,
    fb2dH,
    fb2dRgba,
    texUploads,
    vertCount,
    verts,
    indexCount,
    indices,
    modVertCount,
    modVerts,
    drawOpCount,
    drawOps,
    modOpCount,
    modOps,
    vmuMode,
    vmuLcds,
  };
}

const VMU_LCD_W = 48;
const VMU_LCD_H = 32;
const VMU_TILE_W = 52; // 48 + 2px bezel on each side
const VMU_TILE_H = 36; // 32 + 2px bezel on each side

function buildVmuOverlayStrip(vmuLcds) {
  const count = Math.min(4, vmuLcds.length);
  const stripW = VMU_TILE_W * count;
  const stripH = VMU_TILE_H;
  const rgba = new Uint8Array(stripW * stripH * 4);
  // Classic Dreamcast olive-green reflective LCD palette matching dc-vmu-overlay.
  const bgR = 0x9e, bgG = 0xb8, bgB = 0x9a;
  const fgR = 0x1b, fgG = 0x26, fgB = 0x38;
  const bzR = 0x3a, bzG = 0x46, bzB = 0x52;
  const alpha = 0xe0;

  for (let slot = 0; slot < count; slot++) {
    const lcd = vmuLcds[slot];
    const xBase = slot * VMU_TILE_W;
    for (let ty = 0; ty < VMU_TILE_H; ty++) {
      const isYBorder = ty < 2 || ty >= VMU_TILE_H - 2;
      const py = (VMU_LCD_H - 1) - (ty - 2);
      for (let tx = 0; tx < VMU_TILE_W; tx++) {
        const isBorder = isYBorder || tx < 2 || tx >= VMU_TILE_W - 2;
        let r = bzR, g = bzG, b = bzB;
        if (!isBorder) {
          // Real Dreamcast controllers mount the VMU upside-down, so games write
          // the 48x32 LCD bitmap rotated 180 degrees.
          const px = (VMU_LCD_W - 1) - (tx - 2);
          const bitIdx = py * VMU_LCD_W + px;
          const on = ((lcd[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1) !== 0;
          if (on) {
            r = fgR; g = fgG; b = fgB;
          } else {
            r = bgR; g = bgG; b = bgB;
          }
        }
        const off = (ty * stripW + xBase + tx) * 4;
        rgba[off] = r;
        rgba[off + 1] = g;
        rgba[off + 2] = b;
        rgba[off + 3] = alpha;
      }
    }
  }
  return { width: stripW, height: stripH, count, rgba };
}

function computeVmuRects(outW, outH, mode, count) {
  if (mode < 1 || mode > 4 || count <= 0) return [];
  const scale = Math.max(1, Math.min(4, Math.floor(outH / 240)));
  const boxW = VMU_TILE_W * scale;
  const boxH = VMU_TILE_H * scale;
  const margin = 8 * scale;
  const gap = 6 * scale;
  if (outW < boxW + margin || outH < boxH + margin) return [];
  const rects = [];
  for (let i = 0; i < count; i++) {
    let bx = margin;
    let by = margin;
    if (mode === 1) {
      bx = margin + i * (boxW + gap);
      by = margin;
    } else if (mode === 2) {
      bx = Math.max(0, outW - margin - boxW - i * (boxW + gap));
      by = margin;
    } else if (mode === 3) {
      bx = margin + i * (boxW + gap);
      by = Math.max(0, outH - margin - boxH);
    } else {
      bx = Math.max(0, outW - margin - boxW - i * (boxW + gap));
      by = Math.max(0, outH - margin - boxH);
    }
    if (bx + boxW > outW || by + boxH > outH) continue;
    rects.push({
      x0: (bx / outW) * 2.0 - 1.0,
      y0: 1.0 - (by / outH) * 2.0,
      x1: ((bx + boxW) / outW) * 2.0 - 1.0,
      y1: 1.0 - ((by + boxH) / outH) * 2.0,
      u0: i / count,
      u1: (i + 1) / count,
    });
  }
  return rects;
}

function nextPow2(n) {
  let v = Math.max(256, n | 0);
  v--;
  v |= v >> 1;
  v |= v >> 2;
  v |= v >> 4;
  v |= v >> 8;
  v |= v >> 16;
  return v + 1;
}

// ---------------------------------------------------------------------------
// WebGPU WGSL Shaders for PowerVR2 CLX2
// ---------------------------------------------------------------------------

const WGSL_COMMON_TYPES = /* wgsl */ `
struct DrawParams {
  vp_fog: vec4<f32>,    // (fb_w, fb_h, fog_density, pt_alpha_ref)
  fog_ram: vec4<f32>,   // (r, g, b, shadow_scale)
  fog_vert: vec4<f32>,  // (r, g, b, eff_scale_x)
  clamp_min: vec4<f32>, // (r, g, b, a)
  clamp_max: vec4<f32>, // (r, g, b, a)
  flags: vec4<u32>,     // x = bitflags, y = user_clip, z = oit_meta, w = oit_max_nodes
};

struct FogTable {
  entries: array<vec4<u32>, 32>,
};

@group(0) @binding(0) var u_tex: texture_2d<f32>;
@group(0) @binding(1) var u_samp: sampler;
@group(0) @binding(2) var<uniform> u_fog: FogTable;
@group(1) @binding(0) var<uniform> pc: DrawParams;

fn read_fog_entry(idx: u32) -> u32 {
  let v = u_fog.entries[idx >> 2u];
  let lane = idx & 3u;
  if (lane == 0u) { return v.x; }
  if (lane == 1u) { return v.y; }
  if (lane == 2u) { return v.z; }
  return v.w;
}

fn eval_fog_table(inv_w: f32, density: f32) -> f32 {
  let scaled = inv_w * density;
  if (!(scaled > 1.0)) {
    let e = read_fog_entry(0u);
    return f32((e >> 8u) & 0xFFu) / 255.0;
  }
  if (scaled >= 256.0) {
    let e = read_fog_entry(127u);
    return f32(e & 0xFFu) / 255.0;
  }
  let bits = bitcast<u32>(scaled);
  let exp_v = min(((bits >> 23u) & 0xFFu) - 127u, 7u);
  let mant_hi = (bits >> 19u) & 0xFu;
  let frac = f32((bits >> 11u) & 0xFFu) / 256.0;
  let idx = min((exp_v << 4u) | mant_hi, 127u);
  let e = read_fog_entry(idx);
  let upper = f32((e >> 8u) & 0xFFu);
  let lower = f32(e & 0xFFu);
  return mix(upper, lower, frac) / 255.0;
}

fn wrap_uv_axis(c: f32, clamp_mode: bool, flip_mode: bool) -> f32 {
  if (clamp_mode) {
    return clamp(c, 0.0, 1.0);
  }
  if (flip_mode) {
    let fl = floor(c);
    let period = i32(fl);
    let frac = c - fl;
    return select(frac, 1.0 - frac, (period & 1) != 0);
  }
  return fract(c);
}
`;

const WGSL_PVR_SHADER = /* wgsl */ `
${WGSL_COMMON_TYPES}

struct VertIn {
  @location(0) a_pos_z: vec4<f32>,
  @location(1) a_uv: vec4<f32>,
  @location(2) a_base0: vec4<f32>,
  @location(3) a_off0: vec4<f32>,
  @location(4) a_base1: vec4<f32>,
  @location(5) a_off1: vec4<f32>,
};

struct VertOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) v_uv: vec2<f32>,
  @location(1) v_base: vec4<f32>,
  @location(2) v_off: vec4<f32>,
  @location(3) @interpolate(linear) v_inv_w: f32,
  @location(4) @interpolate(flat) v_base_flat: vec4<f32>,
  @location(5) @interpolate(flat) v_off_flat: vec4<f32>,
};

@vertex
fn vs_main(vin: VertIn) -> VertOut {
  var out: VertOut;
  let use_vol1 = (pc.flags.x & (1u << 19u)) != 0u;
  out.v_uv = select(vin.a_uv.xy, vin.a_uv.zw, use_vol1);
  let base_c = select(vin.a_base0, vin.a_base1, use_vol1);
  let off_c = select(vin.a_off0, vin.a_off1, use_vol1);
  out.v_base = base_c;
  out.v_off = off_c;
  out.v_base_flat = base_c;
  out.v_off_flat = off_c;

  let inv_w = max(vin.a_pos_z.z, 1e-7);
  out.v_inv_w = inv_w;

  let ndc_x = (vin.a_pos_z.x / pc.vp_fog.x) * 2.0 - 1.0;
  let ndc_y = 1.0 - (vin.a_pos_z.y / pc.vp_fog.y) * 2.0;
  let ndc_z = vin.a_pos_z.w;
  let w_clip = 1.0 / inv_w;
  out.pos = vec4<f32>(ndc_x * w_clip, ndc_y * w_clip, ndc_z * w_clip, w_clip);
  return out;
}

@fragment
fn fs_main(fin: VertOut) -> @location(0) vec4<f32> {
  let f = pc.flags.x;
  let clip_mode = (f >> 17u) & 3u;
  if (clip_mode >= 2u) {
    let tile = vec2<u32>(floor(fin.pos.xy / (32.0 * pc.fog_vert.w)));
    let min_x = pc.flags.y & 0xFFu;
    let min_y = (pc.flags.y >> 8u) & 0xFFu;
    let max_x = (pc.flags.y >> 16u) & 0xFFu;
    let max_y = (pc.flags.y >> 24u) & 0xFFu;
    let inside = (tile.x >= min_x && tile.x <= max_x && tile.y >= min_y && tile.y <= max_y);
    if ((clip_mode == 2u && !inside) || (clip_mode == 3u && inside)) {
      discard;
    }
  }

  let flat_shade = (f & (1u << 12u)) != 0u;
  var base = select(fin.v_base, fin.v_base_flat, flat_shade);
  let off_c = select(fin.v_off, fin.v_off_flat, flat_shade);

  if ((f & (1u << 2u)) == 0u) {
    base.a = 1.0;
  }

  let uv = vec2<f32>(
    wrap_uv_axis(fin.v_uv.x, (f & (1u << 8u)) != 0u, (f & (1u << 6u)) != 0u),
    wrap_uv_axis(fin.v_uv.y, (f & (1u << 9u)) != 0u, (f & (1u << 7u)) != 0u),
  );
  var t = textureSample(u_tex, u_samp, uv);

  var col: vec4<f32>;
  if ((f & 1u) != 0u) {
    if ((f & (1u << 3u)) != 0u) {
      t.a = 1.0;
    }
    let shad = (f >> 13u) & 3u;
    if (shad == 0u) {
      col = t;
    } else if (shad == 1u) {
      col = vec4<f32>(t.rgb * base.rgb, t.a);
    } else if (shad == 2u) {
      col = vec4<f32>(mix(base.rgb, t.rgb, t.a), base.a);
    } else {
      col = t * base;
    }
    if ((f & (1u << 1u)) != 0u) {
      col = vec4<f32>(clamp(col.rgb + off_c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), col.a);
    }
  } else {
    col = base;
  }

  if ((f & (1u << 4u)) != 0u) {
    col = clamp(col, pc.clamp_min, pc.clamp_max);
  }

  let fog_mode = (f >> 15u) & 3u;
  if (fog_mode == 0u) {
    let fog = clamp(eval_fog_table(fin.v_inv_w, pc.vp_fog.z), 0.0, 1.0);
    col = vec4<f32>(mix(col.rgb, pc.fog_ram.rgb, fog), col.a);
  } else if (fog_mode == 1u) {
    let fog = clamp(off_c.a, 0.0, 1.0);
    col = vec4<f32>(mix(col.rgb, pc.fog_vert.rgb, fog), col.a);
  } else if (fog_mode == 3u) {
    let fog = clamp(eval_fog_table(fin.v_inv_w, pc.vp_fog.z), 0.0, 1.0);
    col = vec4<f32>(pc.fog_ram.rgb, fog);
  }

  if ((f & (1u << 5u)) != 0u) {
    let alpha_u8 = u32(clamp(col.a, 0.0, 1.0) * 255.0 + 0.5);
    let ref_u8 = u32(clamp(pc.vp_fog.w, 0.0, 1.0) * 255.0 + 0.5);
    if (alpha_u8 < ref_u8) {
      discard;
    }
  }

  return clamp(col, vec4<f32>(0.0), vec4<f32>(1.0));
}
`;

const WGSL_OIT_CAPTURE = /* wgsl */ `
${WGSL_COMMON_TYPES}

struct OitCounter {
  count: atomic<u32>,
};
@group(2) @binding(0) var<storage, read_write> oit_ctr: OitCounter;
@group(2) @binding(1) var<storage, read_write> oit_heads: array<atomic<u32>>;
@group(2) @binding(2) var<storage, read_write> oit_nodes: array<vec4<u32>>;
@group(2) @binding(3) var u_depth: texture_depth_2d;

struct VertIn {
  @location(0) a_pos_z: vec4<f32>,
  @location(1) a_uv: vec4<f32>,
  @location(2) a_base0: vec4<f32>,
  @location(3) a_off0: vec4<f32>,
  @location(4) a_base1: vec4<f32>,
  @location(5) a_off1: vec4<f32>,
};

struct VertOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) v_uv: vec2<f32>,
  @location(1) v_base: vec4<f32>,
  @location(2) v_off: vec4<f32>,
  @location(3) @interpolate(linear) v_inv_w: f32,
  @location(4) @interpolate(flat) v_base_flat: vec4<f32>,
  @location(5) @interpolate(flat) v_off_flat: vec4<f32>,
};

@vertex
fn vs_main(vin: VertIn) -> VertOut {
  var out: VertOut;
  let use_vol1 = (pc.flags.x & (1u << 19u)) != 0u;
  out.v_uv = select(vin.a_uv.xy, vin.a_uv.zw, use_vol1);
  let base_c = select(vin.a_base0, vin.a_base1, use_vol1);
  let off_c = select(vin.a_off0, vin.a_off1, use_vol1);
  out.v_base = base_c;
  out.v_off = off_c;
  out.v_base_flat = base_c;
  out.v_off_flat = off_c;

  let inv_w = max(vin.a_pos_z.z, 1e-7);
  out.v_inv_w = inv_w;

  let ndc_x = (vin.a_pos_z.x / pc.vp_fog.x) * 2.0 - 1.0;
  let ndc_y = 1.0 - (vin.a_pos_z.y / pc.vp_fog.y) * 2.0;
  let ndc_z = vin.a_pos_z.w;
  let w_clip = 1.0 / inv_w;
  out.pos = vec4<f32>(ndc_x * w_clip, ndc_y * w_clip, ndc_z * w_clip, w_clip);
  return out;
}

@fragment
fn fs_main(fin: VertOut) -> @location(0) vec4<f32> {
  let f = pc.flags.x;
  let uv = vec2<f32>(
    wrap_uv_axis(fin.v_uv.x, (f & (1u << 8u)) != 0u, (f & (1u << 6u)) != 0u),
    wrap_uv_axis(fin.v_uv.y, (f & (1u << 9u)) != 0u, (f & (1u << 7u)) != 0u),
  );
  var t = textureSample(u_tex, u_samp, uv);

  // Explicit early-Z test against the completed opaque/punch-through depth buffer.
  // WGSL lacks early_fragment_tests, so testing here guarantees occluded translucent
  // fragments never emit OIT nodes via atomicAdd/atomicExchange.
  // When a device falls back to depth24plus-stencil8 (bit 20 set), allow a 1-ULP
  // 24-bit UNORM tolerance so coplanar translucent menu/UI quads are never rejected.
  let opaque_z = textureLoad(u_depth, vec2<i32>(fin.pos.xy), 0);
  let depth_eps = select(0.0, 1.0 / 16777215.0, (f & (1u << 20u)) != 0u);
  if (fin.pos.z + depth_eps < opaque_z) {
    return vec4<f32>(0.0);
  }

  let clip_mode = (f >> 17u) & 3u;
  if (clip_mode >= 2u) {
    let tile = vec2<u32>(floor(fin.pos.xy / (32.0 * pc.fog_vert.w)));
    let min_x = pc.flags.y & 0xFFu;
    let min_y = (pc.flags.y >> 8u) & 0xFFu;
    let max_x = (pc.flags.y >> 16u) & 0xFFu;
    let max_y = (pc.flags.y >> 24u) & 0xFFu;
    let inside = (tile.x >= min_x && tile.x <= max_x && tile.y >= min_y && tile.y <= max_y);
    if ((clip_mode == 2u && !inside) || (clip_mode == 3u && inside)) {
      return vec4<f32>(0.0);
    }
  }

  let flat_shade = (f & (1u << 12u)) != 0u;
  var base = select(fin.v_base, fin.v_base_flat, flat_shade);
  let off_c = select(fin.v_off, fin.v_off_flat, flat_shade);
  if ((f & (1u << 2u)) == 0u) {
    base.a = 1.0;
  }

  var col: vec4<f32>;
  if ((f & 1u) != 0u) {
    if ((f & (1u << 3u)) != 0u) {
      t.a = 1.0;
    }
    let shad = (f >> 13u) & 3u;
    if (shad == 0u) {
      col = t;
    } else if (shad == 1u) {
      col = vec4<f32>(t.rgb * base.rgb, t.a);
    } else if (shad == 2u) {
      col = vec4<f32>(mix(base.rgb, t.rgb, t.a), base.a);
    } else {
      col = t * base;
    }
    if ((f & (1u << 1u)) != 0u) {
      col = vec4<f32>(clamp(col.rgb + off_c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), col.a);
    }
  } else {
    col = base;
  }

  if ((f & (1u << 4u)) != 0u) {
    col = clamp(col, pc.clamp_min, pc.clamp_max);
  }

  let fog_mode = (f >> 15u) & 3u;
  if (fog_mode == 0u) {
    let fog = clamp(eval_fog_table(fin.v_inv_w, pc.vp_fog.z), 0.0, 1.0);
    col = vec4<f32>(mix(col.rgb, pc.fog_ram.rgb, fog), col.a);
  } else if (fog_mode == 1u) {
    let fog = clamp(off_c.a, 0.0, 1.0);
    col = vec4<f32>(mix(col.rgb, pc.fog_vert.rgb, fog), col.a);
  } else if (fog_mode == 3u) {
    let fog = clamp(eval_fog_table(fin.v_inv_w, pc.vp_fog.z), 0.0, 1.0);
    col = vec4<f32>(pc.fog_ram.rgb, fog);
  }

  col = clamp(col, vec4<f32>(0.0), vec4<f32>(1.0));
  // Exact no-op blend culling: when blending to the primary buffer with SrcAlpha and
  // InvSrcAlpha or One, an alpha == 0 fragment leaves the pixel identical; skipping
  // atomicAdd saves 70-85% of OIT nodes on fonts, HUDs, timers, and foliage at 4x..8x.
  let oit_meta = pc.flags.z;
  let src_f = oit_meta & 7u;
  let dst_f = (oit_meta >> 3u) & 7u;
  let uses_sec = (oit_meta & 0xC0u) != 0u;
  if (!uses_sec && col.a == 0.0 && src_f == 4u && (dst_f == 5u || dst_f == 1u)) {
    return vec4<f32>(0.0);
  }
  let node_idx = atomicAdd(&oit_ctr.count, 1u);
  if (node_idx < pc.flags.w) {
    let scaled_w = u32(pc.vp_fog.x * pc.fog_vert.w + 0.5);
    let px = u32(fin.pos.y) * scaled_w + u32(fin.pos.x);
    let prev = atomicExchange(&oit_heads[px], node_idx);
    oit_nodes[node_idx] = vec4<u32>(
      bitcast<u32>(fin.v_inv_w),
      pack4x8unorm(col),
      pc.flags.z,
      prev,
    );
  }
  return vec4<f32>(0.0);
}
`;

const WGSL_OIT_CLEAR = /* wgsl */ `
struct ClearParams {
  pixel_count: u32,
  _p0: u32,
  _p1: u32,
  _p2: u32,
};
@group(0) @binding(0) var<uniform> params: ClearParams;
@group(0) @binding(1) var<storage, read_write> oit_ctr: array<u32>;
@group(0) @binding(2) var<storage, read_write> oit_heads: array<u32>;

@compute @workgroup_size(256)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
  let idx = gid.x;
  if (idx == 0u) {
    oit_ctr[0] = 0u;
  }
  if (idx < params.pixel_count) {
    oit_heads[idx] = 0xFFFFFFFFu;
  }
}
`;

const WGSL_OIT_RESOLVE = /* wgsl */ `
struct ResolveParams {
  width: u32,
  height: u32,
  autosort: u32,
  _p0: u32,
};
@group(0) @binding(0) var<uniform> pc: ResolveParams;
@group(0) @binding(1) var u_color_in: texture_2d<f32>;
@group(0) @binding(2) var u_color_out: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(3) var<storage, read> oit_heads: array<u32>;
@group(0) @binding(4) var<storage, read> oit_nodes: array<vec4<u32>>;

const MAX_LAYERS: i32 = 32;

fn eval_factor(factor: u32, src: vec4<f32>, dst: vec4<f32>, is_src: bool) -> vec4<f32> {
  if (factor == 0u) { return vec4<f32>(0.0); }
  if (factor == 1u) { return vec4<f32>(1.0); }
  if (factor == 2u) { return select(src, dst, is_src); }
  if (factor == 3u) { return vec4<f32>(1.0) - select(src, dst, is_src); }
  if (factor == 4u) { return vec4<f32>(src.a); }
  if (factor == 5u) { return vec4<f32>(1.0 - src.a); }
  if (factor == 6u) { return vec4<f32>(dst.a); }
  return vec4<f32>(1.0 - dst.a);
}

@compute @workgroup_size(16, 16)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
  if (gid.x >= pc.width || gid.y >= pc.height) {
    return;
  }
  let coord = vec2<i32>(i32(gid.x), i32(gid.y));
  var prim = textureLoad(u_color_in, coord, 0);
  let px = gid.y * pc.width + gid.x;
  var head = oit_heads[px];
  if (head == 0xFFFFFFFFu) {
    textureStore(u_color_out, coord, prim);
    return;
  }

  var frags: array<vec4<u32>, 32>;
  var n: i32 = 0;
  while (head != 0xFFFFFFFFu && n < MAX_LAYERS) {
    let node = oit_nodes[head];
    frags[n] = node;
    n = n + 1;
    head = node.w;
  }

  // Insertion sort: when autosort is enabled, ascending by (inv_w, seq);
  // when autosort is off (presort), strictly by submission order (seq ascending).
  for (var i: i32 = 1; i < n; i = i + 1) {
    let key = frags[i];
    let key_z = bitcast<f32>(key.x);
    let key_seq = key.z >> 8u;
    var j: i32 = i - 1;
    while (j >= 0) {
      let jz = bitcast<f32>(frags[j].x);
      let jseq = frags[j].z >> 8u;
      var swap_it = false;
      if (pc.autosort != 0u) {
        swap_it = (jz > key_z) || (jz == key_z && jseq > key_seq);
      } else {
        swap_it = jseq > key_seq;
      }
      if (swap_it) {
        frags[j + 1] = frags[j];
        j = j - 1;
      } else {
        break;
      }
    }
    frags[j + 1] = key;
  }

  var sec = vec4<f32>(0.0);
  for (var i: i32 = 0; i < n; i = i + 1) {
    let frag_col = unpack4x8unorm(frags[i].y);
    let oit_meta = frags[i].z;
    let src_f = oit_meta & 7u;
    let dst_f = (oit_meta >> 3u) & 7u;
    let src_sel = (oit_meta & (1u << 6u)) != 0u;
    let dst_sel = (oit_meta & (1u << 7u)) != 0u;

    let src = select(frag_col, sec, src_sel);
    let dst = select(prim, sec, dst_sel);
    let sf = eval_factor(src_f, src, dst, true);
    let df = eval_factor(dst_f, src, dst, false);
    let blended = clamp(src * sf + dst * df, vec4<f32>(0.0), vec4<f32>(1.0));
    if (dst_sel) {
      sec = blended;
    } else {
      prim = blended;
    }
  }

  textureStore(u_color_out, coord, prim);
}
`;

const WGSL_MODVOL = /* wgsl */ `
struct DrawParams {
  vp_fog: vec4<f32>,
  fog_ram: vec4<f32>,
  fog_vert: vec4<f32>,
  clamp_min: vec4<f32>,
  clamp_max: vec4<f32>,
  flags: vec4<u32>,
};
@group(0) @binding(0) var<uniform> pc: DrawParams;

@vertex
fn vs_modvol(@location(0) a_pos: vec3<f32>) -> @builtin(position) vec4<f32> {
  let ndc_x = (a_pos.x / pc.vp_fog.x) * 2.0 - 1.0;
  let ndc_y = 1.0 - (a_pos.y / pc.vp_fog.y) * 2.0;
  return vec4<f32>(ndc_x, ndc_y, a_pos.z, 1.0);
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(i32((vid >> 1u) & 1u) * 4 - 1);
  return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_noop() -> @location(0) vec4<f32> {
  return vec4<f32>(0.0);
}

@fragment
fn fs_shadow() -> @location(0) vec4<f32> {
  let s = pc.fog_ram.w;
  return vec4<f32>(s, s, s, 1.0);
}
`;

const WGSL_FXAA = /* wgsl */ `
struct FxaaParams {
  width: u32,
  height: u32,
  _p0: u32,
  _p1: u32,
};
@group(0) @binding(0) var<uniform> pc: FxaaParams;
@group(0) @binding(1) var u_src: texture_2d<f32>;
@group(0) @binding(2) var u_dst: texture_storage_2d<rgba8unorm, write>;

fn luma(rgb: vec3<f32>) -> f32 {
  return dot(rgb, vec3<f32>(0.299, 0.587, 0.114));
}

fn load_clamped(p: vec2<i32>, lim: vec2<i32>) -> vec4<f32> {
  return textureLoad(u_src, clamp(p, vec2<i32>(0), lim), 0);
}

@compute @workgroup_size(16, 16)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
  if (gid.x >= pc.width || gid.y >= pc.height) {
    return;
  }
  let coord = vec2<i32>(i32(gid.x), i32(gid.y));
  let lim = vec2<i32>(i32(pc.width) - 1, i32(pc.height) - 1);

  let cM = load_clamped(coord, lim);
  let cN = load_clamped(coord + vec2<i32>(0, -1), lim).rgb;
  let cS = load_clamped(coord + vec2<i32>(0, 1), lim).rgb;
  let cW = load_clamped(coord + vec2<i32>(-1, 0), lim).rgb;
  let cE = load_clamped(coord + vec2<i32>(1, 0), lim).rgb;
  let cNW = load_clamped(coord + vec2<i32>(-1, -1), lim).rgb;
  let cNE = load_clamped(coord + vec2<i32>(1, -1), lim).rgb;
  let cSW = load_clamped(coord + vec2<i32>(-1, 1), lim).rgb;
  let cSE = load_clamped(coord + vec2<i32>(1, 1), lim).rgb;

  let lM = luma(cM.rgb);
  let lN = luma(cN);
  let lS = luma(cS);
  let lW = luma(cW);
  let lE = luma(cE);
  let lNW = luma(cNW);
  let lNE = luma(cNE);
  let lSW = luma(cSW);
  let lSE = luma(cSE);

  let lMin = min(lM, min(min(lN, lS), min(lW, lE)));
  let lMax = max(lM, max(max(lN, lS), max(lW, lE)));
  let lRange = lMax - lMin;

  if (lRange < max(0.0312, lMax * 0.125)) {
    textureStore(u_dst, coord, cM);
    return;
  }

  var dir = vec2<f32>(
    -((lNW + lNE) - (lSW + lSE)),
    ((lNW + lSW) - (lNE + lSE)),
  );
  let dirReduce = max((lNW + lNE + lSW + lSE) * 0.03125, 1.0 / 128.0);
  let rcpDirMin = 1.0 / (min(abs(dir.x), abs(dir.y)) + dirReduce);
  dir = clamp(dir * rcpDirMin, vec2<f32>(-4.0), vec2<f32>(4.0));

  let rgbA = 0.5 * (
    load_clamped(vec2<i32>(round(vec2<f32>(coord) + dir * (1.0 / 3.0 - 0.5))), lim).rgb +
    load_clamped(vec2<i32>(round(vec2<f32>(coord) + dir * (2.0 / 3.0 - 0.5))), lim).rgb
  );
  let rgbB = rgbA * 0.5 + 0.25 * (
    load_clamped(vec2<i32>(round(vec2<f32>(coord) + dir * -0.5)), lim).rgb +
    load_clamped(vec2<i32>(round(vec2<f32>(coord) + dir * 0.5)), lim).rgb
  );
  let lB = luma(rgbB);
  let final_rgb = select(rgbB, rgbA, lB < lMin || lB > lMax);
  textureStore(u_dst, coord, vec4<f32>(final_rgb, cM.a));
}
`;

const WGSL_PRESENT = /* wgsl */ `
@group(0) @binding(0) var u_tex: texture_2d<f32>;
@group(0) @binding(1) var u_samp: sampler;

struct Out {
  @builtin(position) pos: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> Out {
  let x = f32(i32(vid & 1u) * 4 - 1);
  let y = f32(i32((vid >> 1u) & 1u) * 4 - 1);
  var o: Out;
  o.pos = vec4<f32>(x, y, 0.0, 1.0);
  o.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
  return o;
}

@fragment
fn fs_main(fin: Out) -> @location(0) vec4<f32> {
  return vec4<f32>(textureSample(u_tex, u_samp, fin.uv).rgb, 1.0);
}
`;

const WGSL_VMU_OVERLAY = /* wgsl */ `
@group(0) @binding(0) var u_tex: texture_2d<f32>;
@group(0) @binding(1) var u_samp: sampler;

struct VmuOut {
  @builtin(position) pos: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs_vmu(@location(0) a_pos_uv: vec4<f32>) -> VmuOut {
  var o: VmuOut;
  o.pos = vec4<f32>(a_pos_uv.xy, 0.0, 1.0);
  o.uv = a_pos_uv.zw;
  return o;
}

@fragment
fn fs_vmu(fin: VmuOut) -> @location(0) vec4<f32> {
  return textureSample(u_tex, u_samp, fin.uv);
}
`;

const WGSL_DEPTH_COMPARE = [
  "never",
  "less",
  "equal",
  "less-equal",
  "greater",
  "not-equal",
  "greater-equal",
  "always",
];

const WGSL_CULL_MODE = ["none", "none", "back", "front"];

function wgpuBlendFactor(factor, isSrc) {
  switch (factor & 7) {
    case 0: return "zero";
    case 1: return "one";
    case 2: return isSrc ? "dst" : "src";
    case 3: return isSrc ? "one-minus-dst" : "one-minus-src";
    case 4: return "src-alpha";
    case 5: return "one-minus-src-alpha";
    case 6: return "dst-alpha";
    default: return "one-minus-dst-alpha";
  }
}

const PVR_VERTEX_LAYOUT = {
  arrayStride: PVR2_VERTEX_BYTES,
  attributes: [
    { shaderLocation: 0, offset: 0, format: "float32x4" },
    { shaderLocation: 1, offset: 16, format: "float32x4" },
    { shaderLocation: 2, offset: 32, format: "float32x4" },
    { shaderLocation: 3, offset: 48, format: "float32x4" },
    { shaderLocation: 4, offset: 64, format: "float32x4" },
    { shaderLocation: 5, offset: 80, format: "float32x4" },
  ],
};

// ---------------------------------------------------------------------------
// WebGPU PowerVR2 Renderer
// ---------------------------------------------------------------------------

export class WebGpuPvr2Renderer {
  constructor({ device, context, format, canvas }) {
    this._device = device;
    this._context = context;
    this._format = format;
    this._canvas = canvas;
    this._depthFormat = device.features?.has("depth32float-stencil8")
      ? "depth32float-stencil8"
      : "depth24plus-stencil8";

    this._pvrMod = device.createShaderModule({ code: WGSL_PVR_SHADER });
    this._oitCapMod = device.createShaderModule({ code: WGSL_OIT_CAPTURE });
    this._oitClrMod = device.createShaderModule({ code: WGSL_OIT_CLEAR });
    this._oitResMod = device.createShaderModule({ code: WGSL_OIT_RESOLVE });
    this._modvolMod = device.createShaderModule({ code: WGSL_MODVOL });
    this._fxaaMod = device.createShaderModule({ code: WGSL_FXAA });
    this._presentMod = device.createShaderModule({ code: WGSL_PRESENT });
    this._vmuMod = device.createShaderModule({ code: WGSL_VMU_OVERLAY });
    this._isDepth24 = this._depthFormat !== "depth32float-stencil8";

    this._fogBuf = device.createBuffer({
      size: PVR2_FOG_TABLE_BYTES,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });

    this._drawUniformCap = 64 * UNIFORM_STRIDE;
    this._drawUniformBuf = device.createBuffer({
      size: this._drawUniformCap,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._drawUniformCpu = new ArrayBuffer(this._drawUniformCap);

    this._vtxCap = 65536;
    this._vtxBuf = device.createBuffer({
      size: this._vtxCap,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });
    this._idxCap = 65536;
    this._idxBuf = device.createBuffer({
      size: this._idxCap,
      usage: GPUBufferUsage.INDEX | GPUBufferUsage.COPY_DST,
    });
    this._modVtxCap = 16384;
    this._modVtxBuf = device.createBuffer({
      size: this._modVtxCap,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });

    this._oitClearUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._oitResUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._fxaaUniform = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });

    this._anisotropy = 1;
    this._sampNear = device.createSampler({
      magFilter: "nearest",
      minFilter: "nearest",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
    });
    this._sampLin = device.createSampler({
      magFilter: "linear",
      minFilter: "linear",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
      maxAnisotropy: 1,
    });
    this._sampPresent = device.createSampler({
      magFilter: "linear",
      minFilter: "linear",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
    });

    // Bind group layouts.
    this._bglTexFog = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "uniform" } },
      ],
    });
    this._bglDynParams = device.createBindGroupLayout({
      entries: [
        {
          binding: 0,
          visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT,
          buffer: { type: "uniform", hasDynamicOffset: true },
        },
      ],
    });
    this._bglOitCap = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "storage" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "storage" } },
        { binding: 2, visibility: GPUShaderStage.FRAGMENT, buffer: { type: "storage" } },
        { binding: 3, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "depth" } },
      ],
    });
    this._bglPresent = device.createBindGroupLayout({
      entries: [
        { binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: { sampleType: "float" } },
        { binding: 1, visibility: GPUShaderStage.FRAGMENT, sampler: { type: "filtering" } },
      ],
    });

    this._plPvr = device.createPipelineLayout({
      bindGroupLayouts: [this._bglTexFog, this._bglDynParams],
    });
    this._plOitCap = device.createPipelineLayout({
      bindGroupLayouts: [this._bglTexFog, this._bglDynParams, this._bglOitCap],
    });
    this._plModvol = device.createPipelineLayout({
      bindGroupLayouts: [this._bglDynParams],
    });
    this._plPresent = device.createPipelineLayout({
      bindGroupLayouts: [this._bglPresent],
    });

    this._bgDynParams = this._makeDynParamsBg();

    // Compute pipelines.
    this._oitClearPipe = device.createComputePipeline({
      layout: "auto",
      compute: { module: this._oitClrMod, entryPoint: "cs_main" },
    });
    this._oitResPipe = device.createComputePipeline({
      layout: "auto",
      compute: { module: this._oitResMod, entryPoint: "cs_main" },
    });
    this._fxaaPipe = device.createComputePipeline({
      layout: "auto",
      compute: { module: this._fxaaMod, entryPoint: "cs_main" },
    });

    // Present pipeline.
    this._presentPipe = device.createRenderPipeline({
      layout: this._plPresent,
      vertex: { module: this._presentMod, entryPoint: "vs_main" },
      fragment: {
        module: this._presentMod,
        entryPoint: "fs_main",
        targets: [{ format }],
      },
      primitive: { topology: "triangle-list" },
    });
    // VMU LCD overlay pipeline (alpha-blended nearest-sampled quads on swapchain).
    this._vmuPipe = device.createRenderPipeline({
      layout: this._plPresent,
      vertex: {
        module: this._vmuMod,
        entryPoint: "vs_vmu",
        buffers: [
          {
            arrayStride: 16,
            attributes: [{ shaderLocation: 0, offset: 0, format: "float32x4" }],
          },
        ],
      },
      fragment: {
        module: this._vmuMod,
        entryPoint: "fs_vmu",
        targets: [
          {
            format,
            blend: {
              color: {
                srcFactor: "src-alpha",
                dstFactor: "one-minus-src-alpha",
                operation: "add",
              },
              alpha: { srcFactor: "zero", dstFactor: "one", operation: "add" },
            },
          },
        ],
      },
      primitive: { topology: "triangle-list" },
    });
    this._vmuVtxBuf = device.createBuffer({
      size: 4 * 6 * 16,
      usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST,
    });
    this._vmuTex = null;
    this._vmuTexW = 0;
    this._bgVmu = null;

    // Modifier volume resolve + cheap shadow pipelines.
    this._modIncPipe = device.createRenderPipeline({
      layout: this._plModvol,
      vertex: { module: this._modvolMod, entryPoint: "vs_fullscreen" },
      fragment: {
        module: this._modvolMod,
        entryPoint: "fs_noop",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      primitive: { topology: "triangle-list" },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: false,
        depthCompare: "always",
        stencilReadMask: 0x01,
        stencilWriteMask: 0x03,
        stencilFront: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
        stencilBack: { compare: "not-equal", failOp: "keep", depthFailOp: "keep", passOp: "replace" },
      },
    });
    this._modExcPipe = device.createRenderPipeline({
      layout: this._plModvol,
      vertex: { module: this._modvolMod, entryPoint: "vs_fullscreen" },
      fragment: {
        module: this._modvolMod,
        entryPoint: "fs_noop",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      primitive: { topology: "triangle-list" },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: false,
        depthCompare: "always",
        stencilReadMask: 0x01,
        stencilWriteMask: 0x03,
        stencilFront: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "zero" },
        stencilBack: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "zero" },
      },
    });
    this._cheapShadowPipe = device.createRenderPipeline({
      layout: this._plModvol,
      vertex: { module: this._modvolMod, entryPoint: "vs_fullscreen" },
      fragment: {
        module: this._modvolMod,
        entryPoint: "fs_shadow",
        targets: [
          {
            format: "rgba8unorm",
            blend: {
              color: { srcFactor: "dst", dstFactor: "zero", operation: "add" },
              alpha: { srcFactor: "zero", dstFactor: "one", operation: "add" },
            },
          },
        ],
      },
      primitive: { topology: "triangle-list" },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: false,
        depthCompare: "always",
        stencilReadMask: 0x06,
        stencilWriteMask: 0x00,
        stencilFront: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "keep" },
        stencilBack: { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "keep" },
      },
    });

    this._modParityPipes = new Map();
    this._modDirectPipes = new Map();
    this._pvrPipes = new Map();
    this._oitCapPipes = new Map();

    // 1x1 white dummy texture for untextured draws.
    this._dummyTex = device.createTexture({
      size: [1, 1],
      format: "rgba8unorm",
      usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
    });
    device.queue.writeTexture(
      { texture: this._dummyTex },
      new Uint8Array([255, 255, 255, 255]),
      { bytesPerRow: 4 },
      [1, 1],
    );
    this._dummyView = this._dummyTex.createView();
    this._dummyBg = this._makeTexFogBg(this._dummyView, this._sampNear);

    this._texSlots = new Array(MAX_TEX_SLOTS).fill(null);

    // Offscreen targets allocated lazily on first frame / resize.
    this._targetW = 0;
    this._targetH = 0;
    this._colorTex = null;
    this._colorView = null;
    this._depthTex = null;
    this._depthView = null;
    this._oitOutTex = null;
    this._oitOutView = null;
    this._fxaaTex = null;
    this._fxaaView = null;
    this._oitCtrBuf = null;
    this._oitHeadsBuf = null;
    this._oitNodesBuf = null;
    this._oitMaxNodes = 0;
    this._bgOitCap = null;
    this._bgOitClear = null;
    this._bgOitRes = null;
    this._bgFxaaColor = null;
    this._bgFxaaOit = null;
    this._bgPresentColor = null;
    this._bgPresentOit = null;
    this._bgPresentFxaa = null;

    this._tex2d = null;
    this._tex2dW = 0;
    this._tex2dH = 0;
    this._bgPresent2d = null;
  }

  _makeDynParamsBg() {
    return this._device.createBindGroup({
      layout: this._bglDynParams,
      entries: [{ binding: 0, resource: { buffer: this._drawUniformBuf, size: 96 } }],
    });
  }

  _makeTexFogBg(view, sampler) {
    return this._device.createBindGroup({
      layout: this._bglTexFog,
      entries: [
        { binding: 0, resource: view },
        { binding: 1, resource: sampler },
        { binding: 2, resource: { buffer: this._fogBuf } },
      ],
    });
  }

  _ensureAnisotropy(aniso) {
    const clamped = Math.max(1, Math.min(16, aniso | 0));
    if (clamped === this._anisotropy) return;
    this._anisotropy = clamped;
    this._sampLin = this._device.createSampler({
      magFilter: "linear",
      minFilter: "linear",
      addressModeU: "clamp-to-edge",
      addressModeV: "clamp-to-edge",
      maxAnisotropy: clamped,
    });
    for (let i = 0; i < MAX_TEX_SLOTS; i++) {
      const slot = this._texSlots[i];
      if (slot) {
        slot.bgLin = this._makeTexFogBg(slot.view, this._sampLin);
      }
    }
  }

  _resetTexCache() {
    for (let i = 0; i < MAX_TEX_SLOTS; i++) {
      if (this._texSlots[i]) {
        this._texSlots[i].tex.destroy();
        this._texSlots[i] = null;
      }
    }
  }

  _uploadTextures(uploads) {
    const device = this._device;
    for (const u of uploads) {
      if (u.slot >= MAX_TEX_SLOTS || u.width === 0 || u.height === 0) continue;
      let entry = this._texSlots[u.slot];
      if (!entry || entry.width !== u.width || entry.height !== u.height) {
        if (entry) entry.tex.destroy();
        const tex = device.createTexture({
          size: [u.width, u.height],
          format: "rgba8unorm",
          usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
        });
        const view = tex.createView();
        entry = {
          tex,
          view,
          width: u.width,
          height: u.height,
          bgNear: this._makeTexFogBg(view, this._sampNear),
          bgLin: this._makeTexFogBg(view, this._sampLin),
        };
        this._texSlots[u.slot] = entry;
      }
      device.queue.writeTexture(
        { texture: entry.tex },
        u.rgba,
        { bytesPerRow: u.width * 4, rowsPerImage: u.height },
        [u.width, u.height],
      );
    }
  }

  _ensureTargets(w, h) {
    if (w === this._targetW && h === this._targetH && this._colorTex) return;
    if (this._colorTex) this._colorTex.destroy();
    if (this._depthTex) this._depthTex.destroy();
    if (this._oitOutTex) this._oitOutTex.destroy();
    if (this._fxaaTex) this._fxaaTex.destroy();
    if (this._oitCtrBuf) this._oitCtrBuf.destroy();
    if (this._oitHeadsBuf) this._oitHeadsBuf.destroy();
    if (this._oitNodesBuf) this._oitNodesBuf.destroy();

    const device = this._device;
    this._targetW = w;
    this._targetH = h;

    this._colorTex = device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_SRC,
    });
    this._colorView = this._colorTex.createView();

    this._depthTex = device.createTexture({
      size: [w, h],
      format: this._depthFormat,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._depthView = this._depthTex.createView();
    this._depthOnlyView = this._depthTex.createView({ aspect: "depth-only" });

    this._oitOutTex = device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.STORAGE_BINDING | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._oitOutView = this._oitOutTex.createView();

    this._fxaaTex = device.createTexture({
      size: [w, h],
      format: "rgba8unorm",
      usage: GPUTextureUsage.STORAGE_BINDING | GPUTextureUsage.TEXTURE_BINDING,
    });
    this._fxaaView = this._fxaaTex.createView();

    const pixelCount = w * h;
    // Cap OIT node pool cleanly to WebGPU maxStorageBufferBindingSize (up to 256 MiB / 16.7M nodes).
    const maxBinding = device.limits?.maxStorageBufferBindingSize || 128 * 1024 * 1024;
    const maxNodesByLimit = Math.floor(Math.min(maxBinding, 256 * 1024 * 1024) / 16);
    this._oitMaxNodes = Math.min(Math.max(pixelCount * 8, 1 << 20), maxNodesByLimit);

    this._oitCtrBuf = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._oitHeadsBuf = device.createBuffer({
      size: pixelCount * 4,
      usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    });
    this._oitNodesBuf = device.createBuffer({
      size: this._oitMaxNodes * 16,
      usage: GPUBufferUsage.STORAGE,
    });

    this._bgOitCap = device.createBindGroup({
      layout: this._bglOitCap,
      entries: [
        { binding: 0, resource: { buffer: this._oitCtrBuf } },
        { binding: 1, resource: { buffer: this._oitHeadsBuf } },
        { binding: 2, resource: { buffer: this._oitNodesBuf } },
        { binding: 3, resource: this._depthOnlyView },
      ],
    });
    this._bgOitClear = device.createBindGroup({
      layout: this._oitClearPipe.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: this._oitClearUniform } },
        { binding: 1, resource: { buffer: this._oitCtrBuf } },
        { binding: 2, resource: { buffer: this._oitHeadsBuf } },
      ],
    });
    this._bgOitRes = device.createBindGroup({
      layout: this._oitResPipe.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: this._oitResUniform } },
        { binding: 1, resource: this._colorView },
        { binding: 2, resource: this._oitOutView },
        { binding: 3, resource: { buffer: this._oitHeadsBuf } },
        { binding: 4, resource: { buffer: this._oitNodesBuf } },
      ],
    });
    this._bgFxaaColor = device.createBindGroup({
      layout: this._fxaaPipe.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: this._fxaaUniform } },
        { binding: 1, resource: this._colorView },
        { binding: 2, resource: this._fxaaView },
      ],
    });
    this._bgFxaaOit = device.createBindGroup({
      layout: this._fxaaPipe.getBindGroupLayout(0),
      entries: [
        { binding: 0, resource: { buffer: this._fxaaUniform } },
        { binding: 1, resource: this._oitOutView },
        { binding: 2, resource: this._fxaaView },
      ],
    });
    this._bgPresentColor = device.createBindGroup({
      layout: this._bglPresent,
      entries: [
        { binding: 0, resource: this._colorView },
        { binding: 1, resource: this._sampPresent },
      ],
    });
    this._bgPresentOit = device.createBindGroup({
      layout: this._bglPresent,
      entries: [
        { binding: 0, resource: this._oitOutView },
        { binding: 1, resource: this._sampPresent },
      ],
    });
    this._bgPresentFxaa = device.createBindGroup({
      layout: this._bglPresent,
      entries: [
        { binding: 0, resource: this._fxaaView },
        { binding: 1, resource: this._sampPresent },
      ],
    });
  }

  _ensureDrawUniformCapacity(slots) {
    const needed = Math.max(1, slots) * UNIFORM_STRIDE;
    if (needed <= this._drawUniformCap) return;
    this._drawUniformCap = nextPow2(needed);
    this._drawUniformBuf.destroy();
    this._drawUniformBuf = this._device.createBuffer({
      size: this._drawUniformCap,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    this._drawUniformCpu = new ArrayBuffer(this._drawUniformCap);
    this._bgDynParams = this._makeDynParamsBg();
  }

  _ensureBuffer(propBuf, propCap, needed, usage) {
    if (needed <= this[propCap]) return;
    this[propCap] = nextPow2(needed);
    this[propBuf].destroy();
    this[propBuf] = this._device.createBuffer({ size: this[propCap], usage });
  }

  _getPvrPipe(depthMode, depthWrite, cullMode, blendKey, stencilMode) {
    // stencilMode: 0 = write 0x00 under 0x04, 1 = write 0x04 under 0x04, 2 = two-vol test == 0x02
    const key =
      (depthMode & 7) |
      ((depthWrite ? 1 : 0) << 3) |
      ((cullMode & 3) << 4) |
      ((stencilMode & 3) << 6) |
      ((blendKey & 0x7f) << 8);
    let pipe = this._pvrPipes.get(key);
    if (pipe) return pipe;

    let blend = undefined;
    if ((blendKey & 0x40) !== 0) {
      const sf = blendKey & 7;
      const df = (blendKey >> 3) & 7;
      const srcF = wgpuBlendFactor(sf, true);
      const dstF = wgpuBlendFactor(df, false);
      blend = {
        color: { srcFactor: srcF, dstFactor: dstF, operation: "add" },
        alpha: { srcFactor: srcF, dstFactor: dstF, operation: "add" },
      };
    }

    let stencilReadMask = 0xff;
    let stencilWriteMask = 0x04;
    let stencilFace = { compare: "always", failOp: "keep", depthFailOp: "keep", passOp: "replace" };
    if (stencilMode === 2) {
      stencilReadMask = 0x02;
      stencilWriteMask = 0x00;
      stencilFace = { compare: "equal", failOp: "keep", depthFailOp: "keep", passOp: "keep" };
    }

    pipe = this._device.createRenderPipeline({
      layout: this._plPvr,
      vertex: {
        module: this._pvrMod,
        entryPoint: "vs_main",
        buffers: [PVR_VERTEX_LAYOUT],
      },
      fragment: {
        module: this._pvrMod,
        entryPoint: "fs_main",
        targets: [{ format: "rgba8unorm", blend }],
      },
      primitive: {
        topology: "triangle-list",
        frontFace: "cw",
        cullMode: WGSL_CULL_MODE[cullMode & 3],
      },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: depthWrite,
        depthCompare: WGSL_DEPTH_COMPARE[depthMode & 7],
        stencilReadMask,
        stencilWriteMask,
        stencilFront: stencilFace,
        stencilBack: stencilFace,
      },
    });
    this._pvrPipes.set(key, pipe);
    return pipe;
  }

  _getOitCapPipe(cullMode) {
    const key = cullMode & 3;
    let pipe = this._oitCapPipes.get(key);
    if (pipe) return pipe;
    pipe = this._device.createRenderPipeline({
      layout: this._plOitCap,
      vertex: {
        module: this._oitCapMod,
        entryPoint: "vs_main",
        buffers: [PVR_VERTEX_LAYOUT],
      },
      fragment: {
        module: this._oitCapMod,
        entryPoint: "fs_main",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      primitive: {
        topology: "triangle-list",
        frontFace: "cw",
        cullMode: WGSL_CULL_MODE[key],
      },
    });
    this._oitCapPipes.set(key, pipe);
    return pipe;
  }

  _getModParityPipe(cullMode) {
    const key = cullMode & 3;
    let pipe = this._modParityPipes.get(key);
    if (pipe) return pipe;
    const face = { compare: "always", failOp: "keep", depthFailOp: "keep", passOp: "invert" };
    pipe = this._device.createRenderPipeline({
      layout: this._plModvol,
      vertex: {
        module: this._modvolMod,
        entryPoint: "vs_modvol",
        buffers: [
          {
            arrayStride: 12,
            attributes: [{ shaderLocation: 0, offset: 0, format: "float32x3" }],
          },
        ],
      },
      fragment: {
        module: this._modvolMod,
        entryPoint: "fs_noop",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      primitive: {
        topology: "triangle-list",
        frontFace: "cw",
        cullMode: WGSL_CULL_MODE[key],
      },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: false,
        depthCompare: "greater",
        stencilReadMask: 0x01,
        stencilWriteMask: 0x01,
        stencilFront: face,
        stencilBack: face,
      },
    });
    this._modParityPipes.set(key, pipe);
    return pipe;
  }

  _getModDirectPipe(cullMode, inclusion) {
    const key = (cullMode & 3) | (inclusion ? 4 : 0);
    let pipe = this._modDirectPipes.get(key);
    if (pipe) return pipe;
    const face = {
      compare: "always",
      failOp: "keep",
      depthFailOp: "keep",
      passOp: inclusion ? "replace" : "zero",
    };
    pipe = this._device.createRenderPipeline({
      layout: this._plModvol,
      vertex: {
        module: this._modvolMod,
        entryPoint: "vs_modvol",
        buffers: [
          {
            arrayStride: 12,
            attributes: [{ shaderLocation: 0, offset: 0, format: "float32x3" }],
          },
        ],
      },
      fragment: {
        module: this._modvolMod,
        entryPoint: "fs_noop",
        targets: [{ format: "rgba8unorm", writeMask: 0 }],
      },
      primitive: {
        topology: "triangle-list",
        frontFace: "cw",
        cullMode: WGSL_CULL_MODE[cullMode & 3],
      },
      depthStencil: {
        format: this._depthFormat,
        depthWriteEnabled: false,
        depthCompare: "greater",
        stencilReadMask: 0x02,
        stencilWriteMask: 0x02,
        stencilFront: face,
        stencilBack: face,
      },
    });
    this._modDirectPipes.set(key, pipe);
    return pipe;
  }

  _writeUniformSlot(slotIdx, p, flagsX, userClip, oitMeta) {
    const byteOff = slotIdx * UNIFORM_STRIDE;
    const f32 = new Float32Array(this._drawUniformCpu, byteOff, 24);
    const u32 = new Uint32Array(this._drawUniformCpu, byteOff, 24);
    f32[0] = p.baseW;
    f32[1] = p.baseH;
    f32[2] = p.fogDensity;
    f32[3] = p.ptAlphaRef;
    f32[4] = p.fogColRam[0];
    f32[5] = p.fogColRam[1];
    f32[6] = p.fogColRam[2];
    f32[7] = p.shadowScale;
    f32[8] = p.fogColVert[0];
    f32[9] = p.fogColVert[1];
    f32[10] = p.fogColVert[2];
    f32[11] = p.effScaleX;
    f32[12] = p.fogClampMin[0];
    f32[13] = p.fogClampMin[1];
    f32[14] = p.fogClampMin[2];
    f32[15] = p.fogClampMin[3];
    f32[16] = p.fogClampMax[0];
    f32[17] = p.fogClampMax[1];
    f32[18] = p.fogClampMax[2];
    f32[19] = p.fogClampMax[3];
    u32[20] = (flagsX | (this._isDepth24 ? (1 << 20) : 0)) >>> 0;
    u32[21] = userClip >>> 0;
    u32[22] = oitMeta >>> 0;
    u32[23] = this._oitMaxNodes >>> 0;
  }

  _prepareVmuOverlay(p, outW, outH) {
    if (!p.vmuMode || !p.vmuLcds || p.vmuLcds.length === 0) return 0;
    const rects = computeVmuRects(outW, outH, p.vmuMode, p.vmuLcds.length);
    if (rects.length === 0) return 0;
    const strip = buildVmuOverlayStrip(p.vmuLcds);
    const device = this._device;
    if (!this._vmuTex || this._vmuTexW !== strip.width) {
      if (this._vmuTex) this._vmuTex.destroy();
      this._vmuTex = device.createTexture({
        size: [strip.width, strip.height],
        format: "rgba8unorm",
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
      });
      this._vmuTexW = strip.width;
      this._bgVmu = device.createBindGroup({
        layout: this._bglPresent,
        entries: [
          { binding: 0, resource: this._vmuTex.createView() },
          { binding: 1, resource: this._sampNear },
        ],
      });
    }
    device.queue.writeTexture(
      { texture: this._vmuTex },
      strip.rgba,
      { bytesPerRow: strip.width * 4, rowsPerImage: strip.height },
      [strip.width, strip.height],
    );
    const verts = new Float32Array(rects.length * 6 * 4);
    let o = 0;
    for (const r of rects) {
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y0; verts[o++] = r.u1; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y1; verts[o++] = r.u0; verts[o++] = 1.0;
    }
    device.queue.writeBuffer(this._vmuVtxBuf, 0, verts);
    return rects.length * 6;
  }

  _presentBg(encoder, bg, p, outW, outH) {
    const vmuVerts = this._prepareVmuOverlay(p, outW, outH);
    const view = this._context.getCurrentTexture().createView();
    const pass = encoder.beginRenderPass({
      colorAttachments: [
        {
          view,
          clearValue: { r: 0, g: 0, b: 0, a: 1 },
          loadOp: "clear",
          storeOp: "store",
        },
      ],
    });
    pass.setPipeline(this._presentPipe);
    pass.setBindGroup(0, bg);
    pass.draw(3, 1, 0, 0);
    if (vmuVerts > 0 && this._bgVmu) {
      pass.setPipeline(this._vmuPipe);
      pass.setBindGroup(0, this._bgVmu);
      pass.setVertexBuffer(0, this._vmuVtxBuf);
      pass.draw(vmuVerts, 1, 0, 0);
    }
    pass.end();
  }

  _drawVmuOverlay(p, outW, outH) {
    if (!p.vmuMode || !p.vmuLcds || p.vmuLcds.length === 0) return;
    const rects = computeVmuRects(outW, outH, p.vmuMode, p.vmuLcds.length);
    if (rects.length === 0) return;
    const strip = buildVmuOverlayStrip(p.vmuLcds);
    const gl = this._gl;

    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this._vmuTex);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
    if (this._vmuTexW !== strip.width) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, strip.width, strip.height, 0, gl.RGBA, gl.UNSIGNED_BYTE, strip.rgba);
      this._vmuTexW = strip.width;
    } else {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, strip.width, strip.height, gl.RGBA, gl.UNSIGNED_BYTE, strip.rgba);
    }

    const verts = new Float32Array(rects.length * 6 * 4);
    let o = 0;
    for (const r of rects) {
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y0; verts[o++] = r.u1; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y1; verts[o++] = r.u0; verts[o++] = 1.0;
    }

    gl.enable(gl.BLEND);
    gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ZERO, gl.ONE);
    gl.blendEquation(gl.FUNC_ADD);
    gl.useProgram(this._vmuProg);
    gl.uniform1i(this._uVmuTex, 0);
    gl.bindVertexArray(this._vmuVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vmuVtxBuf);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, verts);
    gl.drawArrays(gl.TRIANGLES, 0, rects.length * 6);
    gl.disable(gl.BLEND);
  }

  resize() {}

  present(packet) {
    const packetBytes = packet?.bytes ?? packet;
    const p = parsePvr2Packet(packetBytes);
    const device = this._device;

    if (p.resetTexCache) {
      this._resetTexCache();
    }

    // Direct 2D CPU VRAM scanout frame (BIOS / 2D screens / FMV).
    if (p.has2d) {
      const w = p.fb2dW;
      const h = p.fb2dH;
      if (this._canvas.width !== w || this._canvas.height !== h) {
        this._canvas.width = w;
        this._canvas.height = h;
      }
      if (!this._tex2d || this._tex2dW !== w || this._tex2dH !== h) {
        if (this._tex2d) this._tex2d.destroy();
        this._tex2d = device.createTexture({
          size: [w, h],
          format: "rgba8unorm",
          usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
        });
        this._tex2dW = w;
        this._tex2dH = h;
        this._bgPresent2d = device.createBindGroup({
          layout: this._bglPresent,
          entries: [
            { binding: 0, resource: this._tex2d.createView() },
            { binding: 1, resource: this._sampPresent },
          ],
        });
      }
      device.queue.writeTexture(
        { texture: this._tex2d },
        p.fb2dRgba,
        { bytesPerRow: w * 4, rowsPerImage: h },
        [w, h],
      );
      const encoder = device.createCommandEncoder();
      this._presentBg(encoder, this._bgPresent2d, p, w, h);
      device.queue.submit([encoder.finish()]);
      return {
        outWidth: w,
        outHeight: h,
        scale: 1,
        summary: `2D ${w}x${h}`,
      };
    }

    // 3D PowerVR2 frame.
    const outW = p.scaledW;
    const outH = p.scaledH;
    if (this._canvas.width !== outW || this._canvas.height !== outH) {
      this._canvas.width = outW;
      this._canvas.height = outH;
    }

    this._ensureAnisotropy(p.anisotropy);
    this._ensureTargets(outW, outH);
    if (p.texUploads.length > 0) {
      this._uploadTextures(p.texUploads);
    }

    device.queue.writeBuffer(this._fogBuf, 0, p.fogTable);

    if (p.verts && p.verts.byteLength > 0) {
      this._ensureBuffer("_vtxBuf", "_vtxCap", p.verts.byteLength, GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST);
      device.queue.writeBuffer(this._vtxBuf, 0, p.verts);
    }
    if (p.indices && p.indices.byteLength > 0) {
      this._ensureBuffer("_idxBuf", "_idxCap", p.indices.byteLength, GPUBufferUsage.INDEX | GPUBufferUsage.COPY_DST);
      device.queue.writeBuffer(this._idxBuf, 0, p.indices);
    }
    if (p.modVerts && p.modVerts.byteLength > 0) {
      this._ensureBuffer("_modVtxBuf", "_modVtxCap", p.modVerts.byteLength, GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST);
      device.queue.writeBuffer(this._modVtxBuf, 0, p.modVerts);
    }

    // Slot 0 = base params (used by modvols / cheap shadow), slots 1..N = draw ops.
    const totalUniformSlots = 1 + p.drawOpCount;
    this._ensureDrawUniformCapacity(totalUniformSlots);
    this._writeUniformSlot(0, p, 0, 0, 0);

    let hasTranslucent = false;
    const ops = p.drawOps;
    for (let i = 0; i < p.drawOpCount; i++) {
      const base = i * 9;
      const passId = ops[base];
      if (passId === PASS_TRANSLUCENT) hasTranslucent = true;
      this._writeUniformSlot(i + 1, p, ops[base + 4], ops[base + 5], ops[base + 6]);
    }
    device.queue.writeBuffer(
      this._drawUniformBuf,
      0,
      this._drawUniformCpu,
      0,
      totalUniformSlots * UNIFORM_STRIDE,
    );

    const useOit = p.perPixelOit && p.autosort && hasTranslucent;
    const encoder = device.createCommandEncoder();

    // Pre-pass: GPU clear of OIT head pointers and atomic counter.
    if (useOit) {
      const pixelCount = outW * outH;
      device.queue.writeBuffer(this._oitClearUniform, 0, new Uint32Array([pixelCount, 0, 0, 0]));
      const cpass = encoder.beginComputePass();
      cpass.setPipeline(this._oitClearPipe);
      cpass.setBindGroup(0, this._bgOitClear);
      cpass.dispatchWorkgroups(Math.ceil(pixelCount / 256));
      cpass.end();
    }

    // Main render pass: BG quad -> Opaque -> Punch-Through -> ModVols -> TwoVol / CheapShadow -> Translucent.
    const rpass = encoder.beginRenderPass({
      colorAttachments: [
        {
          view: this._colorView,
          clearValue: {
            r: p.clearColor[0],
            g: p.clearColor[1],
            b: p.clearColor[2],
            a: p.clearColor[3],
          },
          loadOp: "clear",
          storeOp: "store",
        },
      ],
      depthStencilAttachment: {
        view: this._depthView,
        depthClearValue: p.bgDepthNdc,
        depthLoadOp: "clear",
        depthStoreOp: useOit ? "store" : "discard",
        stencilClearValue: 0,
        stencilLoadOp: "clear",
        stencilStoreOp: "discard",
      },
    });
    rpass.setViewport(0, 0, outW, outH, 0, 1);
    rpass.setScissorRect(
      Math.min(p.scissorX, outW - 1),
      Math.min(p.scissorY, outH - 1),
      Math.max(1, Math.min(p.scissorW, outW - Math.min(p.scissorX, outW - 1))),
      Math.max(1, Math.min(p.scissorH, outH - Math.min(p.scissorY, outH - 1))),
    );

    const hasGeom = p.vertCount > 0 && p.indexCount > 0;
    if (hasGeom) {
      rpass.setVertexBuffer(0, this._vtxBuf);
      rpass.setIndexBuffer(this._idxBuf, "uint32");
    }

    const bindTexForOp = (texSlot, bilinear) => {
      if (texSlot !== 0xffffffff && texSlot < MAX_TEX_SLOTS) {
        const entry = this._texSlots[texSlot];
        if (entry) {
          rpass.setBindGroup(0, bilinear ? entry.bgLin : entry.bgNear);
          return;
        }
      }
      rpass.setBindGroup(0, this._dummyBg);
    };

    const drawPassOps = (targetPass, mode) => {
      if (!hasGeom) return;
      for (let i = 0; i < p.drawOpCount; i++) {
        const base = i * 9;
        if (ops[base] !== targetPass) continue;
        const firstIdx = ops[base + 1];
        const idxCount = ops[base + 2];
        if (idxCount === 0) continue;
        const texSlot = ops[base + 3];
        const oitMeta = ops[base + 6];
        const state = ops[base + 7];
        const depthMode = state & 7;
        const depthWrite = ((state >> 3) & 1) !== 0;
        const cullMode = (state >> 4) & 3;
        const bilinear = ((state >> 6) & 1) !== 0;
        const shadowAff = ((state >> 7) & 1) !== 0;

        if (mode === "bg") {
          const pipe = this._getPvrPipe(7, false, 0, 0, 0);
          rpass.setPipeline(pipe);
          rpass.setStencilReference(0x00);
          bindTexForOp(texSlot, bilinear);
          rpass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
          rpass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        } else if (mode === "opaque") {
          const pipe = this._getPvrPipe(depthMode, depthWrite, cullMode, 0, shadowAff ? 1 : 0);
          rpass.setPipeline(pipe);
          rpass.setStencilReference(shadowAff ? 0x04 : 0x00);
          bindTexForOp(texSlot, bilinear);
          rpass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
          rpass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        } else if (mode === "two_vol") {
          const pipe = this._getPvrPipe(2, false, cullMode, 0, 2);
          rpass.setPipeline(pipe);
          rpass.setStencilReference(0x02);
          bindTexForOp(texSlot, bilinear);
          rpass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
          rpass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        } else if (mode === "oit") {
          const pipe = this._getOitCapPipe(cullMode);
          rpass.setPipeline(pipe);
          bindTexForOp(texSlot, bilinear);
          rpass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
          rpass.setBindGroup(2, this._bgOitCap);
          rpass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        } else if (mode === "blend") {
          const blendKey = 0x40 | (oitMeta & 0x3f);
          const pipe = this._getPvrPipe(depthMode, depthWrite, cullMode, blendKey, 0);
          rpass.setPipeline(pipe);
          rpass.setStencilReference(0x00);
          bindTexForOp(texSlot, bilinear);
          rpass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
          rpass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
        }
      }
    };

    // 1. Background plane quad (when non-solid).
    if (p.hasBgQuad) {
      drawPassOps(PASS_BG_QUAD, "bg");
    }
    // 2. Opaque (List 0).
    drawPassOps(PASS_OPAQUE, "opaque");
    // 3. Punch-Through (List 4).
    drawPassOps(PASS_PUNCH_THROUGH, "opaque");

    // 4. Opaque Modifier Volumes (hardware stencil shadows).
    if (p.hasModvols && p.modOpCount > 0 && p.modVertCount > 0) {
      rpass.setVertexBuffer(0, this._modVtxBuf);
      const mops = p.modOps;
      let parityDirty = false;
      for (let i = 0; i < p.modOpCount; i++) {
        const b = i * 3;
        const firstV = mops[b];
        const countV = mops[b + 1];
        const mode = mops[b + 2];
        const kind = mode & 3;
        const cull = (mode >> 2) & 3;
        if (kind === 0) {
          if (countV > 0) {
            rpass.setPipeline(this._getModParityPipe(cull));
            rpass.setStencilReference(0x01);
            rpass.setBindGroup(0, this._bgDynParams, [0]);
            rpass.draw(countV, 1, firstV, 0);
            parityDirty = true;
          }
        } else if (kind === 1 || kind === 2) {
          const inclusion = kind === 1;
          let remFirst = firstV;
          let remCount = countV;
          if (parityDirty) {
            if (remCount >= 3) {
              rpass.setPipeline(this._getModParityPipe(cull));
              rpass.setStencilReference(0x01);
              rpass.setBindGroup(0, this._bgDynParams, [0]);
              rpass.draw(3, 1, remFirst, 0);
              remFirst += 3;
              remCount -= 3;
            }
            rpass.setPipeline(inclusion ? this._modIncPipe : this._modExcPipe);
            rpass.setStencilReference(inclusion ? 0x02 : 0x01);
            rpass.setBindGroup(0, this._bgDynParams, [0]);
            rpass.draw(3, 1, 0, 0);
            parityDirty = false;
          }
          if (remCount > 0) {
            rpass.setPipeline(this._getModDirectPipe(cull, inclusion));
            rpass.setStencilReference(inclusion ? 0x02 : 0x00);
            rpass.setBindGroup(0, this._bgDynParams, [0]);
            rpass.draw(remCount, 1, remFirst, 0);
          }
        }
      }

      if (p.simpleShadow) {
        rpass.setPipeline(this._cheapShadowPipe);
        rpass.setStencilReference(0x06);
        rpass.setBindGroup(0, this._bgDynParams, [0]);
        rpass.draw(3, 1, 0, 0);
      } else if (hasGeom) {
        rpass.setVertexBuffer(0, this._vtxBuf);
        rpass.setIndexBuffer(this._idxBuf, "uint32");
        drawPassOps(PASS_OPAQUE_TWO_VOL, "two_vol");
      }

      if (hasGeom && hasTranslucent && !useOit) {
        rpass.setVertexBuffer(0, this._vtxBuf);
        rpass.setIndexBuffer(this._idxBuf, "uint32");
      }
    }

    // 5a. Translucent (List 2) hardware-blended path inside main pass when OIT is off.
    if (hasTranslucent && !useOit) {
      drawPassOps(PASS_TRANSLUCENT, "blend");
    }

    rpass.end();

    // 5b. Translucent (List 2) per-pixel OIT capture pass sampling stored depth texture
    // for exact hardware-independent early-Z rejection before atomic linked-list insertion.
    if (useOit && hasGeom) {
      const oitPass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view: this._colorView,
            loadOp: "load",
            storeOp: "store",
          },
        ],
      });
      oitPass.setViewport(0, 0, outW, outH, 0, 1);
      oitPass.setScissorRect(
        Math.min(p.scissorX, outW - 1),
        Math.min(p.scissorY, outH - 1),
        Math.max(1, Math.min(p.scissorW, outW - Math.min(p.scissorX, outW - 1))),
        Math.max(1, Math.min(p.scissorH, outH - Math.min(p.scissorY, outH - 1))),
      );
      oitPass.setVertexBuffer(0, this._vtxBuf);
      oitPass.setIndexBuffer(this._idxBuf, "uint32");
      for (let i = 0; i < p.drawOpCount; i++) {
        const base = i * 9;
        if (ops[base] !== PASS_TRANSLUCENT) continue;
        const firstIdx = ops[base + 1];
        const idxCount = ops[base + 2];
        if (idxCount === 0) continue;
        const texSlot = ops[base + 3];
        const state = ops[base + 7];
        const depthMode = state & 7;
        if (depthMode === 0) continue;
        const cullMode = (state >> 4) & 3;
        const bilinear = ((state >> 6) & 1) !== 0;
        oitPass.setPipeline(this._getOitCapPipe(cullMode));
        if (texSlot !== 0xffffffff && texSlot < MAX_TEX_SLOTS) {
          const entry = this._texSlots[texSlot];
          oitPass.setBindGroup(0, entry ? (bilinear ? entry.bgLin : entry.bgNear) : this._dummyBg);
        } else {
          oitPass.setBindGroup(0, this._dummyBg);
        }
        oitPass.setBindGroup(1, this._bgDynParams, [(i + 1) * UNIFORM_STRIDE]);
        oitPass.setBindGroup(2, this._bgOitCap);
        oitPass.drawIndexed(idxCount, 1, firstIdx, 0, 0);
      }
      oitPass.end();
    }

    // 6. Per-pixel OIT compute resolve.
    if (useOit) {
      device.queue.writeBuffer(
        this._oitResUniform,
        0,
        new Uint32Array([outW, outH, p.autosort ? 1 : 0, 0]),
      );
      const cpass = encoder.beginComputePass();
      cpass.setPipeline(this._oitResPipe);
      cpass.setBindGroup(0, this._bgOitRes);
      cpass.dispatchWorkgroups(Math.ceil(outW / 16), Math.ceil(outH / 16));
      cpass.end();
    }

    // 7. Optional FXAA compute pass.
    let presentBg = useOit ? this._bgPresentOit : this._bgPresentColor;
    if (p.fxaa) {
      device.queue.writeBuffer(this._fxaaUniform, 0, new Uint32Array([outW, outH, 0, 0]));
      const cpass = encoder.beginComputePass();
      cpass.setPipeline(this._fxaaPipe);
      cpass.setBindGroup(0, useOit ? this._bgFxaaOit : this._bgFxaaColor);
      cpass.dispatchWorkgroups(Math.ceil(outW / 16), Math.ceil(outH / 16));
      cpass.end();
      presentBg = this._bgPresentFxaa;
    }

    // 8. Present to canvas swapchain (plus optional VMU LCD overlay).
    this._presentBg(encoder, presentBg, p, outW, outH);
    device.queue.submit([encoder.finish()]);

    return {
      outWidth: outW,
      outHeight: outH,
      scale: p.scale,
      summary: `${p.drawOpCount} draws, ${p.indexCount / 3 | 0} tris, ${p.scale}x${useOit ? " OIT" : ""}`,
    };
  }

  destroy() {
    this._resetTexCache();
    this._dummyTex.destroy();
    this._fogBuf.destroy();
    this._drawUniformBuf.destroy();
    this._vtxBuf.destroy();
    this._idxBuf.destroy();
    this._modVtxBuf.destroy();
    this._oitClearUniform.destroy();
    this._oitResUniform.destroy();
    this._fxaaUniform.destroy();
    if (this._colorTex) this._colorTex.destroy();
    if (this._depthTex) this._depthTex.destroy();
    if (this._oitOutTex) this._oitOutTex.destroy();
    if (this._fxaaTex) this._fxaaTex.destroy();
    if (this._oitCtrBuf) this._oitCtrBuf.destroy();
    if (this._oitHeadsBuf) this._oitHeadsBuf.destroy();
    if (this._oitNodesBuf) this._oitNodesBuf.destroy();
    if (this._tex2d) this._tex2d.destroy();
    if (this._vmuVtxBuf) this._vmuVtxBuf.destroy();
    if (this._vmuTex) this._vmuTex.destroy();
  }
}

// ---------------------------------------------------------------------------
// WebGL2 GLSL ES 3.00 Fallback PowerVR2 Renderer
// ---------------------------------------------------------------------------

const GLSL_PVR_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec4 a_pos_z;
layout(location = 1) in vec4 a_uv;
layout(location = 2) in vec4 a_base0;
layout(location = 3) in vec4 a_off0;
layout(location = 4) in vec4 a_base1;
layout(location = 5) in vec4 a_off1;

uniform vec4 u_vp_fog;
uniform uvec4 u_flags;
uniform int u_z_zero_to_one;

out vec2 v_uv;
out vec4 v_base;
out vec4 v_off;
flat out vec4 v_base_flat;
flat out vec4 v_off_flat;

float encode_gl_z(float z01) {
  if (z01 <= 0.0) return -1.0;
  float u = clamp((log2(max(z01, 1e-30)) + 100.0) * 0.01, 0.0, 1.0);
  return u * 2.0 - 1.0;
}

void main() {
  bool use_vol1 = (u_flags.x & (1u << 19u)) != 0u;
  v_uv = use_vol1 ? a_uv.zw : a_uv.xy;
  vec4 base_c = use_vol1 ? a_base1 : a_base0;
  vec4 off_c = use_vol1 ? a_off1 : a_off0;
  v_base = base_c;
  v_off = off_c;
  v_base_flat = base_c;
  v_off_flat = off_c;

  float inv_w = max(a_pos_z.z, 1e-7);
  float ndc_x = (a_pos_z.x / u_vp_fog.x) * 2.0 - 1.0;
  float ndc_y = 1.0 - (a_pos_z.y / u_vp_fog.y) * 2.0;
  float ndc_z = (u_z_zero_to_one != 0) ? a_pos_z.w : encode_gl_z(a_pos_z.w);
  float w_clip = 1.0 / inv_w;
  gl_Position = vec4(ndc_x * w_clip, ndc_y * w_clip, ndc_z * w_clip, w_clip);
}
`;

const GLSL_PVR_FRAG = `#version 300 es
precision highp float;
precision highp int;

uniform sampler2D u_tex;
layout(std140) uniform FogTableUbo {
  uvec4 entries[32];
} u_fog;

uniform vec4 u_vp_fog;
uniform vec4 u_fog_ram;
uniform vec4 u_fog_vert;
uniform vec4 u_clamp_min;
uniform vec4 u_clamp_max;
uniform uvec4 u_flags;
uniform float u_fb_h_scaled;

in vec2 v_uv;
in vec4 v_base;
in vec4 v_off;
flat in vec4 v_base_flat;
flat in vec4 v_off_flat;

out vec4 out_color;

uint read_fog_entry(uint idx) {
  uvec4 v = u_fog.entries[idx >> 2u];
  uint lane = idx & 3u;
  if (lane == 0u) return v.x;
  if (lane == 1u) return v.y;
  if (lane == 2u) return v.z;
  return v.w;
}

float eval_fog_table(float inv_w, float density) {
  float scaled = inv_w * density;
  if (!(scaled > 1.0)) {
    uint e = read_fog_entry(0u);
    return float((e >> 8u) & 0xFFu) / 255.0;
  }
  if (scaled >= 256.0) {
    uint e = read_fog_entry(127u);
    return float(e & 0xFFu) / 255.0;
  }
  uint bits = floatBitsToUint(scaled);
  uint exp_v = min(((bits >> 23u) & 0xFFu) - 127u, 7u);
  uint mant_hi = (bits >> 19u) & 0xFu;
  float frac = float((bits >> 11u) & 0xFFu) / 256.0;
  uint idx = min((exp_v << 4u) | mant_hi, 127u);
  uint e = read_fog_entry(idx);
  float upper = float((e >> 8u) & 0xFFu);
  float lower = float(e & 0xFFu);
  return mix(upper, lower, frac) / 255.0;
}

float wrap_uv_axis(float c, bool clamp_mode, bool flip_mode) {
  if (clamp_mode) return clamp(c, 0.0, 1.0);
  if (flip_mode) {
    float fl = floor(c);
    int period = int(fl);
    float frac = c - fl;
    return ((period & 1) != 0) ? (1.0 - frac) : frac;
  }
  return fract(c);
}

void main() {
  uint f = u_flags.x;
  uint clip_mode = (f >> 17u) & 3u;
  if (clip_mode >= 2u) {
    float frag_y = u_fb_h_scaled - gl_FragCoord.y;
    uvec2 tile = uvec2(floor(vec2(gl_FragCoord.x, frag_y) / (32.0 * u_fog_vert.w)));
    uint min_x = u_flags.y & 0xFFu;
    uint min_y = (u_flags.y >> 8u) & 0xFFu;
    uint max_x = (u_flags.y >> 16u) & 0xFFu;
    uint max_y = (u_flags.y >> 24u) & 0xFFu;
    bool inside = (tile.x >= min_x && tile.x <= max_x && tile.y >= min_y && tile.y <= max_y);
    if ((clip_mode == 2u && !inside) || (clip_mode == 3u && inside)) {
      discard;
    }
  }

  bool flat_shade = (f & (1u << 12u)) != 0u;
  vec4 base = flat_shade ? v_base_flat : v_base;
  vec4 off_c = flat_shade ? v_off_flat : v_off;
  if ((f & (1u << 2u)) == 0u) {
    base.a = 1.0;
  }

  vec4 col;
  if ((f & 1u) != 0u) {
    vec2 uv = vec2(
      wrap_uv_axis(v_uv.x, (f & (1u << 8u)) != 0u, (f & (1u << 6u)) != 0u),
      wrap_uv_axis(v_uv.y, (f & (1u << 9u)) != 0u, (f & (1u << 7u)) != 0u)
    );
    vec4 t = texture(u_tex, uv);
    if ((f & (1u << 3u)) != 0u) {
      t.a = 1.0;
    }
    uint shad = (f >> 13u) & 3u;
    if (shad == 0u) {
      col = t;
    } else if (shad == 1u) {
      col = vec4(t.rgb * base.rgb, t.a);
    } else if (shad == 2u) {
      col = vec4(mix(base.rgb, t.rgb, t.a), base.a);
    } else {
      col = t * base;
    }
    if ((f & (1u << 1u)) != 0u) {
      col.rgb = clamp(col.rgb + off_c.rgb, 0.0, 1.0);
    }
  } else {
    col = base;
  }

  if ((f & (1u << 4u)) != 0u) {
    col = clamp(col, u_clamp_min, u_clamp_max);
  }

  // gl_FragCoord.w == 1.0 / clip.w == exact screen-linear 1/W.
  float inv_w = gl_FragCoord.w;
  uint fog_mode = (f >> 15u) & 3u;
  if (fog_mode == 0u) {
    float fog = clamp(eval_fog_table(inv_w, u_vp_fog.z), 0.0, 1.0);
    col.rgb = mix(col.rgb, u_fog_ram.rgb, fog);
  } else if (fog_mode == 1u) {
    float fog = clamp(off_c.a, 0.0, 1.0);
    col.rgb = mix(col.rgb, u_fog_vert.rgb, fog);
  } else if (fog_mode == 3u) {
    float fog = clamp(eval_fog_table(inv_w, u_vp_fog.z), 0.0, 1.0);
    col = vec4(u_fog_ram.rgb, fog);
  }

  if ((f & (1u << 5u)) != 0u) {
    uint alpha_u8 = uint(clamp(col.a, 0.0, 1.0) * 255.0 + 0.5);
    uint ref_u8 = uint(clamp(u_vp_fog.w, 0.0, 1.0) * 255.0 + 0.5);
    if (alpha_u8 < ref_u8) {
      discard;
    }
  }
  // When presort translucent depth writes are active (bit 21), discard exact no-op
  // alpha == 0 fragments so transparent text/UI padding never punches depth holes.
  if ((f & (1u << 21u)) != 0u && col.a <= 0.0) {
    discard;
  }

  out_color = clamp(col, 0.0, 1.0);
}
`;

const GLSL_MODVOL_VERT = `#version 300 es
precision highp float;
layout(location = 0) in vec3 a_pos;
uniform vec2 u_vp;
uniform int u_z_zero_to_one;
float encode_gl_z(float z01) {
  if (z01 <= 0.0) return -1.0;
  float u = clamp((log2(max(z01, 1e-30)) + 100.0) * 0.01, 0.0, 1.0);
  return u * 2.0 - 1.0;
}
void main() {
  float ndc_x = (a_pos.x / u_vp.x) * 2.0 - 1.0;
  float ndc_y = 1.0 - (a_pos.y / u_vp.y) * 2.0;
  float ndc_z = (u_z_zero_to_one != 0) ? a_pos.z : encode_gl_z(a_pos.z);
  gl_Position = vec4(ndc_x, ndc_y, ndc_z, 1.0);
}
`;

const GLSL_FULLSCREEN_VERT = `#version 300 es
precision highp float;
out vec2 v_uv;
void main() {
  float x = float(int(gl_VertexID & 1) * 4 - 1);
  float y = float(int((gl_VertexID >> 1) & 1) * 4 - 1);
  gl_Position = vec4(x, y, 0.0, 1.0);
  v_uv = vec2(x * 0.5 + 0.5, y * 0.5 + 0.5);
}
`;

const GLSL_SHADOW_FRAG = `#version 300 es
precision highp float;
uniform float u_shadow_scale;
out vec4 out_color;
void main() {
  out_color = vec4(u_shadow_scale, u_shadow_scale, u_shadow_scale, 1.0);
}
`;

const GLSL_PRESENT_FRAG = `#version 300 es
precision highp float;
uniform sampler2D u_tex;
uniform int u_flip_y;
in vec2 v_uv;
out vec4 out_color;
void main() {
  vec2 uv = u_flip_y != 0 ? vec2(v_uv.x, 1.0 - v_uv.y) : v_uv;
  out_color = vec4(texture(u_tex, uv).rgb, 1.0);
}
`;

const GLSL_VMU_VERT = `#version 300 es
precision highp float;
layout(location = 0) in vec4 a_pos_uv;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos_uv.xy, 0.0, 1.0);
  v_uv = a_pos_uv.zw;
}
`;

const GLSL_VMU_FRAG = `#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 out_color;
void main() {
  out_color = texture(u_tex, v_uv);
}
`;

function compileGlProgram(gl, vsSrc, fsSrc) {
  const vs = gl.createShader(gl.VERTEX_SHADER);
  gl.shaderSource(vs, vsSrc);
  gl.compileShader(vs);
  if (!gl.getShaderParameter(vs, gl.COMPILE_STATUS)) {
    throw new Error(`WebGL2 VS compile failed: ${gl.getShaderInfoLog(vs)}`);
  }
  const fs = gl.createShader(gl.FRAGMENT_SHADER);
  gl.shaderSource(fs, fsSrc);
  gl.compileShader(fs);
  if (!gl.getShaderParameter(fs, gl.COMPILE_STATUS)) {
    throw new Error(`WebGL2 FS compile failed: ${gl.getShaderInfoLog(fs)}`);
  }
  const prog = gl.createProgram();
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    throw new Error(`WebGL2 program link failed: ${gl.getProgramInfoLog(prog)}`);
  }
  return prog;
}

function glDepthFunc(gl, mode) {
  switch (mode & 7) {
    case 0: return gl.NEVER;
    case 1: return gl.LESS;
    case 2: return gl.EQUAL;
    case 3: return gl.LEQUAL;
    case 4: return gl.GREATER;
    case 5: return gl.NOTEQUAL;
    case 6: return gl.GEQUAL;
    default: return gl.ALWAYS;
  }
}

function glBlendFactor(gl, factor, isSrc) {
  switch (factor & 7) {
    case 0: return gl.ZERO;
    case 1: return gl.ONE;
    case 2: return isSrc ? gl.DST_COLOR : gl.SRC_COLOR;
    case 3: return isSrc ? gl.ONE_MINUS_DST_COLOR : gl.ONE_MINUS_SRC_COLOR;
    case 4: return gl.SRC_ALPHA;
    case 5: return gl.ONE_MINUS_SRC_ALPHA;
    case 6: return gl.DST_ALPHA;
    default: return gl.ONE_MINUS_DST_ALPHA;
  }
}

function applyGlCull(gl, cullMode) {
  const m = cullMode & 3;
  if (m === 2) {
    gl.enable(gl.CULL_FACE);
    gl.cullFace(gl.BACK);
  } else if (m === 3) {
    gl.enable(gl.CULL_FACE);
    gl.cullFace(gl.FRONT);
  } else {
    gl.disable(gl.CULL_FACE);
  }
}

export class WebGl2Pvr2Renderer {
  constructor({ gl, canvas }) {
    this._gl = gl;
    this._canvas = canvas;
    this._anisoExt =
      gl.getExtension("EXT_texture_filter_anisotropic") ||
      gl.getExtension("WEBKIT_EXT_texture_filter_anisotropic");
    this._maxAniso = this._anisoExt
      ? gl.getParameter(this._anisoExt.MAX_TEXTURE_MAX_ANISOTROPY_EXT)
      : 1;
    // Enable [0, 1] clip-space depth when available for exact PowerVR2 1/W precision
    // on distant skyboxes and hardware stencil shadow volumes.
    this._clipControlExt = gl.getExtension("EXT_clip_control");
    this._zZeroToOne = 0;
    if (this._clipControlExt) {
      this._clipControlExt.clipControlEXT(
        this._clipControlExt.LOWER_LEFT_EXT,
        this._clipControlExt.ZERO_TO_ONE_EXT,
      );
      this._zZeroToOne = 1;
    }

    this._pvrProg = compileGlProgram(gl, GLSL_PVR_VERT, GLSL_PVR_FRAG);
    this._modProg = compileGlProgram(gl, GLSL_MODVOL_VERT, GLSL_SHADOW_FRAG);
    this._shadowProg = compileGlProgram(gl, GLSL_FULLSCREEN_VERT, GLSL_SHADOW_FRAG);
    this._presentProg = compileGlProgram(gl, GLSL_FULLSCREEN_VERT, GLSL_PRESENT_FRAG);
    this._vmuProg = compileGlProgram(gl, GLSL_VMU_VERT, GLSL_VMU_FRAG);

    const fogBlockIdx = gl.getUniformBlockIndex(this._pvrProg, "FogTableUbo");
    gl.uniformBlockBinding(this._pvrProg, fogBlockIdx, 0);

    this._uPvrTex = gl.getUniformLocation(this._pvrProg, "u_tex");
    this._uPvrVpFog = gl.getUniformLocation(this._pvrProg, "u_vp_fog");
    this._uPvrFogRam = gl.getUniformLocation(this._pvrProg, "u_fog_ram");
    this._uPvrFogVert = gl.getUniformLocation(this._pvrProg, "u_fog_vert");
    this._uPvrClampMin = gl.getUniformLocation(this._pvrProg, "u_clamp_min");
    this._uPvrClampMax = gl.getUniformLocation(this._pvrProg, "u_clamp_max");
    this._uPvrFlags = gl.getUniformLocation(this._pvrProg, "u_flags");
    this._uPvrFbH = gl.getUniformLocation(this._pvrProg, "u_fb_h_scaled");
    this._uPvrZ01 = gl.getUniformLocation(this._pvrProg, "u_z_zero_to_one");

    this._uModVp = gl.getUniformLocation(this._modProg, "u_vp");
    this._uModZ01 = gl.getUniformLocation(this._modProg, "u_z_zero_to_one");
    this._uShadowScale = gl.getUniformLocation(this._shadowProg, "u_shadow_scale");
    this._uPresentTex = gl.getUniformLocation(this._presentProg, "u_tex");
    this._uPresentFlipY = gl.getUniformLocation(this._presentProg, "u_flip_y");
    this._uVmuTex = gl.getUniformLocation(this._vmuProg, "u_tex");

    this._fogUbo = gl.createBuffer();
    gl.bindBuffer(gl.UNIFORM_BUFFER, this._fogUbo);
    gl.bufferData(gl.UNIFORM_BUFFER, PVR2_FOG_TABLE_BYTES, gl.DYNAMIC_DRAW);
    gl.bindBufferBase(gl.UNIFORM_BUFFER, 0, this._fogUbo);

    // PVR vertex VAO + VBO + EBO.
    this._pvrVao = gl.createVertexArray();
    this._vtxBuf = gl.createBuffer();
    this._idxBuf = gl.createBuffer();
    gl.bindVertexArray(this._pvrVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vtxBuf);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._idxBuf);
    for (let loc = 0; loc < 6; loc++) {
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, 4, gl.FLOAT, false, PVR2_VERTEX_BYTES, loc * 16);
    }

    // Modifier volume VAO + VBO.
    this._modVao = gl.createVertexArray();
    this._modVtxBuf = gl.createBuffer();
    gl.bindVertexArray(this._modVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._modVtxBuf);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 12, 0);

    this._emptyVao = gl.createVertexArray();
    this._vmuVao = gl.createVertexArray();
    this._vmuVtxBuf = gl.createBuffer();
    gl.bindVertexArray(this._vmuVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vmuVtxBuf);
    gl.bufferData(gl.ARRAY_BUFFER, 4 * 6 * 16, gl.DYNAMIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 4, gl.FLOAT, false, 16, 0);
    gl.bindVertexArray(null);

    this._vmuTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._vmuTex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this._vmuTexW = 0;

    // Reusable index scratch buffers for flat-vertex un-rotation and per-triangle
    // translucent autosort painter's ordering on WebGL2.
    this._idxScratch = new Uint32Array(0);
    this._transIdxBuf = gl.createBuffer();
    this._transIdxScratch = new Uint32Array(0);
    this._transZ = new Float32Array(0);
    this._transOp = new Int32Array(0);
    this._transStart = new Int32Array(0);
    this._transOrder = new Int32Array(0);

    // 1x1 white dummy texture.
    this._dummyTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._dummyTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([255, 255, 255, 255]));
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);

    this._tex2d = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._tex2d);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this._tex2dW = 0;
    this._tex2dH = 0;

    this._texSlots = new Array(MAX_TEX_SLOTS).fill(null);

    this._fbo = null;
    this._colorTex = null;
    this._depthRbo = null;
    this._targetW = 0;
    this._targetH = 0;
  }

  _resetTexCache() {
    const gl = this._gl;
    for (let i = 0; i < MAX_TEX_SLOTS; i++) {
      if (this._texSlots[i]) {
        gl.deleteTexture(this._texSlots[i].tex);
        this._texSlots[i] = null;
      }
    }
  }

  _ensureTargets(w, h) {
    if (w === this._targetW && h === this._targetH && this._fbo) return;
    const gl = this._gl;
    if (this._fbo) gl.deleteFramebuffer(this._fbo);
    if (this._colorTex) gl.deleteTexture(this._colorTex);
    if (this._depthRbo) gl.deleteRenderbuffer(this._depthRbo);

    this._targetW = w;
    this._targetH = h;
    this._colorTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this._colorTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);

    this._depthRbo = gl.createRenderbuffer();
    gl.bindRenderbuffer(gl.RENDERBUFFER, this._depthRbo);
    gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH32F_STENCIL8, w, h);

    this._fbo = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._colorTex, 0);
    gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_STENCIL_ATTACHMENT, gl.RENDERBUFFER, this._depthRbo);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  }

  _uploadTextures(uploads) {
    const gl = this._gl;
    for (const u of uploads) {
      if (u.slot >= MAX_TEX_SLOTS || u.width === 0 || u.height === 0) continue;
      let entry = this._texSlots[u.slot];
      if (!entry) {
        const tex = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, tex);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
        entry = { tex, width: 0, height: 0 };
        this._texSlots[u.slot] = entry;
      } else {
        gl.bindTexture(gl.TEXTURE_2D, entry.tex);
      }
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      if (entry.width !== u.width || entry.height !== u.height) {
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, u.width, u.height, 0, gl.RGBA, gl.UNSIGNED_BYTE, u.rgba);
        entry.width = u.width;
        entry.height = u.height;
      } else {
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, u.width, u.height, gl.RGBA, gl.UNSIGNED_BYTE, u.rgba);
      }
    }
  }

  _drawVmuOverlay(p, outW, outH) {
    if (!p.vmuMode || !p.vmuLcds || p.vmuLcds.length === 0) return;
    const rects = computeVmuRects(outW, outH, p.vmuMode, p.vmuLcds.length);
    if (rects.length === 0) return;
    const strip = buildVmuOverlayStrip(p.vmuLcds);
    const gl = this._gl;

    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this._vmuTex);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
    if (this._vmuTexW !== strip.width) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, strip.width, strip.height, 0, gl.RGBA, gl.UNSIGNED_BYTE, strip.rgba);
      this._vmuTexW = strip.width;
    } else {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, strip.width, strip.height, gl.RGBA, gl.UNSIGNED_BYTE, strip.rgba);
    }

    const verts = new Float32Array(rects.length * 6 * 4);
    let o = 0;
    for (const r of rects) {
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y0; verts[o++] = r.u1; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y0; verts[o++] = r.u0; verts[o++] = 0.0;
      verts[o++] = r.x1; verts[o++] = r.y1; verts[o++] = r.u1; verts[o++] = 1.0;
      verts[o++] = r.x0; verts[o++] = r.y1; verts[o++] = r.u0; verts[o++] = 1.0;
    }

    gl.enable(gl.BLEND);
    gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ZERO, gl.ONE);
    gl.blendEquation(gl.FUNC_ADD);
    gl.useProgram(this._vmuProg);
    gl.uniform1i(this._uVmuTex, 0);
    gl.bindVertexArray(this._vmuVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this._vmuVtxBuf);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, verts);
    gl.drawArrays(gl.TRIANGLES, 0, rects.length * 6);
    gl.disable(gl.BLEND);
  }

  resize() {}

  present(packet) {
    const packetBytes = packet?.bytes ?? packet;
    const p = parsePvr2Packet(packetBytes);
    const gl = this._gl;

    if (p.resetTexCache) {
      this._resetTexCache();
    }

    if (p.has2d) {
      const w = p.fb2dW;
      const h = p.fb2dH;
      if (this._canvas.width !== w || this._canvas.height !== h) {
        this._canvas.width = w;
        this._canvas.height = h;
      }
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.disable(gl.SCISSOR_TEST);
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.STENCIL_TEST);
      gl.disable(gl.BLEND);
      gl.disable(gl.CULL_FACE);
      gl.colorMask(true, true, true, true);
      gl.viewport(0, 0, w, h);

      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._tex2d);
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
      if (this._tex2dW !== w || this._tex2dH !== h) {
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, p.fb2dRgba);
        this._tex2dW = w;
        this._tex2dH = h;
      } else {
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, p.fb2dRgba);
      }

      gl.useProgram(this._presentProg);
      gl.uniform1i(this._uPresentTex, 0);
      gl.uniform1i(this._uPresentFlipY, 1);
      gl.bindVertexArray(this._emptyVao);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      this._drawVmuOverlay(p, w, h);
      return { outWidth: w, outHeight: h, scale: 1, summary: `2D ${w}x${h}` };
    }

    const outW = p.scaledW;
    const outH = p.scaledH;
    if (this._canvas.width !== outW || this._canvas.height !== outH) {
      this._canvas.width = outW;
      this._canvas.height = outH;
    }

    this._ensureTargets(outW, outH);
    if (p.texUploads.length > 0) {
      this._uploadTextures(p.texUploads);
    }

    gl.bindVertexArray(null);
    gl.bindBuffer(gl.UNIFORM_BUFFER, this._fogUbo);
    gl.bufferSubData(gl.UNIFORM_BUFFER, 0, p.fogTable);

    if (p.verts && p.verts.byteLength > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this._vtxBuf);
      gl.bufferData(gl.ARRAY_BUFFER, p.verts, gl.STREAM_DRAW);
    }
    if (p.indices && p.indices.byteLength > 0) {
      // Un-rotate flat-shaded triangle indices (v2, v0, v1) -> (v0, v1, v2) so WebGL2's
      // last-vertex provoking convention reads v2 (matching PowerVR2 and WebGPU).
      const idxCount = p.indexCount;
      if (this._idxScratch.length < idxCount) {
        this._idxScratch = new Uint32Array(nextPow2(idxCount));
      }
      const srcIdx = new Uint32Array(p.indices.buffer, p.indices.byteOffset, idxCount);
      this._idxScratch.set(srcIdx);
      const opsArr = p.drawOps;
      for (let i = 0; i < p.drawOpCount; i++) {
        const b = i * 9;
        const passId = opsArr[b];
        if (passId === PASS_OPAQUE_TWO_VOL) continue;
        if ((opsArr[b + 4] & (1 << 12)) === 0) continue;
        const start = opsArr[b + 1];
        const end = Math.min(start + opsArr[b + 2], idxCount);
        for (let k = start; k + 2 < end; k += 3) {
          const v2 = this._idxScratch[k];
          this._idxScratch[k] = this._idxScratch[k + 1];
          this._idxScratch[k + 1] = this._idxScratch[k + 2];
          this._idxScratch[k + 2] = v2;
        }
      }
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._idxBuf);
      gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, this._idxScratch.subarray(0, idxCount), gl.STREAM_DRAW);
    }
    if (p.modVerts && p.modVerts.byteLength > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this._modVtxBuf);
      gl.bufferData(gl.ARRAY_BUFFER, p.modVerts, gl.STREAM_DRAW);
    }

    gl.bindFramebuffer(gl.FRAMEBUFFER, this._fbo);
    gl.viewport(0, 0, outW, outH);
    gl.disable(gl.SCISSOR_TEST);
    gl.colorMask(true, true, true, true);
    gl.depthMask(true);
    gl.stencilMask(0xff);
    gl.clearColor(p.clearColor[0], p.clearColor[1], p.clearColor[2], p.clearColor[3]);
    const clearZ = this._zZeroToOne
      ? p.bgDepthNdc
      : p.bgDepthNdc <= 0.0
        ? 0.0
        : Math.max(0.0, Math.min(1.0, (Math.log2(Math.max(p.bgDepthNdc, 1e-30)) + 100.0) * 0.01 - 2e-7));
    gl.clearDepth(clearZ);
    gl.clearStencil(0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT | gl.STENCIL_BUFFER_BIT);

    // WebGL2 scissor Y is bottom-up.
    const scX = Math.min(p.scissorX, outW - 1);
    const scYTop = Math.min(p.scissorY, outH - 1);
    const scW = Math.max(1, Math.min(p.scissorW, outW - scX));
    const scH = Math.max(1, Math.min(p.scissorH, outH - scYTop));
    gl.enable(gl.SCISSOR_TEST);
    gl.scissor(scX, Math.max(0, outH - (scYTop + scH)), scW, scH);

    gl.frontFace(gl.CW);
    gl.useProgram(this._pvrProg);
    gl.uniform1i(this._uPvrTex, 0);
    gl.uniform4f(this._uPvrVpFog, p.baseW, p.baseH, p.fogDensity, p.ptAlphaRef);
    gl.uniform4f(this._uPvrFogRam, p.fogColRam[0], p.fogColRam[1], p.fogColRam[2], p.shadowScale);
    gl.uniform4f(this._uPvrFogVert, p.fogColVert[0], p.fogColVert[1], p.fogColVert[2], p.effScaleX);
    gl.uniform4f(this._uPvrClampMin, p.fogClampMin[0], p.fogClampMin[1], p.fogClampMin[2], p.fogClampMin[3]);
    gl.uniform4f(this._uPvrClampMax, p.fogClampMax[0], p.fogClampMax[1], p.fogClampMax[2], p.fogClampMax[3]);
    gl.uniform1f(this._uPvrFbH, outH);
    gl.uniform1i(this._uPvrZ01, this._zZeroToOne);

    const aniso = Math.min(p.anisotropy, this._maxAniso);
    const ops = p.drawOps;
    const hasGeom = p.vertCount > 0 && p.indexCount > 0;

    const bindTex = (texSlot, bilinear) => {
      gl.activeTexture(gl.TEXTURE0);
      const entry = texSlot !== 0xffffffff && texSlot < MAX_TEX_SLOTS ? this._texSlots[texSlot] : null;
      const tex = entry ? entry.tex : this._dummyTex;
      gl.bindTexture(gl.TEXTURE_2D, tex);
      const filt = bilinear ? gl.LINEAR : gl.NEAREST;
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filt);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filt);
      if (this._anisoExt && entry) {
        gl.texParameterf(gl.TEXTURE_2D, this._anisoExt.TEXTURE_MAX_ANISOTROPY_EXT, bilinear ? aniso : 1);
      }
    };

    const drawOneOp = (i, mode, overrideFirst = -1, overrideCount = -1) => {
      const base = i * 9;
      const firstIdx = overrideFirst >= 0 ? overrideFirst : ops[base + 1];
      const idxCount = overrideCount >= 0 ? overrideCount : ops[base + 2];
      if (idxCount === 0) return;
      const texSlot = ops[base + 3];
      let flagsX = ops[base + 4];
      const userClip = ops[base + 5];
      const oitMeta = ops[base + 6];
      const state = ops[base + 7];
      const depthMode = state & 7;
      const depthWrite = ((state >> 3) & 1) !== 0;
      const cullMode = (state >> 4) & 3;
      const bilinear = ((state >> 6) & 1) !== 0;
      const shadowAff = ((state >> 7) & 1) !== 0;

      if (mode === "bg") {
        gl.disable(gl.BLEND);
        gl.enable(gl.DEPTH_TEST);
        gl.depthFunc(gl.ALWAYS);
        gl.depthMask(false);
        gl.disable(gl.CULL_FACE);
        gl.enable(gl.STENCIL_TEST);
        gl.stencilFunc(gl.ALWAYS, 0x00, 0xff);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
        gl.stencilMask(0x04);
      } else if (mode === "opaque") {
        gl.disable(gl.BLEND);
        gl.enable(gl.DEPTH_TEST);
        gl.depthFunc(glDepthFunc(gl, depthMode));
        gl.depthMask(depthWrite);
        applyGlCull(gl, cullMode);
        gl.enable(gl.STENCIL_TEST);
        gl.stencilFunc(gl.ALWAYS, shadowAff ? 0x04 : 0x00, 0xff);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
        gl.stencilMask(0x04);
      } else if (mode === "two_vol") {
        gl.disable(gl.BLEND);
        gl.enable(gl.DEPTH_TEST);
        gl.depthFunc(gl.EQUAL);
        gl.depthMask(false);
        applyGlCull(gl, cullMode);
        gl.enable(gl.STENCIL_TEST);
        gl.stencilFunc(gl.EQUAL, 0x02, 0x02);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.KEEP);
        gl.stencilMask(0x00);
      } else if (mode === "blend") {
        if (depthMode === 0) return;
        gl.enable(gl.BLEND);
        const srcCode = oitMeta & 7;
        const dstCode = (oitMeta >> 3) & 7;
        const sf = glBlendFactor(gl, srcCode, true);
        const df = glBlendFactor(gl, dstCode, false);
        gl.blendFunc(sf, df);
        gl.blendEquation(gl.FUNC_ADD);
        gl.enable(gl.DEPTH_TEST);
        if (p.autosort) {
          // PowerVR2 autosorted translucency tests >= opaque Z and never writes depth.
          gl.depthFunc(gl.GEQUAL);
          gl.depthMask(false);
        } else {
          gl.depthFunc(glDepthFunc(gl, depthMode));
          gl.depthMask(depthWrite);
          if (depthWrite && srcCode === 4 && (dstCode === 5 || dstCode === 1)) {
            flagsX |= 1 << 21;
          }
        }
        applyGlCull(gl, cullMode);
        gl.disable(gl.STENCIL_TEST);
      }

      bindTex(texSlot, bilinear);
      gl.uniform4ui(this._uPvrFlags, flagsX >>> 0, userClip, oitMeta, 0);
      gl.drawElements(gl.TRIANGLES, idxCount, gl.UNSIGNED_INT, firstIdx * 4);
    };

    const drawPass = (targetPass, mode) => {
      if (!hasGeom) return;
      gl.useProgram(this._pvrProg);
      gl.bindVertexArray(this._pvrVao);
      gl.colorMask(true, true, true, true);
      if (mode === "blend" && p.autosort && p.verts) {
        // Per-triangle back-to-front painter's sort by ascending centroid 1/W
        // (stable on ties, preserving submission order). Consecutive sorted
        // triangles belonging to the same draw op are coalesced into one draw call.
        const vertsF32 = new Float32Array(p.verts.buffer, p.verts.byteOffset, p.vertCount * 24);
        let triTotal = 0;
        for (let i = 0; i < p.drawOpCount; i++) {
          const base = i * 9;
          if (ops[base] !== targetPass) continue;
          if ((ops[base + 7] & 7) === 0) continue;
          triTotal += (ops[base + 2] / 3) | 0;
        }
        if (triTotal === 0) return;
        if (this._transZ.length < triTotal) {
          const cap = nextPow2(triTotal);
          this._transZ = new Float32Array(cap);
          this._transOp = new Int32Array(cap);
          this._transStart = new Int32Array(cap);
          this._transOrder = new Int32Array(cap);
        }
        const tZ = this._transZ;
        const tOp = this._transOp;
        const tStart = this._transStart;
        const tOrder = this._transOrder;
        let tCount = 0;
        let prevZ = -Infinity;
        let alreadySorted = true;
        for (let i = 0; i < p.drawOpCount; i++) {
          const base = i * 9;
          if (ops[base] !== targetPass) continue;
          if ((ops[base + 7] & 7) === 0) continue;
          const firstIdx = ops[base + 1];
          const idxCount = ops[base + 2];
          const end = Math.min(firstIdx + idxCount, p.indexCount);
          for (let k = firstIdx; k + 2 < end; k += 3) {
            const i0 = this._idxScratch[k];
            const i1 = this._idxScratch[k + 1];
            const i2 = this._idxScratch[k + 2];
            const z0 = i0 < p.vertCount ? Math.max(vertsF32[i0 * 24 + 2], 1e-7) : 1e-7;
            const z1 = i1 < p.vertCount ? Math.max(vertsF32[i1 * 24 + 2], 1e-7) : 1e-7;
            const z2 = i2 < p.vertCount ? Math.max(vertsF32[i2 * 24 + 2], 1e-7) : 1e-7;
            // Harmonic mean of 1/W == reciprocal of true 3D view-space centroid W,
            // preventing a single near/off-screen vertex from pulling a perspective
            // triangle in front of closer scene layers.
            const z = 3.0 / (1.0 / z0 + 1.0 / z1 + 1.0 / z2);
            if (z < prevZ) alreadySorted = false;
            prevZ = z;
            tZ[tCount] = z;
            tOp[tCount] = i;
            tStart[tCount] = k;
            tOrder[tCount] = tCount;
            tCount++;
          }
        }
        if (alreadySorted) {
          for (let i = 0; i < p.drawOpCount; i++) {
            if (ops[i * 9] !== targetPass) continue;
            drawOneOp(i, mode);
          }
          return;
        }
        const orderView = tOrder.subarray(0, tCount);
        orderView.sort((a, b) => {
          const da = tZ[a];
          const db = tZ[b];
          return da !== db ? da - db : a - b;
        });
        const sortedIdxCount = tCount * 3;
        if (this._transIdxScratch.length < sortedIdxCount) {
          this._transIdxScratch = new Uint32Array(nextPow2(sortedIdxCount));
        }
        const dstIdx = this._transIdxScratch;
        for (let s = 0; s < tCount; s++) {
          const srcK = tStart[orderView[s]];
          const dstK = s * 3;
          dstIdx[dstK] = this._idxScratch[srcK];
          dstIdx[dstK + 1] = this._idxScratch[srcK + 1];
          dstIdx[dstK + 2] = this._idxScratch[srcK + 2];
        }
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._transIdxBuf);
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, dstIdx.subarray(0, sortedIdxCount), gl.STREAM_DRAW);
        let runStart = 0;
        while (runStart < tCount) {
          const opIdx = tOp[orderView[runStart]];
          let runEnd = runStart + 1;
          while (runEnd < tCount && tOp[orderView[runEnd]] === opIdx) {
            runEnd++;
          }
          drawOneOp(opIdx, mode, runStart * 3, (runEnd - runStart) * 3);
          runStart = runEnd;
        }
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, this._idxBuf);
        return;
      }
      for (let i = 0; i < p.drawOpCount; i++) {
        if (ops[i * 9] !== targetPass) continue;
        drawOneOp(i, mode);
      }
    };

    if (p.hasBgQuad) drawPass(PASS_BG_QUAD, "bg");
    drawPass(PASS_OPAQUE, "opaque");
    drawPass(PASS_PUNCH_THROUGH, "opaque");

    if (p.hasModvols && p.modOpCount > 0 && p.modVertCount > 0) {
      const mops = p.modOps;
      gl.disable(gl.BLEND);
      gl.enable(gl.STENCIL_TEST);
      let parityDirty = false;
      const drawModTris = (firstV, countV, cull, direct, inclusion) => {
        gl.useProgram(this._modProg);
        gl.uniform2f(this._uModVp, p.baseW, p.baseH);
        gl.uniform1i(this._uModZ01, this._zZeroToOne);
        gl.bindVertexArray(this._modVao);
        gl.colorMask(false, false, false, false);
        gl.enable(gl.DEPTH_TEST);
        gl.depthFunc(gl.GREATER);
        gl.depthMask(false);
        applyGlCull(gl, cull);
        if (direct) {
          gl.stencilFunc(gl.ALWAYS, inclusion ? 0x02 : 0x00, 0x02);
          gl.stencilOp(gl.KEEP, gl.KEEP, inclusion ? gl.REPLACE : gl.ZERO);
          gl.stencilMask(0x02);
        } else {
          gl.stencilFunc(gl.ALWAYS, 0x01, 0x01);
          gl.stencilOp(gl.KEEP, gl.KEEP, gl.INVERT);
          gl.stencilMask(0x01);
        }
        gl.drawArrays(gl.TRIANGLES, firstV, countV);
      };
      for (let i = 0; i < p.modOpCount; i++) {
        const b = i * 3;
        const firstV = mops[b];
        const countV = mops[b + 1];
        const mode = mops[b + 2];
        const kind = mode & 3;
        const cull = (mode >> 2) & 3;
        if (kind === 0) {
          if (countV > 0) {
            drawModTris(firstV, countV, cull, false, false);
            parityDirty = true;
          }
        } else if (kind === 1 || kind === 2) {
          const inclusion = kind === 1;
          let remFirst = firstV;
          let remCount = countV;
          if (parityDirty) {
            if (remCount >= 3) {
              drawModTris(remFirst, 3, cull, false, false);
              remFirst += 3;
              remCount -= 3;
            }
            gl.useProgram(this._shadowProg);
            gl.bindVertexArray(this._emptyVao);
            gl.colorMask(false, false, false, false);
            gl.disable(gl.DEPTH_TEST);
            gl.disable(gl.CULL_FACE);
            if (inclusion) {
              gl.stencilFunc(gl.NOTEQUAL, 0x02, 0x01);
              gl.stencilOp(gl.KEEP, gl.KEEP, gl.REPLACE);
            } else {
              gl.stencilFunc(gl.EQUAL, 0x01, 0x01);
              gl.stencilOp(gl.KEEP, gl.KEEP, gl.ZERO);
            }
            gl.stencilMask(0x03);
            gl.drawArrays(gl.TRIANGLES, 0, 3);
            parityDirty = false;
          }
          if (remCount > 0) {
            drawModTris(remFirst, remCount, cull, true, inclusion);
          }
        }
      }
      if (p.simpleShadow) {
        gl.useProgram(this._shadowProg);
        gl.uniform1f(this._uShadowScale, p.shadowScale);
        gl.bindVertexArray(this._emptyVao);
        gl.colorMask(true, true, true, true);
        gl.disable(gl.DEPTH_TEST);
        gl.disable(gl.CULL_FACE);
        gl.enable(gl.BLEND);
        gl.blendFuncSeparate(gl.DST_COLOR, gl.ZERO, gl.ZERO, gl.ONE);
        gl.stencilFunc(gl.EQUAL, 0x06, 0x06);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.KEEP);
        gl.stencilMask(0x00);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
      } else {
        drawPass(PASS_OPAQUE_TWO_VOL, "two_vol");
      }
    }

    drawPass(PASS_TRANSLUCENT, "blend");

    // Present FBO color texture to canvas default framebuffer.
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.disable(gl.SCISSOR_TEST);
    gl.disable(gl.DEPTH_TEST);
    gl.disable(gl.STENCIL_TEST);
    gl.disable(gl.BLEND);
    gl.disable(gl.CULL_FACE);
    gl.colorMask(true, true, true, true);
    gl.viewport(0, 0, outW, outH);

    gl.useProgram(this._presentProg);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this._colorTex);
    gl.uniform1i(this._uPresentTex, 0);
    gl.uniform1i(this._uPresentFlipY, 0);
    gl.bindVertexArray(this._emptyVao);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    this._drawVmuOverlay(p, outW, outH);

    return {
      outWidth: outW,
      outHeight: outH,
      scale: p.scale,
      summary: `${p.drawOpCount} draws, ${p.indexCount / 3 | 0} tris, ${p.scale}x GL2`,
    };
  }

  destroy() {
    const gl = this._gl;
    this._resetTexCache();
    gl.deleteProgram(this._pvrProg);
    gl.deleteProgram(this._modProg);
    gl.deleteProgram(this._shadowProg);
    gl.deleteProgram(this._presentProg);
    gl.deleteProgram(this._vmuProg);
    gl.deleteVertexArray(this._pvrVao);
    gl.deleteVertexArray(this._modVao);
    gl.deleteVertexArray(this._emptyVao);
    gl.deleteVertexArray(this._vmuVao);
    gl.deleteBuffer(this._fogUbo);
    gl.deleteBuffer(this._vtxBuf);
    gl.deleteBuffer(this._idxBuf);
    gl.deleteBuffer(this._transIdxBuf);
    gl.deleteBuffer(this._modVtxBuf);
    gl.deleteBuffer(this._vmuVtxBuf);
    gl.deleteTexture(this._dummyTex);
    gl.deleteTexture(this._tex2d);
    gl.deleteTexture(this._vmuTex);
    if (this._fbo) gl.deleteFramebuffer(this._fbo);
    if (this._colorTex) gl.deleteTexture(this._colorTex);
    if (this._depthRbo) gl.deleteRenderbuffer(this._depthRbo);
  }
}

/**
 * Registers the `"PVR2"` WebGPU and WebGL2 renderers with `emuforge-gpu.mjs`.
 */
export function register(registerGpuRenderer) {
  registerGpuRenderer("PVR2", {
    webgpu: (ctx) => new WebGpuPvr2Renderer(ctx),
    webgl2: (ctx) => new WebGl2Pvr2Renderer(ctx),
  });
}
