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

/// The glass surface. `tex` is the (lightly or fully) blurred backdrop, covering the whole output
/// at `u_scale` texels per output pixel; `v_coords` are absolute texture coordinates, so the bend
/// can sample outside the region's own rectangle. Everything else is in output pixels.
///
/// Optics after MacShell's liquidglass.frag (github.com/0-ss/MacShell, MIT, (c) 2026 Rickky):
/// a convex squircle bezel turned into a surface normal, Snell refraction through it (n = 1.5),
/// a gentle vertical lens over the whole slab, per-channel dispersion, vibrancy + tint + milky
/// lift, a top sheen, a specular rim lit from the top left with a back lobe, a meniscus inside
/// the rim, and the Control Center's "corner light" border (a hairline in a brighter shade of
/// what is behind, fading out at the top-right and bottom-left corners). One texture read per
/// colour channel: the blur comes from the shared Kawase chain, not from taps here.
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

uniform vec2 u_tex_size;     // backdrop, texels
uniform float u_scale;       // texels per output pixel
uniform float u_px;          // output px per logical px (MacShell's numbers are logical px)
uniform vec4 u_rect;         // glass shape: x, y, w, h (output px)
uniform float u_radius;      // corner radius (output px)
uniform vec4 u_optics;       // bezel cap (logical px), thickness (logical px), dispersion, magnify
uniform vec4 u_tint;         // tintMix, dark (0..1, < 0 = from the backdrop), saturation, grain
uniform vec4 u_light;        // rim, rimTint, flatInner, shadowAmt
uniform vec4 u_border;       // CornerBorder: rgb (wallpaper colour, already lifted), amount (0 = none)
uniform vec4 u_interact;     // hover 0..1, press 0..1, light point (output px from the rect's corner)
uniform vec4 u_fx;           // x: release shimmer progress (0 = none)
uniform vec4 u_shape_a;      // merged glass (v8 groups): two rects (output px), u_rect their bounds
uniform vec4 u_shape_b;
uniform vec4 u_shape_r;      // radius a, radius b, melt reach k (output px), 1 = merged

// MacShell's lift of a colour for the border (as set_wallpaper_colour does on the CPU): same
// hue, saturation held in 0.28..0.75 unless grey (< 0.06), lightness l / 2 + 0.5 in 0.66..0.86.
vec3 liftBorder(vec3 c) {
    float mx = max(c.r, max(c.g, c.b));
    float mn = min(c.r, min(c.g, c.b));
    float l = (mx + mn) * 0.5;
    float d = mx - mn;
    float s = d < 1e-5 ? 0.0 : (l > 0.5 ? d / (2.0 - mx - mn) : d / (mx + mn));
    float s2 = s < 0.06 ? s : clamp(s, 0.28, 0.75);
    float l2 = clamp(l * 0.5 + 0.5, 0.66, 0.86);
    // Rebuild with the same hue: scale the chroma around the new lightness.
    vec3 hueDir = d < 1e-5 ? vec3(0.0) : (c - vec3(l)) / max(d, 1e-5);
    float q = l2 < 0.5 ? l2 * (1.0 + s2) : l2 + s2 - l2 * s2;
    float chroma = 2.0 * (q - l2);
    return clamp(vec3(l2) + hueDir * chroma, 0.0, 1.0);
}

float roundBox(vec2 q, vec2 hs, float r) {
    vec2 d = abs(q) - (hs - r);
    return length(max(d, 0.0)) + min(max(d.x, d.y), 0.0) - r;
}

// Polynomial smooth minimum: the two distances blend within k of each other (liquid neck).
float smin(float a, float b, float k) {
    float h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * k * 0.25;
}

// Distance to the merged shape (logical px), for groups.
float meltSd(vec2 p, float S) {
    vec2 ha = u_shape_a.zw * 0.5 / S;
    vec2 hb = u_shape_b.zw * 0.5 / S;
    float a = roundBox(p - (u_shape_a.xy / S + ha), ha, min(u_shape_r.x / S, min(ha.x, ha.y)));
    float b = roundBox(p - (u_shape_b.xy / S + hb), hb, min(u_shape_r.y / S, min(hb.x, hb.y)));
    return smin(a, b, max(u_shape_r.z / S, 0.5));
}

vec3 backdrop(vec2 px) {
    vec2 uv = px * u_scale / u_tex_size;
    return texture2D(tex, clamp(uv, vec2(0.001), vec2(0.999))).rgb;
}

float hash12(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

void main() {
    float S = u_px;
    // Work in MacShell's logical px.
    vec2 p = v_coords * u_tex_size / u_scale / S;
    vec2 hs = u_rect.zw * 0.5 / S;
    vec2 centre = u_rect.xy / S + hs;
    vec2 q = p - centre;
    float r = min(u_radius / S, min(hs.x, hs.y));
    bool melt = u_shape_r.w > 0.5;
    float sd = melt ? meltSd(p, S) : roundBox(q, hs, r);
    float cov = clamp(0.5 - sd * S, 0.0, 1.0);

    // Soft drop shadow, visible outside the glass.
    float sds = melt ? meltSd(p - vec2(0.0, 3.0), S) : roundBox(q - vec2(0.0, 3.0), hs, r);
    float shadow = 0.30 * u_light.w * (1.0 - smoothstep(-2.0, 9.0, sds));
    if (cov <= 0.0) {
        gl_FragColor = vec4(0.0, 0.0, 0.0, shadow) * alpha;
        return;
    }

    float t = max(-sd, 0.0);
    vec2 d2 = abs(q) - (hs - r);
    vec2 sg = vec2(q.x >= 0.0 ? 1.0 : -1.0, q.y >= 0.0 ? 1.0 : -1.0);
    vec2 m = max(d2, 0.0);
    vec2 g = (length(m) > 1e-4) ? normalize(m) * sg : ((d2.x > d2.y) ? vec2(sg.x, 0.0) : vec2(0.0, sg.y));
    if (melt) {
        // The merged shape's outward direction: its distance field's gradient.
        vec2 e = vec2(0.5, 0.0);
        vec2 gr = vec2(meltSd(p + e.xy, S) - meltSd(p - e.xy, S), meltSd(p + e.yx, S) - meltSd(p - e.yx, S));
        g = length(gr) > 1e-5 ? normalize(gr) : vec2(0.0, -1.0);
        // The bezel follows the smaller piece's height.
        hs = vec2(hs.x, min(u_shape_a.w, u_shape_b.w) * 0.5 / S);
    }

    // Pointer interaction (lumen_glass_v1 v7): where the light comes from, how much.
    float hov = u_interact.x;
    float prs = u_interact.y;
    float act = max(hov, prs);
    vec2 lp = (u_rect.xy + u_interact.zw) / S;

    // Convex squircle bezel -> surface normal.
    float bezel = min(hs.y * 0.72, u_optics.x);
    float bz = max(bezel, 1.0) * 1.45;
    float u = clamp(t / bz, 0.0, 1.0);
    float om = 1.0 - u;
    float om4 = om * om * om * om;
    float slope = min((om * om * om) / pow(max(1.0 - om4, 1e-3), 0.75), 7.0);
    vec3 n = normalize(vec3(g * slope, 1.0));

    // Refraction: n = 1.5, the ray enters straight down.
    vec3 rd = refract(vec3(0.0, 0.0, -1.0), n, 1.0 / 1.5);
    // Pressed, the lens bulges: thicker, a touch of magnification and colour fringing.
    vec2 disp = rd.xy / max(-rd.z, 0.2) * u_optics.y * (1.0 + 0.35 * prs) * 1.35;

    // The slab is a gentle vertical lens.
    vec2 ps = vec2(p.x, q.y * (1.0 - (u_optics.w + 0.04 * prs) * 1.5) + centre.y);
    float k = (u_optics.z + 0.01 * prs) * 0.6;
    vec3 col;
    col.r = backdrop((ps + disp * (1.0 + k)) * S).r;
    col.g = backdrop((ps + disp) * S).g;
    col.b = backdrop((ps + disp * (1.0 - k)) * S).b;

    // Dark or light glass: given, or from the brightness behind (menu bar).
    float dark = u_tint.y;
    if (dark < 0.0) {
        vec3 a = backdrop(vec2(u_rect.x + u_rect.z * 0.2, centre.y * S)) + backdrop(centre * S) + backdrop(vec2(u_rect.x + u_rect.z * 0.8, centre.y * S));
        dark = step(dot(a / 3.0, vec3(0.2126, 0.7152, 0.0722)), 0.6);
    }

    // Vibrancy, tint, milky lift.
    float l = dot(col, vec3(0.2126, 0.7152, 0.0722));
    col = mix(vec3(l), col, u_tint.z);
    vec3 tintC = mix(vec3(1.0), vec3(0.09, 0.09, 0.10), dark);
    col = mix(col, tintC, u_tint.x);
    col += mix(0.055, 0.020, dark);

    // Depth: soft top sheen, darker lower inner edge.
    float ty = clamp((q.y + hs.y) / (2.0 * hs.y), 0.0, 1.0);
    col += (1.0 - ty) * mix(0.040, 0.030, dark);
    float innerK = 1.0 - clamp(u_light.z, 0.0, 1.0);
    col *= 1.0 - 0.12 * exp(-t / 6.0) * clamp(g.y, 0.0, 1.0) * innerK;
    col *= 1.0 - 0.10 * exp(-t / (bz * 0.45)) * innerK;

    vec3 rimCol = mix(vec3(0.96, 0.98, 1.0), clamp(col * 1.5 + 0.12, 0.0, 1.0), u_light.y);

    // Specular rim, light from the top left; with the pointer on the glass the bright arc
    // turns toward the pointer and follows it round the edge.
    vec2 L = normalize(vec2(-0.55, -0.83));
    vec2 toP = lp - centre;
    if (act > 0.0 && dot(toP, toP) > 1e-3) {
        L = normalize(mix(L, normalize(toP), 0.6 * act));
    }
    float facing = dot(g, L);
    float spec = pow(max(facing, 0.0), 1.6) + 0.55 * pow(max(-facing, 0.0), 2.2);
    float hair = exp(-t / 1.1);
    float wide = exp(-t / 5.0);
    float edgeHi = hair * (0.18 + 0.78 * spec) + wide * 0.10 * (0.30 + spec);
    edgeHi *= u_light.x * mix(0.85, 1.0, dark);
    col += edgeHi * rimCol;

    // Release shimmer: a thin band leaves the light point and runs round the rim both ways,
    // fading out where the two halves meet on the far side.
    float sh = u_fx.x;
    if (sh > 0.0) {
        // Positions round the shape as angles of the size-normalised offset, so the band also
        // travels along a pill's straight top and bottom.
        vec2 tp = toP / hs;
        vec2 d0 = dot(tp, tp) > 1e-4 ? normalize(tp) : L;
        float ang = acos(clamp(dot(normalize(q / hs + vec2(1e-5)), d0), -1.0, 1.0));
        float bd = (ang - sh * 3.14159) / 0.26;
        float band = exp(-bd * bd) * pow(1.0 - sh, 1.1) * exp(-t / 1.6);
        col += band * 0.75 * mix(vec3(1.0), rimCol, 0.35);
    }

    // Meniscus: a soft second highlight inside the rim.
    float mx = (t - bz * 0.5) / (bz * 0.2 + 1.0);
    col += exp(-mx * mx) * 0.07 * (0.35 + spec) * u_light.x * rimCol;

    // Illumination from the pointer: a soft glow round it, wider and brighter while pressed
    // ("energised" glass), capped so dark glass does not turn into a white blob.
    if (act > 0.0) {
        float rr = (0.6 + 0.6 * prs) * 2.0 * min(hs.x, hs.y);
        vec2 dv = p - lp;
        float glow = exp(-dot(dv, dv) / (rr * rr)) * (0.05 * hov + 0.16 * prs);
        col += min(glow, 0.12) * mix(vec3(1.0), rimCol, 0.3);
    }

    float gn = hash12(gl_FragCoord.xy) + hash12(gl_FragCoord.xy * 1.7 + 17.0) - 1.0;
    col += gn * u_tint.w;
    col = clamp(col, 0.0, 1.0);

    // MacShell's CornerBorder: a 0.8 px line in a brighter shade of the wallpaper's colour, a
    // bit translucent, fading out towards the top-right and bottom-left corners.
    if (u_border.a > 0.0) {
        float lw = 0.8;
        float dl = abs(sd + lw * 0.5);
        float line = clamp(lw * 0.5 + 0.5 / S - dl, 0.0, 1.0 / S) * S;
        float dd = (hs.x + hs.y) * 0.5;
        float s = clamp((dot(q, vec2(-1.0, 1.0)) + 2.0 * dd) / (4.0 * dd), 0.0, 1.0);
        float e = min(s, 1.0 - s);
        float fade = e < 0.12 ? e / 0.12 * 0.25 : (e < 0.32 ? 0.25 + 0.75 * (e - 0.12) / 0.2 : 1.0);
        float k = clamp(line * fade * min(1.0, 0.72 * u_border.a), 0.0, 1.0);
        if (k > 0.0) {
            // The colour of what is around the glass (a ring just outside it), not the
            // wallpaper's: over a dark app the line turns neutral
            // instead of leaning to a wallpaper colour that is not on screen. The wallpaper
            // colour stays as a small share, so a bright spot scrolling past cannot swing it.
            float dr = min(8.0, 0.25 * min(hs.x, hs.y) + 4.0);
            vec3 acc = vec3(0.0);
            for (int i = 0; i < 12; i++) {
                float a = float(i) * 0.5235988;
                vec2 o = vec2(cos(a) * (hs.x + dr), sin(a) * (hs.y + dr));
                vec3 c = backdrop((centre + o) * S);
                acc += c * c;
            }
            // Not under it: for controls that is their own content (a blue text cursor
            // turned the search field's line blue).
            vec3 local = sqrt(acc / 12.0);
            vec3 base = mix(u_border.rgb, liftBorder(local), 0.92);
            vec3 bc = base + (1.0 - base) * mix(0.55, 0.42, dark);
            col = mix(col, bc, k);
        }
    }

    float a = cov + shadow * (1.0 - cov);
    gl_FragColor = vec4(col * cov, a) * alpha;
}
"#;

/// A black screen corner: drawn in an r x r square, black outside the circle around `u_centre`
/// (the square's inner corner), antialiased over one pixel.
pub const SCREEN_CORNER: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_centre;
uniform float u_radius;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    float d = length(v_coords * size - u_centre) - u_radius;
    float a = clamp(d + 0.5, 0.0, 1.0) * alpha;
    gl_FragColor = vec4(0.0, 0.0, 0.0, a);
}
"#;

pub struct Programs {
    pub screen_corner: GlesPixelProgram,
    pub window_clip: GlesTexProgram,
    pub window_shadow: GlesPixelProgram,
    pub close_button: GlesPixelProgram,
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
            UniformName::new("u_px", UniformType::_1f),
            UniformName::new("u_rect", UniformType::_4f),
            UniformName::new("u_radius", UniformType::_1f),
            UniformName::new("u_optics", UniformType::_4f),
            UniformName::new("u_tint", UniformType::_4f),
            UniformName::new("u_light", UniformType::_4f),
            UniformName::new("u_interact", UniformType::_4f),
            UniformName::new("u_fx", UniformType::_4f),
            UniformName::new("u_shape_a", UniformType::_4f),
            UniformName::new("u_shape_b", UniformType::_4f),
            UniformName::new("u_shape_r", UniformType::_4f),
            UniformName::new("u_border", UniformType::_4f),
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
        let corner = [UniformName::new("u_centre", UniformType::_2f), UniformName::new("u_radius", UniformType::_1f)];
        Ok(Self {
            screen_corner: renderer.compile_custom_pixel_shader(SCREEN_CORNER, &corner)?,
            window_clip: renderer.compile_custom_texture_shader(WINDOW_CLIP, &clip)?,
            window_shadow: renderer.compile_custom_pixel_shader(WINDOW_SHADOW, &shadow)?,
            close_button: renderer.compile_custom_pixel_shader(CLOSE_BUTTON, &[UniformName::new("u_hot", UniformType::_1f)])?,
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
    // Everything outside the frame's rounded rect goes (a client's own shadow margin too), with
    // a one-pixel antialiased edge.
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - u_radius;
    color *= clamp(0.5 - d, 0.0, 1.0);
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

/// Mission Control's close button: a dark round button with a white ×, filling its rect.
/// `u_hot` (0..1) lightens it while the pointer is on it. Premultiplied output.
pub const CLOSE_BUTTON: &str = r#"
precision mediump float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform float u_hot;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float segment(vec2 p, vec2 a, vec2 b) {
    vec2 pa = p - a, ba = b - a;
    float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
    return length(pa - ba * h);
}

void main() {
    vec2 px = v_coords * size;
    float r = min(size.x, size.y) * 0.5;
    vec2 p = px - size * 0.5;
    float d = length(p) - (r - 1.0);
    float disc = 1.0 - smoothstep(-0.75, 0.75, d);
    if (disc <= 0.0) { discard; }
    // Fill, a hairline rim, the cross.
    vec3 fill = mix(vec3(0.16, 0.16, 0.18), vec3(0.30, 0.30, 0.33), u_hot);
    float rim = (1.0 - smoothstep(0.0, 1.2, abs(d + 0.9))) * 0.35;
    float arm = r * 0.36;
    float w = max(r * 0.10, 1.0);
    float x = min(segment(p, vec2(-arm), vec2(arm)), segment(p, vec2(-arm, arm), vec2(arm, -arm)));
    float cross = 1.0 - smoothstep(w - 0.75, w + 0.75, x);
    vec3 c = mix(fill, vec3(1.0), max(rim, cross * 0.95));
    float a = disc * mix(0.88, 0.95, u_hot) * alpha;
    gl_FragColor = vec4(c * a, a);
}
"#;

/// Which backdrop a material refracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frost {
    /// MacShell's Control Center / menu bar pre-blur (Gaussian, ~7 px): a quarter-size step.
    Light,
    /// The full Kawase frost (popovers, MacShell's 28 px top-bar popover blur).
    Full,
    /// No blur, and over the surface rather than under it: control glass refracts the app's
    /// own pixels (toolbar buttons over its content). Sharp, so the symbol the app drew in
    /// the middle stays readable.
    Sharp,
}

/// How one glass region looks: MacShell's liquidglass.frag parameters as its components pass
/// them (lengths in logical px; the renderer scales them).
#[derive(Debug, Clone, Copy)]
pub struct Material {
    /// Cap on the bezel width (MacShell: min(height * 0.36, 26)).
    pub bezel: f32,
    pub thickness: f32,
    pub dispersion: f32,
    pub magnify: f32,
    pub tint: f32,
    /// 1 = dark glass, 0 = light, < 0 = from the brightness behind it.
    pub dark: f32,
    pub saturation: f32,
    pub grain: f32,
    pub rim: f32,
    pub rim_tint: f32,
    pub flat_inner: f32,
    pub shadow: f32,
    /// CornerBorder strength (0 = none).
    pub border: f32,
    pub frost: Frost,
}

/// A GGlass slab of MacShell: `thickness` and `strength` as its components pass them.
const fn gglass(thickness: f32, strength: f32, shadow: f32, flat_inner: f32) -> Material {
    Material {
        bezel: 26.0,
        thickness: thickness * strength * 1.6,
        dispersion: 0.06 * strength * 1.3,
        magnify: 0.05 * strength * 1.6,
        tint: 0.42 * 0.55,
        dark: 1.0,
        saturation: 1.25,
        grain: 0.015 * 0.2,
        rim: 0.45 * 0.25,
        rim_tint: 1.0,
        flat_inner,
        shadow,
        border: 1.0,
        frost: Frost::Light,
    }
}

impl Material {
    /// Glass an app window asked for behind itself (GTK backdrop-filter, Lumen's own windows):
    /// the app draws its own tint; a shallow lens, no shadow or border.
    pub const WINDOW: Material = Material {
        bezel: 10.0,
        thickness: 3.0,
        dispersion: 0.05,
        magnify: 0.0,
        tint: 0.0,
        dark: 1.0,
        saturation: 1.15,
        grain: 0.0,
        rim: 0.15,
        rim_tint: 1.0,
        flat_inner: 1.0,
        shadow: 0.0,
        border: 0.0,
        frost: Frost::Full,
    };

    /// A pane floating inside an app window (a GTK sidebar on glass, as Tahoe's Finder): the app
    /// draws its own tint; a real lens at the edges, a light rim and the wallpaper-tinted
    /// border, no shadow (it sits on the window).
    pub const SIDEBAR: Material = Material {
        bezel: 18.0,
        thickness: 22.0 * 0.8 * 1.6,
        dispersion: 0.06 * 0.8 * 1.3,
        magnify: 0.0,
        tint: 0.0,
        dark: 1.0,
        saturation: 1.2,
        grain: 0.0,
        rim: 0.3,
        rim_tint: 1.0,
        flat_inner: 1.0,
        shadow: 0.0,
        border: 0.6,
        frost: Frost::Full,
    };

    /// Popovers and menus (MacShell's top-bar popovers: strength 1.25, no lens, 28 px blur).
    pub const SLAB: Material = {
        let mut m = gglass(24.0, 1.25, 0.5, 0.0);
        m.magnify = 0.0;
        m.frost = Frost::Full;
        m
    };

    /// A Control Center tile (CCTile: GGlass thickness 22, no shadow, flat inside).
    pub const CLEAR: Material = gglass(22.0, 1.0, 0.0, 1.0);

    /// Small glass buttons and pills (CCBtn / CCPill: thickness 14, strength 0.6).
    pub const BUTTON: Material = gglass(14.0, 0.6, 0.0, 1.0);

    /// A glass control on top of an app's own content (toolbar capsules): BUTTON's lens over
    /// the app's sharp pixels, a light tint, flat in the middle.
    pub const CONTROL: Material = {
        let mut m = gglass(14.0, 0.6, 0.0, 1.0);
        // A narrow, shallow bend: the symbols sit close to the ends of a small capsule and
        // must not be pulled into the rim; little colour fringing for the same reason.
        m.bezel = 9.0;
        m.thickness = 6.0;
        m.dispersion = 0.015;
        m.magnify = 0.0;
        m.tint = 0.10;
        m.frost = Frost::Sharp;
        m
    };

    /// A Control Center page (the Wi-Fi page: thickness 22, shadow 0.45).
    pub const PANEL: Material = gglass(22.0, 1.0, 0.45, 0.0);

    /// The menu bar strip (LGlass: tint 0.42 * 0.6, thickness 16, strength 0.9, white rim, a
    /// shadow; dark or light from what is behind).
    pub const BAR: Material = Material {
        bezel: 26.0,
        thickness: 16.0 * 0.9 * 1.6,
        dispersion: 0.06 * 0.9 * 1.3,
        magnify: 0.05 * 0.9 * 1.6,
        tint: 0.42 * 0.6 * 0.55,
        // MacShell's bar is always dark glass with white ink.
        dark: 1.0,
        saturation: 1.25,
        grain: 0.015 * 0.2,
        rim: 0.45,
        rim_tint: 0.0,
        flat_inner: 0.0,
        shadow: 1.0,
        border: 0.0,
        frost: Frost::Light,
    };

    /// macOS Tahoe's "Show menu bar background": a plain frosted strip, no lens, rim, sheen
    /// line or shadow; dark or light from what is behind it.
    pub const FLAT: Material = Material {
        bezel: 0.0,
        thickness: 0.0,
        dispersion: 0.0,
        magnify: 0.0,
        tint: 0.30,
        dark: -1.0,
        saturation: 1.4,
        grain: 0.0,
        rim: 0.0,
        rim_tint: 0.0,
        flat_inner: 1.0,
        shadow: 0.0,
        border: 0.0,
        frost: Frost::Full,
    };
}

/// The wallpaper's most common colour, lifted for a dark panel (MacShell's menuBorderColor:
/// ImageMagick `-resize 64x64! -colors 8`, the biggest bucket; same hue, saturation held in
/// 0.28..0.75 unless grey, lightness l / 2 + 0.5 in 0.66..0.86). Packed 0xRRGGBB.
static BORDER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x8A9AB5);

pub fn border_colour() -> [f32; 3] {
    let v = BORDER.load(std::sync::atomic::Ordering::Relaxed);
    [((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0]
}

pub fn set_wallpaper_colour(img: &image::RgbaImage) {
    let small = image::imageops::resize(img, 64, 64, image::imageops::FilterType::Triangle);
    // 8 levels per channel; the fullest bucket's mean.
    let mut buckets = std::collections::HashMap::<u32, (u32, [u32; 3])>::new();
    for p in small.pixels() {
        let key = ((p[0] as u32 >> 5) << 6) | ((p[1] as u32 >> 5) << 3) | (p[2] as u32 >> 5);
        let e = buckets.entry(key).or_insert((0, [0; 3]));
        e.0 += 1;
        for i in 0..3 {
            e.1[i] += p[i] as u32;
        }
    }
    let Some((n, sum)) = buckets.values().max_by_key(|b| b.0).copied() else { return };
    let rgb = [sum[0] as f32 / n as f32 / 255.0, sum[1] as f32 / n as f32 / 255.0, sum[2] as f32 / n as f32 / 255.0];
    let (h, s, l) = rgb_to_hsl(rgb);
    let s2 = if s < 0.06 { s } else { s.clamp(0.28, 0.75) };
    let l2 = (l * 0.5 + 0.5).clamp(0.66, 0.86);
    let c = hsl_to_rgb(h, s2, l2);
    let v = ((c[0] * 255.0).round() as u32) << 16 | ((c[1] * 255.0).round() as u32) << 8 | (c[2] * 255.0).round() as u32;
    BORDER.store(v, std::sync::atomic::Ordering::Relaxed);
}

fn rgb_to_hsl(c: [f32; 3]) -> (f32, f32, f32) {
    let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    let l = (mx + mn) / 2.0;
    if mx - mn < 1e-6 {
        return (0.0, 0.0, l);
    }
    let d = mx - mn;
    let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
    let h = if mx == c[0] {
        (c[1] - c[2]) / d + if c[1] < c[2] { 6.0 } else { 0.0 }
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s <= 0.0 {
        return [l; 3];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let f = |mut t: f32| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0)]
}
