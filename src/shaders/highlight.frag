#version 300 es
precision highp float;

uniform sampler2D u_tex;
uniform float u_has_tex;
uniform vec2 u_surface_size;
uniform vec2 u_tex_size;
uniform vec2 u_pan;
uniform float u_zoom;
uniform vec2 u_mouse;
uniform float u_spotlight;
uniform float u_spotlight_radius;
uniform float u_spotlight_feather;
uniform float u_spotlight_floor;
uniform float u_swap_rb;
uniform float u_flip_y;
uniform vec4 u_bg;

out vec4 out_color;

float quintic(float x) {
    x = clamp(x, 0.0, 1.0);
    return x * x * x * (x * (x * 6.0 - 15.0) + 10.0);
}

vec3 desaturate(vec3 c, float amount) {
    float luma = dot(c, vec3(0.2126, 0.7152, 0.0722));
    return mix(c, vec3(luma), amount);
}

vec3 contrast(vec3 c, float k) {
    return (c - 0.5) * k + 0.5;
}

void main() {
    vec2 frag = vec2(gl_FragCoord.x, u_surface_size.y - gl_FragCoord.y);

    vec2 src_px = (frag - u_pan) / u_zoom;
    vec2 uv = src_px / u_tex_size;
    if (u_flip_y > 0.5) uv.y = 1.0 - uv.y;

    vec4 color = u_bg;
    if (u_has_tex > 0.5 && uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0) {
        vec4 raw = texture(u_tex, uv);
        color = (u_swap_rb > 0.5) ? vec4(raw.bgr, 1.0) : vec4(raw.rgb, 1.0);
    }

    if (u_spotlight > 0.5) {
        float d = distance(frag, u_mouse);
        float r = u_spotlight_radius;
        float f = max(u_spotlight_feather, 1.0);

        float t = quintic((d - r) / f);

        float inside = quintic(1.0 - d / r);

        vec3 c = color.rgb;

        c = mix(c, c * vec3(1.05, 1.00, 0.93), inside * 0.35);
        c = mix(c, contrast(c, 1.06), inside * 0.50);

        float dim = mix(1.0, u_spotlight_floor, t);
        c *= dim;
        c = mix(c, c * vec3(0.92, 0.97, 1.07), t * 0.55);
        c = desaturate(c, t * 0.55);

        c += inside * inside * 0.05 * color.rgb;

        color.rgb = c;
    }

    // Wayland expects premultiplied alpha. Only the background can be
    // translucent, letting the live desktop show through around the image.
    out_color = vec4(color.rgb * color.a, color.a);
}
