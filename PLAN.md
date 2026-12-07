# Lumen plan

Goal: a daily-drivable macOS-Tahoe-style Wayland desktop in Rust, with Liquid Glass built into the
compositor. Each phase ends in a state that runs; anything that needs the real screen waits for a TTY run
by the user (`tools/tty-run.sh`), and everything else is tested headless or nested in the gnome-glass
harness.

Status legend: [x] done, [~] in progress, [ ] open, (hw) needs a real-hardware run.

## Phase A: compatibility (apps behave)
- [x] xdg-shell, layer-shell, linux-dmabuf, shm, seat, data device, output/xdg-output
- [x] xdg-decoration (ask clients to draw their own; macOS look comes from our corners/shadows)
- [x] viewporter + fractional-scale-v1 (crisp apps at 1.25)
- [~] presentation-time, single-pixel-buffer, cursor-shape (single-pixel + cursor-shape done)
- [x] primary selection, wlr-data-control (clipboard managers)
- [x] xdg-activation (focus requests from launchers and notifications)
- [~] pointer-constraints + relative-pointer (games), keyboard-shortcuts-inhibit, idle-inhibit (all but idle-inhibit)
- [x] XWayland (IDEA, Steam, older apps): X11 WM, focus via WM, clipboard bridge, names in dock (glxgears verified headless; no X11 resize grab yet)
- [ ] text-input / input-method (later)

## Phase B: window management, macOS-style
- [x] new windows centred on the usable area (below the menu bar, above the dock)
- [x] maximise / fullscreen / minimise requests, honouring exclusive zones
- [x] unmap handling: focus falls back to the next window; the menu bar updates
- [x] keybindings: Super+Q close, Super+W, Super+Tab app switcher, Super+H hide, Super+M minimise,
      Ctrl+Space keyboard layout, Super+drag move, Super+right-drag resize
- [x] dock: minimised windows restore on click; launch bounce until the window maps (verified nested 2026-12-06)
- [x] multi-window per app: dock click cycles

## Phase C: the look
- [x] window corners (rounded clip in the shader) and macOS window shadows (SDF, two layers,
      stronger on the focused window)
- [~] spring animations: window open (done; `LUMEN_ANIM_SLOW=10` slows it for tests) (scale 0.9 to 1 with fade); minimise/restore shrink into the dock centre + fade (done, headless-verified; `LUMEN_TEST_MINIMIZE=4,8`); minimise aims at the app's own dock icon (lumen_shell_v1.set_icon_rect, v2); close: last picture (owned copy) fades + shrinks 8 %, 0.2 s (`LUMEN_TEST_CLOSE=4`)
- [~] glass behind app windows: ext-background-effect-v1 (GTK 4.24 backdrop-filter) → cached x-ray blur of wallpaper+desktop layers under the region (one rounded rect per surface); other windows do not show through yet
- [x] adaptive menu bar ink: compositor measures blurred backdrop luma under each glass layer (every 250 ms, GPU readback) → lumen_glass_v1.backdrop (v2); panel eases white↔near-black with hysteresis (150/172). Headless-verified. Open: open-menu title pill still white; adaptive glass tint
- [x] wallpaper from GNOME's picture-uri by default
- [~] dock name labels on glass (done, verified nested); magnification open (macOS default is off)

## Phase D: shell
- [x] menu bar menus: lumen-menu (glass dropdowns, title pill, hover-switch, arrows/Return/Escape); app/File/Edit/View/Window/Help; commands via lumen_shell_v1 v3 window_action (close/minimise/zoom/fullscreen/hide/quit/front + Edit shortcuts sent as keys, Ctrl+Shift for terminals). Headless-verified render + Zoom (`LUMEN_TEST_ACTION=9:2`, `LUMEN_TEST_MENU_ROW`); clicks need hardware
- [x] Control Center popover (`lumen-control`, menu bar button): Wi-Fi, Bluetooth, dark mode, energy mode, brightness via logind, volume; open/Escape verified nested, toggles not clicked (system-wide)
- [x] calendar popover from the clock (`lumen-calendar`, arrows/T/Escape)
- [x] notification daemon (org.freedesktop.Notifications) with glass banners (`lumen-notifyd`, verified on a private bus)
- [x] Spotlight-style launcher (Super+Space): apps + calculator (`lumen-launcher`); keyboard verified nested 2026-12-06; file search later
- [ ] screenshots (wlr-screencopy / ext-image-copy) and screen-cast via xdg-desktop-portal-wlr

## Phase E: session and hardware
- [x] udev backend: libseat/logind, libinput, KMS primary GPU, vblank paced, damage-gated redraw (hw ok:
      eDP-1 2560x1600@240, 2026-12-06)
- [ ] robust VT switching (no page flips while paused)
- [~] session entry: `session/lumen-session` + `lumen.desktop`, `sudo session/install.sh` (written, not installed)
- [ ] (hw) second GPU outputs: NVIDIA HDMI via render-on-Intel + copy (MultiRenderer)
- [~] blur only around glass + skip the blur when nothing under glass changed (done: 2560x1600 median ~2.8 ms, p95 <4 ms on low-power GPU, `LUMEN_PROFILE=1` headless); scene drawn straight into the output, glass areas blitted (2560x1600 median 1.7 ms, p95 2.3 ms headless; `LUMEN_NO_DIRECT=1` = old path; udev path unverified); output damage tracking open
- [~] hotplug on the primary GPU (udev Changed → rescan; scale by pixel density; eDP first, side by side) — hw-untested
- [ ] VRR. Done: Settings › Displays (scale + arrangement per output, `display.NAME = [SCALE] [left|right|above|below]`); panel on external outputs (dock stays on the main display, as macOS)
- [x] lock screen: ext-session-lock-v1 + `lumen-lock` (PAM, macOS layout), Super+L; verified headless + nested with a debug test password
- [x] logind: `lumen-sessiond` locks on `loginctl lock-session` and before suspend (delay inhibitor); udev sessions only; signal path untested (would lock the host GNOME)
- [x] idle lock after 300 s (`--idle-lock`, udev only), idle-inhibit protocol honoured
- [x] Mission Control (Super+Up / F3 / Mission Control key): tiles glide out with a spring, desktop dims, hover outline, click to pick, Escape leaves (headless-verified; clicks/hover untested)
- [x] wp_presentation (udev: vblank HW timestamps + seq; headless/winit: now; GTK gets `presented`)
- [x] macOS title bars for undecorated X11 windows (titlebar.rs: lights close/min/zoom, drag; verified nested with glxgears)
- [x] X11 edge resize (_NET_WM_MOVERESIZE → X11ResizeGrab; untested: needs a CSD X11 app)
- [x] wlr-screencopy v3 (shm; full output + region; refused while locked); `lumen-grab` test client (headless-verified); portal config lumen-portals.conf → xdg-desktop-portal-wlr (needs install)
- [x] Super+Shift+4 region screenshot: crosshair, drag, Escape/right-click cancels (headless-verified via `--shot SECS:region:…`/`release`)
- [x] Super+Shift+3 screenshot → ~/Pictures/Screenshots/"Screenshot <date> at <time>.png", no pointer, notification (headless verified via `--shot SECS:screenshot`; winit orientation unverified)
- [x] displays off (DPMS) 20 s after the idle lock, on at input (udev; unverified on hardware)
- [ ] ext-idle-notify for clients (needs loop data = Lumen or a forwarding impl)
- [~] touchpad gestures: swipe/pinch/hold forwarded to clients; 3-finger up/down = Mission Control (unverified on hardware); spaces swipe later


## Integrations (2026-12-06) — plans in plans/
- AirDrop (LocalSend-compatible "Drop"): plans/airdrop.md
- WetOwl Desk + plain playback + MPRIS Now Playing: plans/wetowl.md
- Photoshopper3000 as Lumen's Photos app: plans/photoshopper.md
- Done so far: desk L1 (shuffle/repeat/fade/transport) + L3 (MPRIS), Lumen N1 (Now Playing tile) + N2 (media keys); notification action buttons; AirDrop P1 receive (lumen-drop); Photoshopper P1 launcher + entry, --import.
- Round 2: AirDrop P2 (lumen-share sheet, send, CC tile, Open With + screenshot Share), lock-screen Now Playing (N3), tray host (N4), Photoshopper SD-card banner (P3); banners with buttons stay 60 s.

## Round 6 (2026-12-06, autonomous; in this order)
1. [x] App switcher (switcher.rs, headless-verified LUMEN_TEST_SWITCH=secs:steps:commit) (Super+Tab, macOS Cmd+Tab): glass panel of app icons in recently-used order, Tab/Shift+Tab/arrows move, releasing Super picks (raises all the app's windows), Escape cancels. Compositor-owned (instant, no client race), drawn with tiny-skia + glass region.
2. [x] Volume / brightness / keyboard-light HUD on media keys (macOS OSD, glass, auto-hide) + the keys actually change the values.
3. [x] Dock context menu (right-click / long-press): window list, Show/Hide, Quit, Keep in Dock / Remove from Dock (pinned list saved in ~/.config/lumen/dock.conf).
4. [x] Window snapping (snap.rs; LUMEN_TEST_SNAP=preview:snap headless-verified; real drag unverified): drag a window to the left/right edge = half screen, top = maximise, with a glass preview; drag away restores size (Sequoia tiling).
5. [x] Notification Center: clicking the clock shows today + notification history on glass (calendar on top, past banners below).
6. [~] Efficiency: frames already only on change; GPU ~1.8 ms/frame headless (Arc). Added LUMEN_PROFILE frames/s + CPU ms log on udev (tty-run sets it). TODO from hardware data: direct scanout for fullscreen, damage-limited redraw.
7. [x] Small polish: open-menu title pill follows the adaptive ink; Super+C/V/X/Z/A as copy/paste (Cmd-like, terminal-aware; setting).
8. [x] Hardware checklist (CHECKLIST.md) doc for the user (everything unverified, one tty-run pass).

## Next up
- Activities (GNOME-style, macOS look): Super tap / top-left hot corner / Super+Space / F3 / 3-finger swipe open the window overview with the search field on top (lumen-launcher --overview, droplet-in, widening + results panel spring, melts out); overview on a velocity-preserving spring. Headless-verified (`LUMEN_TEST_ACTIVITIES=10,14 LUMEN_TEST_QUERY=te`); Super tap + hot corner + clicks need a hardware run
- server-side decorations: Wayland apps that ask (alacritty, Qt) get our macOS title bar (verified headless); GTK keeps its own header bar
- HDMI on the NVIDIA GPU (needs a hardware session with the user)
- verify screen sharing in a real session (xdg-desktop-portal-wlr + browser/OBS); dmabuf screencopy for cheaper casts

## Phase F: polish
- [~] Mission Control done; spaces (virtual desktops) open
- [x] settings app (lumen-settings: wallpaper, frost, lock timer, trackpad, keyboard → ~/.config/lumen/settings.conf, live reload)
- [x] Liquid Glass controls (liquid.rs: glass-lens knobs, droplet segmented, springs) — Settings, Control Center (swelling sliders + glass bead, pressable tiles), launcher (spring selection), calendar chevrons, lock pill, menu-bar hover, dock (spring hover lift, press sink/dim, label rim), notifications (glass close button on hover, stay while hovered) done
- [x] crash safety: panel/dock/notifyd restart when they crash (2 s check)
