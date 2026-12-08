//! The sun's fragment shader. Drawn as a texture program over the whole wallpaper texture;
//! `tex` is the ramp (1024 x 1: colour by radius, alpha = how much the mid rings take the
//! record's colour). Mirrored on the CPU by [super::shade]: keep the two in step.

pub const SUN: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;

uniform vec2 u_size;    // the output, px
uniform vec4 u_map;     // output px per image px, cell size (image px), ramp length (image px), -
uniform vec3 u_sun;     // the sun's centre (image px), radius scale
uniform vec3 u_q;       // the dither's steps per channel (0..255)
uniform vec4 u_fx1;     // breath, tighten, ripple radius, ripple strength
uniform vec4 u_fx2;     // shock radius, shock strength, saturation, core glow
uniform vec4 u_tint;    // tint rgb, amount

// 4x4 Bayer, 0..15/16 (GNOME's picture uses it transposed: call with (y, x))
float b2(vec2 a) {
    a = mod(a, 2.0);
    return fract(a.x * 0.5 + a.y * a.y * 0.75);
}
float b4(vec2 a) {
    return b2(a) + b2(floor(a * 0.5)) * 0.25;
}

void main() {
    vec2 px = v_coords * u_size;
    // cover: the 4096 square centred on the output
    vec2 img = (px - 0.5 * u_size) / u_map.x + 2048.0;
    vec2 cell = floor(img / u_map.y);
    vec2 cc = (cell + 0.5) * u_map.y;
    float r0 = length(cc - u_sun.xy) * u_sun.z;
    float r = r0 / (1.0 + u_fx1.x) * (1.0 + u_fx1.y);
    float d = (r0 - u_fx1.z) / 220.0;
    r -= u_fx1.w * 90.0 * d * exp(-d * d);
    vec4 ramp = texture2D(tex, vec2(clamp(r / u_map.z, 0.0, 1.0), 0.5));
    vec3 c = ramp.rgb;
    vec3 w = vec3(0.2126, 0.7152, 0.0722);
    float lum = dot(c, w);
    vec3 tinted = u_tint.rgb * (lum / max(dot(u_tint.rgb, w), 0.05));
    c = mix(c, clamp(tinted, 0.0, 1.0), u_tint.a * ramp.a);
    lum = dot(c, w);
    c = mix(vec3(lum), c, u_fx2.z);
    c += u_fx2.w * exp(-r0 / 420.0) * vec3(1.0, 0.92, 0.82);
    float s = (r0 - u_fx2.x) / 140.0;
    c += u_fx2.y * exp(-s * s) * vec3(1.0, 0.93, 0.97);
    c = clamp(c, 0.0, 1.0) * 255.0;
    float t = b4(vec2(cell.y, cell.x)) + 1.0 / 32.0;
    vec3 q = floor(c / u_q + t) * u_q;
    gl_FragColor = vec4(clamp(q / 255.0, 0.0, 1.0), 1.0) * alpha;
}
"#;
