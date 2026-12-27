#version 450

layout(push_constant) uniform Push {
    vec4 vp_fog;
    vec4 fog_ram; // w = shadow_scale
    vec4 fog_vert;
    vec4 clamp_min;
    vec4 clamp_max;
    uvec4 flags;
} pc;

layout(location = 0) out vec4 out_color;

void main() {
    float s = pc.fog_ram.w;
    out_color = vec4(s, s, s, 1.0);
}
