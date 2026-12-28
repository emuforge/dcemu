#version 450

layout(location = 0) in vec3 a_pos;

layout(push_constant) uniform Push {
    vec4 vp_fog;
    vec4 fog_ram;
    vec4 fog_vert;
    vec4 clamp_min;
    vec4 clamp_max;
    uvec4 flags;
} pc;

void main() {
    float ndc_x = (a_pos.x / pc.vp_fog.x) * 2.0 - 1.0;
    float ndc_y = (a_pos.y / pc.vp_fog.y) * 2.0 - 1.0;
    // Screen-linear 1/W depth pre-scaled on CPU to [0, 1], matching pvr.vert.
    float ndc_z = a_pos.z;
    gl_Position = vec4(ndc_x, ndc_y, ndc_z, 1.0);
}
