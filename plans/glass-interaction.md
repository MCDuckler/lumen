# Interactive Liquid Glass: controls that respond, borders that match, shapes that morph

Status: plan, 2026-12-09. Scope: lumen-comp (shader, protocol), lumen-ui (GPUI apps: Files,
later Notes/Preview), lumen-shell Control Center (quick settings), shared motion constants.

## What is wrong today (measured in the code)

| Area | Today | Reference |
|---|---|---|
| lumen-ui capsule buttons (Files toolbar) | Static glass. Lumen gets rectangles only; hover/press change nothing but a flat `HOVER`/`PRESSED` fill under the glass. | Tahoe interactive glass: scales, bounces, shimmers on touch/hover, illumination spreads from the pointer. |
| Segmented control (icons/list switcher) | Selected segment is a fill; switching jumps. | Tahoe/MacShell: the selection is its own glass lens that slides (stretching), grows and turns clear while held, and can be dragged. |
| Control Center tiles | Held = glass rect **shrinks 3 %** (`k = 0.03 * held`), `held` unused in drawing; hover = 2.5 % white. | MacShell PlayerBtn: press scale 0.86 + OutBack (glyph buttons); GlassSwitch/Slider: knob grows (+0.5h / +0.26h), turns into a lens, OutBack overshoot 2.4. |
| Border (CornerBorder) colour | One global colour: wallpaper's dominant 8-level bucket, lifted (`glass::set_wallpaper_colour`). Same everywhere, even over a dark window that hides the wallpaper → blue-ish line over grey UI. | Should come from what is actually behind/around the glass. |
| Search button → field | Swaps instantly (button capsule replaced by a 220 px capsule). | Smooth morph: width/radius spring, icon glides, field fades in; Tahoe merges/splits neighbouring glass like liquid (GlassEffectContainer, ~40 pt spacing). |
| Motion | lumen-shell `liquid::Spring` (stiffness/damping per call site); lumen-ui has none. | MacShell `Spring.qml`: Apple's damping ratio + response, retargetable (keeps velocity). |

## Design principles

1. **One motion model** (Apple springs: `response` seconds, `damping` ratio; retargeting keeps
   position and velocity). Bounce only when the gesture carried momentum (flick, release of a
   drag, press release); appear/disappear critically damped.
2. **Client owns geometry, compositor owns light.** Apps animate their own shapes (rect, radius,
   scale) because they also move the label/icon inside. Lumen renders the optics that depend on
   the pointer and the scene: illumination, rim highlight, lens strength, border colour.
3. **Glass restraint stays** (memory: glass only for floating controls, sidebars, menus): this
   plan makes existing glass alive, it does not add glass to toolbars/content.
4. Everything has a **reduced-motion** path (settings.conf `reduce_motion = true`: springs snap,
   no shimmer, illumination static).

## P0 Foundations

### P0.1 `lumen-motion` crate (in the lumen repo, used by lumen-shell and lumen-ui)
- `Spring { value, velocity, target, response, damping }`, `step(dt)` with sub-steps ≤ 4 ms and
  dt clamp 50 ms (port of MacShell Spring.qml), `retarget`, `snap`, `settled()`.
- `Springs<K>` keyed map + `moving()`; `Spring2`/`SpringRect` helpers for points and rects.
- Named presets (tuned against MacShell captures, P6):

  | preset | response | damping | use |
  |---|---|---|---|
  | `HOVER` | 0.18 | 1.0 | hover highlight in/out |
  | `PRESS` | 0.22 | 0.85 | press down |
  | `RELEASE` | 0.38 | 0.62 | spring back after press (one visible bounce) |
  | `LENS_LEAD` / `LENS_TRAIL` | 0.26 / 0.40 | 0.70 / 0.90 | sliding selection: edges on separate springs → stretch (MacShell GlassSwitch: lead 300 ms OutBack 1.7, trail 440 ms OutBack 0.9) |
  | `MORPH` | 0.40 | 0.84 | search ↔ field, popover open, tile → detail |
  | `FADE` | 0.20 | 1.0 | content crossfades |
- Migrate `liquid::Spring` call sites to presets (behaviour-preserving first, then retune).
- `reduce_motion` read from settings.conf (shell) / `LUMEN_REDUCE_MOTION` + settings file (apps).

### P0.2 Protocol: lumen_glass_v1 version 7, per-region interaction
- New request appended **last** (opcode rule): `region_state(hover: fixed, press: fixed,
  light_x: fixed, light_y: fixed)` — applies to the region added just before it; `light_*` in
  region-local logical px (pointer position, or press point). Absent = idle.
- Optional `group(id: uint)` request (P3.3) also appended, same "applies to last region" rule.
- Server: store per region; `GlassRegion` gains `interact: [f32; 4]`, `group: u32`.
- lumen-ui `glass.rs`: bind 6..=7, send state only to v7; lumen-shell layer surfaces the same.

### P0.3 Shader: interaction terms (GLASS shader, `u_interact` vec4 + `u_light_pt` vec2)
- **Illumination:** radial glow from the light point: `exp(-d²/(r²))`, r ≈ 0.6·min(w,h) growing
  to 1.2· while pressed; strength `0.05·hover + 0.16·press`, white mixed with rimCol. Over dark
  glass it reads as "energised", not as a white blob (cap luminance add at 0.12).
- **Rim follows the pointer:** light direction `L` blends from the fixed top-left to the
  direction centre→pointer by `hover` (0.6 max), so the bright arc of the rim slides round the
  edge as the pointer moves — the main "reacts to mouse movement" cue on macOS.
- **Lens flex while pressed:** thickness × (1 + 0.35·press), magnify + 0.04·press (the glass
  bulges); dispersion + 0.01·press.
- **Shimmer on release:** client sends `press` decaying through the RELEASE spring; shader adds a
  thin bright band travelling along the rim driven by `press` velocity sign → no time uniform
  needed (stateless shader).
- Unit-tested numerically like the MacShell port (numpy sim of the formula vs readback).

## P1 Border and rim colour from what is on screen

Root cause: `border_colour()` is global (wallpaper). Fix: compute it **per region from the
backdrop the glass is drawn over**, keep MacShell's look (same lift rule) when the wallpaper is
what is behind it.

- **Sampling (shader, no new pass):** the glass pass already has the blurred backdrop
  (`light`/full Kawase texture). Take 12 taps on a ring just outside the shape (distance
  max(10 px, 0.35·h)) + 4 inside, from the most-blurred level; average in linear light.
  Outside taps matter most: the border should match the surroundings, which is what the eye
  compares it with.
- **Colour rule (port of `set_wallpaper_colour` to GLSL):** HSL; saturation held 0.28..0.75
  unless < 0.06 (grey stays grey); lightness `l/2 + 0.5` clamped 0.66..0.86. Over a dark grey
  app this gives a neutral light-grey line instead of the wallpaper's blue; over the wallpaper
  it gives (almost) today's colour.
- **Blend for stability:** `border = mix(wallpaperColour, localColour, w)`, `w` = 0.85 (tunable)
  so a single bright pixel scrolling under the toolbar cannot flip the hue; plus per-region EMA
  on the compositor side keyed by (surface, region index), τ ≈ 150 ms, for content scrolling
  under controls (no flicker). Regions without a key (first frame) start at the sampled value.
- **rimCol** already derives from the refracted local colour — keep, but feed it the same local
  average so rim and border agree.
- Applies to every material with `border > 0` (Control Center tiles, CC panel, menus, controls).
- **Checks:** screenshots of the Files toolbar capsules over (a) dark Files content,
  (b) white web page, (c) wallpaper only; CC over wallpaper vs over a maximised dark window;
  assert hue/saturation of the border line pixels (numeric, not by eye): over grey content
  saturation < 0.08.

## P2 Interactive controls in lumen-ui (Files first)

State per control (ElementId + window) in a lumen-ui thread-local map: hover spring, press
spring, light point (spring-smoothed, response 0.12), drag offset, plus geometry springs.
`window.request_animation_frame()` while any spring moves; otherwise idle (no 120 Hz polling).

| Interaction | Behaviour | Values |
|---|---|---|
| Hover enter/leave | glass brightens a touch, rim arc turns toward the pointer, follows it while moving | HOVER; illumination 0.05 |
| Press | the button's glass **grows** (Tahoe glass buttons expand; MacShell's 0.86 shrink is for bare glyph buttons and stays for those), illumination blooms from the press point, lens flexes | scale 1.0 → 1.08 (PRESS), icon scale 1.0 → 0.94 (label sinks into the lens) |
| Release | springs back with one bounce + rim shimmer | RELEASE |
| Press + drag off | glass is pulled toward the pointer elastically (rubber band, max 6 px, tension `d·(1 - 1/(1+|d|/40))`), release outside cancels with spring back | RELEASE |
| Segmented control | selection = separate glass lens (control material, clear while held: +0.5h width, +0.26h height like GlassSwitch); click: lens slides with lead/trail edges (stretch), drag: follows the pointer, snaps to the nearest segment on release, flick honoured by velocity | LENS_LEAD/TRAIL |
| Keyboard activation | same press/release animation without the drag | — |
| Disabled | no response, 45 % opacity (MacShell) | — |

Implementation steps:
1. `lumen_ui::interact` (state map + springs + event handlers to attach to a `Stateful<Div>`).
2. `capsule_button` / `capsule` use it; `glass::region_with(rect, radius, material, state)`
   sends `region_state`; scaled rect computed from the spring (centre-anchored).
3. `segmented(id, items, selected)` component replacing the hand-made view switcher; lens is its
   own region drawn over the capsule (two control regions; inner one smaller radius).
4. Solid fallback without Lumen v7: same geometry motion, a soft radial highlight drawn by GPUI.

## P3 Morphing and shape transitions

### P3.1 Search button ↔ search field (Files; pattern reusable)
- One element whose width/radius are springs (MORPH): 32 px circle → 220 px pill.
- Contents: magnifier glides from centre to the left inset (same spring), text field fades in
  after 60 ms (FADE) and gets focus at once; closing reverses, field fades out first.
- Neighbours (title, view switcher) reflow every frame through flex — no layout animation
  needed because only this element's width animates.
- Escape/close button: scales in from 0.6 with the field.

### P3.2 Generic `Morph` helper in lumen-ui
`morph(id, from: Shape, to: Shape, progress spring)` → interpolated rect + radius + per-child
opacity; used for search, menu open (menu grows from the click point: scale 0.92 → 1 + fade,
MORPH, anchored at the anchor rect corner), Quick Look (card grows from the tile's rect, image
cross-fades from the thumbnail).

### P3.3 Liquid merge/split (GlassEffectContainer equivalent) — compositor
- Regions with the same `group` id are rendered **together**: one draw over the union bounds,
  shape = smooth-min (k ≈ 10 px) of the group's rounded-box SDFs, so shapes closer than ~2k
  visibly fuse with a liquid neck, and separate as they move apart.
- Shader takes up to 8 rects per draw (uniform array), normal/refraction from the combined SDF
  gradient (numeric gradient of the smooth-min, or analytic blend).
- Uses: search capsule splitting off / merging into the view-switcher capsule on open/close;
  segmented lens leaving its track while dragged; CC tile → detail panel; dock folder stacks
  later.

## P4 Control Center (quick settings)

- Tiles: replace the 3 % shrink with P2 behaviour on the tile glass (grow 1.03 for large tiles,
  1.08 for 1×1 buttons and pills; illumination from the press point; rim follows pointer on
  hover) via the same `region_state` (lumen-shell sends it for its layer surface).
- Toggle circles: on/off fill blooms from the press point (radial wipe, RELEASE spring with
  overshoot), glyph colour crossfade (FADE).
- Sliders: keep the liquid knob; add rubber-banding past the ends and stretch along fast
  drags (lead/trail on knob edges), knob lens grows while held (already) with OutBack overshoot.
- Detail morph (tile → panel) keeps its rect lerp but moves to MORPH preset + P3.3 grouping so
  the tile flows into the panel instead of cross-fading.
- Glyph-only buttons (media prev/play/next): MacShell PlayerBtn exactly: scale 0.86, opacity
  0.6, 180 ms OutBack.

## P5 Also benefits (after the above, small)
- lumen-ui context menus: open morph (P3.2), hovered row = soft glass highlight that slides
  between rows (spring) instead of a jumping accent fill.
- Dock icon press: shrink 0.9 + release bounce; menu bar status items hover glass.

## P6 Verification and tuning

- Headless input additions (lumen-comp `--shot`): `move:X,Y`, `down:X,Y`, `up:X,Y`, and
  `burst:START,COUNT,INTERVAL_MS` screenshots for motion sequences; `tools/contact-sheet.py`
  to lay frames out for review.
- Reference captures: MacShell in nested Hyprland (memory: `qs` inside the gnome-glass harness)
  for GlassSwitch/Slider/PlayerBtn press sequences at the same frame times; compare curves
  (lens width over time) numerically, tune presets until within ~1 frame.
- Border colour checks from P1 (numeric hue/saturation asserts).
- Perf: interaction must not set the global `animating` flag (240 Hz full redraw trap noted in
  live-wallpaper plan); only the surface's damage + the region redraw. Measure frame time in
  the headless backend with 20 animated controls.
- Live check needs a relogin (session runs target/release); headless first.

## Order and rough size

1. P0.1 motion crate + migrate CC springs (small)
2. P1 border from screen (shader + EMA; small–medium) — independent, visible win
3. P0.2/P0.3 protocol v7 + shader interaction terms (medium)
4. P2 lumen-ui interactions + segmented lens (medium)
5. P3.1/P3.2 search morph + menu/Quick Look morphs (medium)
6. P4 Control Center (medium)
7. P3.3 liquid merge (largest: multi-rect SDF draw) 
8. P5 extras, P6 throughout

## Decisions taken (change if wrong)
- Glass buttons **grow** on press (Tahoe); bare glyph buttons **shrink** (MacShell PlayerBtn).
- Border = mostly local colour (85 %), wallpaper colour only as a stabiliser.
- Reduced-motion switch is part of the work, not optional.

## Status (2026-12-09)

Built and headless-verified, committed (live after a relogin):
- P0.1 lumen-motion (presets least-squares fitted to MacShell's OutBack curves, see the
  commit); P0.2 v7 `set_region_state`; P0.3 glow / rim toward pointer / press bulge; release
  shimmer (v8 `set_region_shimmer`, lumen-ui and CC).
- P1 border from on-screen colour.
- P2 lumen-ui `interact` + `glass::region_live` + `controls::segmented` lens.
- P3.1 search morph; P3.2 menu open morph + sliding highlight, Quick Look grows from its tile
  (no generic `Morph` type: `interact::animate` + per-site lerps were enough).
- P3.3 v8 `set_region_group`: pairs melt by smooth-min (MELT 14 px). Used by the segment lens
  dragged out of its track. CC tile -> panel grouping not done (the panel already starts on the
  tile, so a merge adds little).
- P4 CC tiles light/swell, toggle bloom, slider rubber band, knob lead/trail stretch, PlayerBtn.
- P5 dock press 0.9 + bounce. Menu-bar hover glass dropped (macOS shows none on hover).
- P6 headless move/down/up inputs; frame time flat while interacting (median ~2.7 ms);
  reduced motion verified; curves compared numerically with MacShell's QML easings and fitted.
  Not done: burst helper, reduce-motion switch in Settings (settings.rs belongs to another
  session).
