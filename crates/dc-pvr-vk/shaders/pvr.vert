#version 450

layout(location = 0) in vec4 a_pos_z;
layout(location = 1) in vec4 a_uv;
layout(location = 2) in vec4 a_base0;
layout(location = 3) in vec4 a_off0;
layout(location = 4) in vec4 a_base1;
layout(location = 5) in vec4 a_off1;

layout(push_constant) uniform Push {
    vec4 vp_fog;     // (fb_w, fb_h, fog_density, pt_alpha_ref)
    vec4 fog_ram;    // (r, g, b, shadow_scale)
    vec4 fog_vert;   // (r, g, b, render_scale)
    vec4 clamp_min;  // (r, g, b, a)
    vec4 clamp_max;  // (r, g, b, a)
    uvec4 flags;     // x = bitflags, y = user_clip, z = blend/seq, w = oit_max_nodes
} pc;

layout(location = 0) out vec2 v_uv;
layout(location = 1) out vec4 v_base;
layout(location = 2) out vec4 v_off;
layout(location = 3) noperspective out float v_inv_w;
layout(location = 4) flat out vec4 v_base_flat;
layout(location = 5) flat out vec4 v_off_flat;

void main() {
    bool use_vol1 = (pc.flags.x & (1u << 19)) != 0u;
    v_uv = use_vol1 ? a_uv.zw : a_uv.xy;
    vec4 base_c = use_vol1 ? a_base1 : a_base0;
    vec4 off_c = use_vol1 ? a_off1 : a_off0;
    v_base = base_c;
    v_off = off_c;
    v_base_flat = base_c;
    v_off_flat = off_c;

    float inv_w = max(a_pos_z.z, 1e-7);
    v_inv_w = inv_w;

    float ndc_x = (a_pos_z.x / pc.vp_fog.x) * 2.0 - 1.0;
    float ndc_y = (a_pos_z.y / pc.vp_fog.y) * 2.0 - 1.0;
    // Screen-linear 1/W depth pre-scaled on CPU to [0, 1] for exact PowerVR2 depth interpolation.
    float ndc_z = a_pos_z.w;
    float w_clip = 1.0 / inv_w;

    gl_Position = vec4(ndc_x * w_clip, ndc_y * w_clip, ndc_z * w_clip, w_clip);
}
