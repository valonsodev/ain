#version 300 es
precision highp float;

uniform vec4 u_color;

in float v_side;

out vec4 out_color;

void main() {
    // v_side is the signed distance across the stroke, +1 on one edge and
    // -1 on the other. fwidth gives one screen-pixel of variation in side
    // space, so smoothstep(1-aa, 1, d) produces a ~1px anti-aliased edge
    // that automatically adapts to miter expansion (where the rib is wider
    // in screen space, the derivative shrinks, and the AA band stays 1px).
    float d = abs(v_side);
    float aa = max(fwidth(d), 1e-4);
    float alpha = 1.0 - smoothstep(1.0 - aa, 1.0, d);
    // Premultiplied, to match the surface and the ONE/ONE_MINUS_SRC_ALPHA
    // blend, so translucent paths over a translucent background stay correct.
    float a = u_color.a * alpha;
    out_color = vec4(u_color.rgb * a, a);
}
