#version 300 es

uniform vec2 u_surface_size;
uniform vec2 u_tex_size;
uniform vec2 u_pan;
uniform float u_zoom;
uniform float u_flip_y;
uniform vec2 u_mouse;

out vec2 v_uv;
out vec2 v_mouse_delta;

void main() {
    vec2 p = vec2(
            float((gl_VertexID & 1) << 2) - 1.0,
            float((gl_VertexID & 2) << 1) - 1.0
        );
    gl_Position = vec4(p, 0.0, 1.0);

    // Top-left-origin pixel coordinate, linearly interpolated to exact
    // (gl_FragCoord.x, u_surface_size.y - gl_FragCoord.y) at every fragment.
    vec2 frag = vec2(
            (p.x * 0.5 + 0.5) * u_surface_size.x,
            (0.5 - p.y * 0.5) * u_surface_size.y
        );

    vec2 uv = (frag - u_pan) / (u_zoom * u_tex_size);
    if (u_flip_y > 0.5) uv.y = 1.0 - uv.y;
    v_uv = uv;
    v_mouse_delta = frag - u_mouse;
}
