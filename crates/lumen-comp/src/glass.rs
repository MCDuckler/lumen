//! Liquid Glass shaders.
//!
//! The renderer draws everything behind glass into a backdrop texture, blurs it with a dual Kawase
//! chain (down to 1/2^n, back up to 1/2), and draws each glass region with `GLASS` sampling that
//! blurred texture. Because the compositor owns the whole frame, a glass region sees the live
//! scene behind it, with no copy per control.
//!
//! The optics follow the Liquid Glass UI reference (github.com/bilalgursen/liquid-glass, MIT):
//! a bevelled edge that bends what is behind it towards the centre, a slight colour split in the
//! bend, a tint, a lit rim that favours the light direction, and a soft two-layer shadow.

use smithay::backend::renderer::gles::{
    GlesError, GlesPixelProgram, GlesRenderer, GlesTexProgram, UniformName, UniformType,
};

/// Dual Kawase downsample: 5 taps around the centre of each destination texel.
pub const KAWASE_DOWN: &str = r#"#version 100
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
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;

void main() {
    vec2 uv = v_coords;
    vec4 sum = texture2D(tex, uv) * 4.0;
    sum += texture2D(tex, uv - halfpixel * offset);
    sum += texture2D(tex, uv + halfpixel * offset);
    sum += texture2D(tex, uv + vec2(halfpixel.x, -halfpixel.y) * offset);
    sum += texture2D(tex, uv - vec2(halfpixel.x, -halfpixel.y) * offset);
    gl_FragColor = sum / 8.0 * alpha;
}
"#;

/// Dual Kawase upsample: 8 taps on a ring.
pub const KAWASE_UP: &str = r#"#version 100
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
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;

void main() {
    vec2 uv = v_coords;
    vec2 h = halfpixel * offset;
    vec4 sum = texture2D(tex, uv + vec2(-h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(-h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, h.y * 2.0));
    sum += texture2D(tex, uv + vec2(h.x, h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(h.x * 2.0, 0.0));
    sum += texture2D(tex, uv + vec2(h.x, -h.y)) * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, -h.y * 2.0));
    sum += texture2D(tex, uv + vec2(-h.x, -h.y)) * 2.0;
    gl_FragColor = sum / 12.0 * alpha;
}
"#;

/// The glass surface. `tex` is the blurred backdrop, covering the whole output at `u_scale`
/// texels per output pixel; `v_coords` are absolute texture coordinates, so the bend can sample
/// outside the region's own rectangle. Everything else is in output pixels.
pub const GLASS: &str = r#"#version 100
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

uniform vec2 u_tex_size;     // blurred backdrop, texels
uniform float u_scale;       // texels per output pixel
uniform vec4 u_rect;         // glass shape: x, y, w, h (output px)
uniform float u_radius;      // corner radius (px)
uniform float u_bevel;       // width of the bending edge band (px)
uniform float u_refract;     // largest displacement at the rim (px)
uniform float u_curve;       // how tightly the bend hugs the rim
uniform float u_dispersion;  // colour split, fraction of the displacement
uniform vec4 u_tint;         // rgb, amount
uniform float u_rim;         // rim light strength
uniform float u_spec;        // bevel highlight strength
uniform vec2 u_light;        // light direction (towards the light), output px space
uniform vec3 u_shadow;       // opacity, softness (px), y offset (px)
uniform float u_line;        // fine inner line opacity (white on dark tints, black on light)

float sd_round_rect(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

vec3 sample_at(vec2 px) {
    vec2 uv = px * u_scale / u_tex_size;
    return texture2D(tex, clamp(uv, vec2(0.0), vec2(1.0))).rgb;
}

void main() {
    vec2 px = v_coords * u_tex_size / u_scale;
    vec2 half_size = u_rect.zw * 0.5;
    vec2 p = px - (u_rect.xy + half_size);
    float r = min(u_radius, min(half_size.x, half_size.y));
    float d = sd_round_rect(p, half_size, r);

    // Shadow: a tight contact shade plus a wide soft one, offset down.
    float sd = sd_round_rect(p - vec2(0.0, u_shadow.z), half_size, r);
    float wide = 1.0 - smoothstep(-u_shadow.y * 0.25, u_shadow.y, sd);
    float tight = 1.0 - smoothstep(-2.0, u_shadow.y * 0.2, sd_round_rect(p - vec2(0.0, 1.0), half_size, r));
    vec4 shadow = vec4(0.0, 0.0, 0.0, u_shadow.x * (0.7 * wide * wide + 0.3 * tight));

    float coverage = clamp(0.5 - d, 0.0, 1.0);
    if (coverage <= 0.0) {
        gl_FragColor = shadow * alpha;
        return;
    }

    // Outward normal of the shape, from the distance field.
    vec2 e = vec2(0.5, 0.0);
    vec2 n = vec2(
        sd_round_rect(p + e.xy, half_size, r) - sd_round_rect(p - e.xy, half_size, r),
        sd_round_rect(p + e.yx, half_size, r) - sd_round_rect(p - e.yx, half_size, r));
    n = n / max(length(n), 1e-4);

    // Bevel: 1 on the rim, 0 once inside the edge band.
    float depth = clamp(-d / max(u_bevel, 1.0), 0.0, 1.0);
    float slope = pow(1.0 - depth, u_curve);

    // Bend: what sits further inside shows up at the rim (towards the centre).
    vec2 disp = -n * slope * u_refract;
    vec3 col;
    col.g = sample_at(px + disp).g;
    col.r = sample_at(px + disp * (1.0 + u_dispersion)).r;
    col.b = sample_at(px + disp * (1.0 - u_dispersion)).b;

    col = mix(col, u_tint.rgb, u_tint.a);

    // Light: a rim that is brighter where it faces the light, and a soft highlight on the bevel.
    vec2 l = normalize(u_light);
    float facing = dot(n, l);
    float rim = 1.0 - smoothstep(0.0, 1.6, -d);
    float rim_light = u_rim * rim * (0.35 + 0.65 * max(facing, 0.0) + 0.35 * max(-facing, 0.0));
    float spec = u_spec * slope * (1.0 - slope) * 4.0 * max(facing, 0.0);
    col += vec3(rim_light + spec);

    // Fine line just inside the rim.
    float tint_luma = dot(u_tint.rgb, vec3(0.299, 0.587, 0.114));
    vec3 line_col = tint_luma < 0.5 ? vec3(1.0) : vec3(0.0);
    float line = 1.0 - smoothstep(0.3, 1.3, -d);
    col = mix(col, line_col, line * u_line);

    vec4 glass = vec4(clamp(col, 0.0, 1.0), 1.0) * coverage;
    gl_FragColor = (glass + shadow * (1.0 - glass.a)) * alpha;
}
"#;

pub struct Programs {
    pub window_clip: GlesTexProgram,
    pub window_shadow: GlesPixelProgram,
    pub down: GlesTexProgram,
    pub up: GlesTexProgram,
    pub glass: GlesTexProgram,
}

impl Programs {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let kawase = [
            UniformName::new("halfpixel", UniformType::_2f),
            UniformName::new("offset", UniformType::_1f),
        ];
        let glass = [
            UniformName::new("u_tex_size", UniformType::_2f),
            UniformName::new("u_scale", UniformType::_1f),
            UniformName::new("u_rect", UniformType::_4f),
            UniformName::new("u_radius", UniformType::_1f),
            UniformName::new("u_bevel", UniformType::_1f),
            UniformName::new("u_refract", UniformType::_1f),
            UniformName::new("u_curve", UniformType::_1f),
            UniformName::new("u_dispersion", UniformType::_1f),
            UniformName::new("u_tint", UniformType::_4f),
            UniformName::new("u_rim", UniformType::_1f),
            UniformName::new("u_spec", UniformType::_1f),
            UniformName::new("u_light", UniformType::_2f),
            UniformName::new("u_shadow", UniformType::_3f),
            UniformName::new("u_line", UniformType::_1f),
        ];
        let clip = [
            UniformName::new("u_rect", UniformType::_4f),
            UniformName::new("u_size", UniformType::_2f),
            UniformName::new("u_radius", UniformType::_1f),
        ];
        let shadow = [
            UniformName::new("u_pad", UniformType::_1f),
            UniformName::new("u_radius", UniformType::_1f),
            UniformName::new("u_layers", UniformType::_4f),
            UniformName::new("u_offset", UniformType::_1f),
        ];
        Ok(Self {
            window_clip: renderer.compile_custom_texture_shader(WINDOW_CLIP, &clip)?,
            window_shadow: renderer.compile_custom_pixel_shader(WINDOW_SHADOW, &shadow)?,
            down: renderer.compile_custom_texture_shader(KAWASE_DOWN, &kawase)?,
            up: renderer.compile_custom_texture_shader(KAWASE_UP, &kawase)?,
            glass: renderer.compile_custom_texture_shader(GLASS, &glass)?,
        })
    }
}

/// Window surfaces with rounded corners. `u_rect` is the window's frame relative to this surface
/// (physical px), `u_size` the surface's drawn size; only the corner squares of the frame are
/// masked, so subsurfaces and anything outside the frame draw untouched.
pub const WINDOW_CLIP: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
uniform vec4 u_rect;
uniform vec2 u_size;
uniform float u_radius;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    vec2 p = v_coords * u_size - u_rect.xy;
    vec2 half_size = u_rect.zw * 0.5;
    vec2 q = abs(p - half_size) - (half_size - vec2(u_radius));
    // Inside a corner square: round it off, with a one-pixel antialiased edge.
    if (q.x > 0.0 && q.y > 0.0) {
        float d = length(q) - u_radius;
        color *= clamp(0.5 - d, 0.0, 1.0);
    }
    gl_FragColor = color * alpha;
}
"#;

/// macOS window shadow: two Gaussian-ish layers from a rounded-rect SDF. Drawn over a quad that
/// extends `u_pad` px beyond the window frame on every side.
pub const WINDOW_SHADOW: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform float u_pad;
uniform float u_radius;
uniform vec4 u_layers; // ambient opacity, ambient blur, key opacity, key blur (px)
uniform float u_offset; // key layer y offset (px)
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float box(vec2 p, vec2 half_size, float r) {
    vec2 q = abs(p) - half_size + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 px = v_coords * size;
    vec2 centre = size * 0.5;
    vec2 half_size = size * 0.5 - vec2(u_pad);
    float inside = box(px - centre, half_size, u_radius);
    // Never draw under the window itself (apps may be translucent).
    if (inside < 0.0) { discard; }
    float a1 = 1.0 - smoothstep(-u_layers.y * 0.3, u_layers.y, box(px - centre, half_size, u_radius));
    float a2 = 1.0 - smoothstep(-u_layers.w * 0.3, u_layers.w, box(px - centre - vec2(0.0, u_offset), half_size, u_radius));
    float a = a1 * a1 * u_layers.x + a2 * a2 * u_layers.z;
    gl_FragColor = vec4(0.0, 0.0, 0.0, a * alpha);
}
"#;

/// How one glass region looks. Lengths are logical px; the renderer scales them.
#[derive(Debug, Clone, Copy)]
pub struct Material {
    pub bevel: f32,
    pub refract: f32,
    pub curve: f32,
    pub dispersion: f32,
    pub tint: [f32; 4],
    pub rim: f32,
    pub spec: f32,
    pub shadow: [f32; 3],
    pub line: f32,
}

impl Material {
    /// Glass an app window asked for behind itself (GTK backdrop-filter, Lumen's own windows):
    /// the app draws its own tint, so no tint or shadow here; a shallow lens and a soft rim
    /// along its edge, like a Tahoe window.
    pub const WINDOW: Material = Material {
        bevel: 10.0,
        refract: 6.0,
        curve: 2.0,
        dispersion: 0.06,
        tint: [0.0, 0.0, 0.0, 0.0],
        rim: 0.22,
        spec: 0.08,
        shadow: [0.0, 1.0, 0.0],
        line: 0.0,
    };

    /// A floating control or slab (dock, menu): the reference lens, dark tint.
    pub const SLAB: Material = Material {
        bevel: 18.0,
        refract: 14.0,
        curve: 1.6,
        dispersion: 0.12,
        tint: [0.08, 0.08, 0.09, 0.22],
        rim: 0.30,
        spec: 0.10,
        shadow: [0.30, 26.0, 8.0],
        line: 0.10,
    };

    /// Control glass: nearly clear, a thin bend and rim, a light shadow.
    pub const CLEAR: Material = Material {
        bevel: 12.0,
        refract: 10.0,
        curve: 1.6,
        dispersion: 0.12,
        tint: [0.5, 0.5, 0.52, 0.06],
        rim: 0.35,
        spec: 0.12,
        shadow: [0.18, 14.0, 4.0],
        line: 0.0,
    };

    /// A bar along a screen edge (menu bar): no shadow, a light tint, a shallow bend.
    pub const BAR: Material = Material {
        bevel: 10.0,
        refract: 6.0,
        curve: 2.0,
        dispersion: 0.08,
        tint: [0.06, 0.06, 0.07, 0.12],
        rim: 0.0,
        spec: 0.0,
        shadow: [0.0, 1.0, 0.0],
        line: 0.0,
    };
}
