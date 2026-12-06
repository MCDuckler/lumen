# Lumen

A Wayland desktop written in Rust, with Liquid Glass built into the compositor's renderer.

On GNOME, glass is bolted on: every glass control copies the screen behind it on its own, and apps
can't see behind themselves at all. Here the compositor owns the whole frame, so glass is one blur of the
scene per frame that any number of regions sample from.

Status: runs as a real session on the laptop panel (udev backend, verified 2026-12-06). See
`PLAN.md` for the full checklist.

- backends: real session (udev/KMS), nested (winit), headless (tests);
- macOS-style window management: centred placement, rounded corners and two-layer shadows,
  spring open animation, maximise/fullscreen/minimise, Super shortcuts;
- XWayland for X11 apps;
- the glass pipeline and the `lumen-shell-v1` protocol;
- shell clients: menu bar, dock, Spotlight launcher, notification banners.

## Keys

| Keys | Does |
|---|---|
| Super+Space | Spotlight launcher (again to close) |
| Super+Q / Super+W | close window |
| Super+M | minimise; the dock brings it back |
| Super+H | hide the app's windows |
| Super+Tab | cycle windows |
| Super+drag | move a window |
| Super+Up / F3 | Mission Control (click a window; Escape leaves) |
| Super+L | lock the screen |
| Super+Shift+3 | screenshot to ~/Pictures/Screenshots |
| Super+Shift+4 | screenshot of a region (drag; Escape cancels) |
| Ctrl+Space | next keyboard layout (layouts come from GNOME's input sources) |
| Ctrl+Alt+F1..F12 | switch console |
| Ctrl+Alt+Backspace | quit Lumen |

## Login session

`sudo session/install.sh` adds Lumen to the GDM session list (`/usr/local/bin/lumen-session`,
`/usr/share/wayland-sessions/lumen.desktop`); logs go to `~/.local/state/lumen/session.log`.
`LUMEN_SCALE` overrides the 1.25 default scale.

## Run

First real-hardware run, from a free text console (Ctrl+Alt+F3, log in):

```sh
cargo build --features udev
./target/debug/lumen-comp --backend udev --scale 1.25 --shell --spawn alacritty --exit-after 60
```

Ctrl+Alt+Backspace quits; `--exit-after` is the safety net. Ctrl+Alt+F2 (or whichever VT your desktop is on)
gets you back.

Development and tests:

```sh
cargo build
# in a window of the current desktop (for development)
./target/debug/lumen-comp --shell --spawn alacritty
# headless, saves frames: tests and screenshots without a display
./target/debug/lumen-comp --backend headless --shell --spawn alacritty --shot 5:out/frame.png
```

`--wallpaper PATH`, `--blur N` (passes; the frost is about 2^N px), `--scale F`, `--size WxH` (headless).
`--help` lists everything.

## How a frame is drawn (`crates/lumen-comp/src/render.rs`)

1. **Backdrop:** the wallpaper, background and bottom layer surfaces, and windows, drawn into a texture.
2. **Blur:** dual Kawase, from full size down to 1/2^N and back up to 1/2 (`glass.rs`, `KAWASE_*`).
3. **Output:** the backdrop, then every glass region drawn with the `GLASS` shader sampling the blurred
   texture, then the top and overlay layer surfaces, which are the content that sits on the glass.

The glass shader is a signed-distance rounded rectangle that adds:

- a bevel band that bends the backdrop towards the centre, with a slight colour split;
- a tint;
- a rim that's brighter where it faces the light;
- a fine inner line;
- a two-layer shadow.

`Material::SLAB` is for floating things (dock, menus) and `Material::BAR` for edge bars. The optics follow
the Liquid Glass UI reference (github.com/bilalgursen/liquid-glass, MIT).

## Protocol: `lumen-shell-v1` (`crates/lumen-protocols/protocols/lumen-shell-v1.xml`)

- **`lumen_glass_v1`:** a client declares glass regions on its surface. Each region has a rectangle, a
  corner radius and a material (`slab`, `bar` or `clear`). Regions are double-buffered and take effect on
  `wl_surface.commit`. For now, glass is only drawn behind top and overlay layer surfaces.
- **`lumen_shell_v1`:** for Lumen's own shell clients. Events tell them when windows are added, change
  app id or title, or close, and which window is focused. The `activate(id)` request brings a window to
  the front.

`--demo` still draws a built-in bar and dock wherever no client provides one.

## Shell clients (`crates/lumen-shell`)

Both are layer-shell clients built on sctk. They draw with tiny-skia, text with ab_glyph in Geist, and
icons with resvg from the GNOME icon theme. `--shell` makes the compositor start both.

- **`lumen-panel`, a 30 px menu bar:**
  - left: the Lumen ring logo, the focused app's name in bold (from its desktop entry), and
    File/Edit/View/Window/Help;
  - right: battery and the clock (`Sun 6 Dec  05:46`).
- **`lumen-launcher`:** Spotlight on glass: fuzzy app search with icons, inline calculator
  (Return copies the result), arrows/Return/Escape.
- **`lumen-notifyd`:** `org.freedesktop.Notifications` server; banners on glass top right, 5 s,
  click runs the default action. Exits if another notification server owns the name.
- **`lumen-dock`, at macOS dimensions:**
  - 48 pt icons with 9 pt padding and 6 pt gaps, 8 pt above the screen edge, corners that follow the
    icons (radius 20);
  - pinned apps are GNOME's `favorite-apps`, then a separator, then running apps that aren't pinned;
  - a dot marks running apps;
  - clicking a running app focuses its newest window; clicking anything else launches it.

## Layout

```
crates/lumen-comp/src/
  main.rs          command line, spawning clients
  state.rs         compositor state, hit testing (layers > windows > layers)
  render.rs        frame pipeline, glass regions, demo wallpaper
  glass.rs         shaders, materials
  backend/         winit (nested), headless (GBM/EGL render node -> PNG), shared frame callbacks + dmabuf
  handlers/        wl_compositor, xdg-shell, wlr-layer-shell, linux-dmabuf, seat, data device, output
  grabs/           interactive move/resize (from smallvil)
  input.rs         pointer/keyboard routing (from smallvil)
```

Based on smithay's `smallvil` example (MIT, `crates/lumen-comp/LICENSE-smithay.txt`).

## Roadmap

1. **M2 (done):** glass protocol, menu bar and dock. Still open in M2:
   - glass behind app windows (needs a backdrop pass per window);
   - dock hover magnification and labels;
   - menu bar text that switches colour on light wallpapers;
   - working menus.
2. **M3, run as a real session (in progress):**
   - **Written:** a `udev` backend (`--features udev`, needs libseat from `pacman -S seatd`):
     - logind seat via libseat, input via libinput, KMS on the primary GPU;
     - a GBM swapchain per output, redrawn only when something changed and paced by vblank;
     - a software cursor (your xcursor theme, or the app's own cursor);
     - Ctrl+Alt+F1–F12 switches VT, Ctrl+Alt+Backspace quits, `--exit-after SECS` quits on a timer.
   - **Still to do:**
     - outputs on a second GPU (the NVIDIA HDMI port);
     - damage tracking under glass, VRR;
     - a GDM session entry;
     - maximised windows that leave room for the menu bar and dock.
3. **M4, windows:**
   - macOS-style server-side decorations (traffic lights);
   - rounded corners and shadows;
   - spring animations: open, minimise to the dock, and menus morphing out of their button;
   - XWayland.
4. **M5, desktop plumbing:**
   - xdg-desktop-portal (screencast via PipeWire, file chooser);
   - a notification daemon, a polkit agent and keyring;
   - settings.

## Lock screen

`lumen-lock` covers every output (ext-session-lock-v1): date, clock, your picture
(`/var/lib/AccountsService/icons/$USER` or `~/.face`), name and a password field. Passwords are
checked with PAM, service `lumen-lock` (installed by `session/install.sh`), else `system-auth`.
Wrong passwords count toward `pam_faillock` like any login.

While locked the compositor draws only the lock surface and sends it all input; if `lumen-lock`
dies the screen stays black and the next key press starts it again. With `--backend udev --shell`,
`lumen-sessiond` locks on `loginctl lock-session` and before suspend.

Note: when Lumen runs from a text console (`tools/tty-run.sh`), Ctrl+Alt+Backspace quits back to
that console's shell, which is logged in. Only a real login session (GDM) is fully protected.
