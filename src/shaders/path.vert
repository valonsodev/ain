#version 300 es

layout(location = 0) in vec2 a_pos;
layout(location = 1) in float a_side;

uniform vec2 u_surface_size;

out float v_side;

void main() {
    v_side = a_side;
    vec2 ndc = vec2(
            (a_pos.x / u_surface_size.x) * 2.0 - 1.0,
            1.0 - (a_pos.y / u_surface_size.y) * 2.0
        );
    gl_Position = vec4(ndc, 0.0, 1.0);
}
