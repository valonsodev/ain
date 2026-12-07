#version 300 es
precision highp float;

uniform sampler2D u_tex;
uniform float u_has_tex;
uniform float u_spotlight;
// (r^2, (r + f)^2, 1/r, 1/f)
uniform vec4 u_spotlight_geom;
uniform float u_spotlight_r_over_f;
uniform float u_spotlight_floor;
// Precomputed floor * mix(vec3(1.0), vec3(0.92, 0.97, 1.07), 0.55)
uniform vec3 u_spotlight_outside_tint;
uniform vec4 u_bg;

in vec2 v_uv;
in vec2 v_mouse_delta;

out vec4 out_color;

float quintic(float x) {
    x = clamp(x, 0.0, 1.0);
    return x * x * x * (x * (x * 6.0 - 15.0) + 10.0);
}

vec3 desaturate(vec3 c, float amount) {
    float luma = dot(c, vec3(0.2126, 0.7152, 0.0722));
    return mix(c, vec3(luma), amount);
}

void main() {
    vec4 color = u_bg;
    if (u_has_tex > 0.5 && v_uv.x >= 0.0 && v_uv.x <= 1.0 && v_uv.y >= 0.0 && v_uv.y <= 1.0) {
        // Channel swap (BGRA -> RGBA) and alpha = 1.0 are configured via
        // GLES 3.0 texture swizzle on upload.
        color = texture(u_tex, v_uv);
    }

    if (u_spotlight > 0.5) {
        // The inside (d <= r), feather (r < d < r + f) and outside (d >= r + f)
        // zones are mutually exclusive. Branching on d^2 skips sqrt and both
        // quintics for >90% of pixels on screen.
        float d_sq = dot(v_mouse_delta, v_mouse_delta);
        if (d_sq >= u_spotlight_geom.y) {
            vec3 c = color.rgb * u_spotlight_outside_tint;
            color.rgb = desaturate(c, 0.55);
        } else if (d_sq <= u_spotlight_geom.x) {
            float inside = quintic(1.0 - sqrt(d_sq) * u_spotlight_geom.z);
            vec3 c = color.rgb;
            c *= 1.0 + inside * vec3(0.0175, 0.0, -0.0245);
            c += (c - 0.5) * (inside * 0.03);
            c += inside * inside * 0.05 * color.rgb;
            color.rgb = c;
        } else {
            float t = quintic(sqrt(d_sq) * u_spotlight_geom.w - u_spotlight_r_over_f);
            vec3 c = color.rgb * mix(1.0, u_spotlight_floor, t);
            c *= 1.0 + t * vec3(-0.044, -0.0165, 0.0385);
            color.rgb = desaturate(c, t * 0.55);
        }
    }

    // Wayland expects premultiplied alpha. Only the background can be
    // translucent, letting the live desktop show through around the image.
    out_color = vec4(color.rgb * color.a, color.a);
}
