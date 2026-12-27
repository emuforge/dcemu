#version 450
layout(early_fragment_tests) in;

layout(set = 0, binding = 0) uniform sampler2D u_tex;
layout(set = 0, binding = 1) uniform FogTableUbo {
    uvec4 entries[32];
} u_fog;

layout(set = 1, binding = 0) buffer OitCounter {
    uint count;
} oit_ctr;

layout(set = 1, binding = 1) buffer OitHeads {
    uint heads[];
} oit_heads;

layout(set = 1, binding = 2) buffer OitNodes {
    uvec4 nodes[];
} oit_nodes;

layout(push_constant) uniform Push {
    vec4 vp_fog;     // (fb_w, fb_h, fog_density, pt_alpha_ref)
    vec4 fog_ram;    // (r, g, b, shadow_scale)
    vec4 fog_vert;   // (r, g, b, render_scale)
    vec4 clamp_min;  // (r, g, b, a)
    vec4 clamp_max;  // (r, g, b, a)
    uvec4 flags;     // x = bitflags, y = user_clip, z = blend/seq, w = oit_max_nodes
} pc;

layout(location = 0) in vec2 v_uv;
layout(location = 1) in vec4 v_base;
layout(location = 2) in vec4 v_off;
layout(location = 3) noperspective in float v_inv_w;
layout(location = 4) flat in vec4 v_base_flat;
layout(location = 5) flat in vec4 v_off_flat;

uint read_fog_entry(uint idx) {
    uvec4 v = u_fog.entries[idx >> 2];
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
        return float((e >> 8) & 0xFFu) / 255.0;
    }
    if (scaled >= 256.0) {
        uint e = read_fog_entry(127u);
        return float(e & 0xFFu) / 255.0;
    }
    uint bits = floatBitsToUint(scaled);
    uint exp_v = min(((bits >> 23) & 0xFFu) - 127u, 7u);
    uint mant_hi = (bits >> 19) & 0xFu;
    float frac = float((bits >> 11) & 0xFFu) / 256.0;
    uint idx = min((exp_v << 4) | mant_hi, 127u);
    uint e = read_fog_entry(idx);
    float upper = float((e >> 8) & 0xFFu);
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
    uint f = pc.flags.x;
    uint clip_mode = (f >> 17) & 3u;
    if (clip_mode >= 2u) {
        uvec2 tile = uvec2(floor(gl_FragCoord.xy / (32.0 * pc.fog_vert.w)));
        uint min_x = pc.flags.y & 0xFFu;
        uint min_y = (pc.flags.y >> 8) & 0xFFu;
        uint max_x = (pc.flags.y >> 16) & 0xFFu;
        uint max_y = (pc.flags.y >> 24) & 0xFFu;
        bool inside = (tile.x >= min_x && tile.x <= max_x && tile.y >= min_y && tile.y <= max_y);
        if ((clip_mode == 2u && !inside) || (clip_mode == 3u && inside)) {
            return;
        }
    }

    bool flat_shade = (f & (1u << 12)) != 0u;
    vec4 base = flat_shade ? v_base_flat : v_base;
    vec4 off_c = flat_shade ? v_off_flat : v_off;
    if ((f & (1u << 2)) == 0u) {
        base.a = 1.0;
    }

    vec4 col;
    if ((f & 1u) != 0u) {
        vec2 uv = vec2(
            wrap_uv_axis(v_uv.x, (f & (1u << 8)) != 0u, (f & (1u << 6)) != 0u),
            wrap_uv_axis(v_uv.y, (f & (1u << 9)) != 0u, (f & (1u << 7)) != 0u)
        );
        vec4 t = texture(u_tex, uv);
        if ((f & (1u << 3)) != 0u) {
            t.a = 1.0;
        }
        uint shad = (f >> 13) & 3u;
        if (shad == 0u) {
            col = t;
        } else if (shad == 1u) {
            col = vec4(t.rgb * base.rgb, t.a);
        } else if (shad == 2u) {
            col = vec4(mix(base.rgb, t.rgb, t.a), base.a);
        } else {
            col = t * base;
        }
        if ((f & (1u << 1)) != 0u) {
            col.rgb = clamp(col.rgb + off_c.rgb, 0.0, 1.0);
        }
    } else {
        col = base;
    }

    if ((f & (1u << 4)) != 0u) {
        col = clamp(col, pc.clamp_min, pc.clamp_max);
    }

    uint fog_mode = (f >> 15) & 3u;
    if (fog_mode == 0u) {
        float fog = clamp(eval_fog_table(v_inv_w, pc.vp_fog.z), 0.0, 1.0);
        col.rgb = mix(col.rgb, pc.fog_ram.rgb, fog);
    } else if (fog_mode == 1u) {
        float fog = clamp(off_c.a, 0.0, 1.0);
        col.rgb = mix(col.rgb, pc.fog_vert.rgb, fog);
    } else if (fog_mode == 3u) {
        float fog = clamp(eval_fog_table(v_inv_w, pc.vp_fog.z), 0.0, 1.0);
        col = vec4(pc.fog_ram.rgb, fog);
    }

    col = clamp(col, 0.0, 1.0);
    uint node_idx = atomicAdd(oit_ctr.count, 1u);
    if (node_idx >= pc.flags.w) {
        return;
    }

    uint scaled_w = uint(pc.vp_fog.x * pc.fog_vert.w + 0.5);
    uint px = uint(gl_FragCoord.y) * scaled_w + uint(gl_FragCoord.x);
    uint prev = atomicExchange(oit_heads.heads[px], node_idx);
    oit_nodes.nodes[node_idx] = uvec4(
        floatBitsToUint(v_inv_w),
        packUnorm4x8(col),
        pc.flags.z,
        prev
    );
}
