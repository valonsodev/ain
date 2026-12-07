#version 300 es

layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_offset;
layout(location = 2) in float a_side;

// (2.0 / surface_w, 2.0 / surface_h)
uniform vec2 u_ndc_scale;
uniform vec2 u_pan;
uniform float u_zoom;
uniform float u_half_width;

out float v_side;

void main() {
    v_side = a_side;
    vec2 buf_pos = a_pos * u_zoom + u_pan + a_offset * u_half_width;
    vec2 ndc = vec2(
            buf_pos.x * u_ndc_scale.x - 1.0,
            1.0 - buf_pos.y * u_ndc_scale.y
        );
    gl_Position = vec4(ndc, 0.0, 1.0);
}
