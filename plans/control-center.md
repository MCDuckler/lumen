# Control Center: GNOME's quick settings, macOS's look

Goal: at least everything this GNOME 51 session's quick settings offers (with its extensions),
drawn as macOS Tahoe's Control Center: glass modules on a grid; a module with more to it opens
**in place** into a detail panel (spring morph of the tile into the panel, back with Escape,
the chevron or a click outside the detail).

## Inventory (GNOME session, 2026-12-06)

| GNOME quick settings | Source | Lumen now |
|---|---|---|
| Wi-Fi toggle + network list, connect (password prompt), "All Networks", Wi-Fi settings | NetworkManager | toggle only |
| Wired status | NM | — |
| Bluetooth toggle + paired devices (connect/disconnect, battery) | BlueZ | toggle only |
| Power Mode (Performance / Balanced / Power Saver) menu | power-profiles-daemon | cycling tile |
| Night Light toggle | gsd-color | — |
| Dark Style toggle | gsettings | yes |
| Airplane Mode | rfkill | — |
| Screenshot / screen recording button | shell | keys only |
| Output volume + output device chooser | PipeWire | slider only |
| Microphone volume (+ input chooser) | PipeWire | — |
| Brightness slider | backlight | yes |
| Battery % + time left | UPower | menu bar only |
| Settings, Lock, Power menu (Suspend / Restart / Power Off / Log Out) | shell | — |
| Background apps | portal | — (optional, P7) |
| Media Sleep Timer (sleep-timer@ddnce: pause MPRIS after N min) | own extension | — |
| Shutdown Timer (suspend / power off after N min) | ShutdownTimer@deminder | — |
| Do Not Disturb (in GNOME's calendar) | shell | Focus tile (done) |
| Keyboard backlight (asus::kbd_backlight) | not in GNOME QS | — (bonus) |

## Look (macOS Tahoe)
- Panel 340 wide stays; grid of 2-wide tiles + rows of round 1×1 buttons (Airplane, Night
  Shift, Screen Recording, Screenshot, Keyboard light) as macOS's small modules.
- Tiles with detail get a chevron hit area (right third); the tile's left (icon) toggles.
- Detail panel: the tile's rect springs to the full panel; content fades in; header with the
  module glyph, title, its own toggle on the right; list rows (glass hover pill, checkmark for
  current, spinner while connecting); footer "… Settings…" row.
- Text entry for a Wi-Fi password inside the detail (keyboard focus is already exclusive).

## Phases
- **P0 structure**: control.rs → `bin/control/{main,detail,net,bt,audio,power,timers}.rs`;
  `View::{Grid, Detail(Module)}` with a morph spring; a `ListRow` widget (title, subtitle,
  trailing check/spinner/battery, hover/press springs); worker jobs keyed per module.
- **P1 Wi-Fi**: list via `nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY dev wifi list --rescan auto`
  (on a thread, every 8 s while open); signal bars glyph; lock for secured; known networks
  (`nmcli -t -f NAME,TYPE con show`) connect with `con up`; unknown secured → password field
  → `nmcli dev wifi connect SSID password P`; disconnect current; Wired row when ethernet is
  connected; "Wi-Fi Settings…" → `gnome-control-center wifi` when installed.
- **P2 Bluetooth**: paired devices (`bluetoothctl devices Paired` + `info` for Connected,
  Icon, Battery Percentage); click toggles connect; icon per kind (headphones, mouse,
  keyboard, phone); "Bluetooth Settings…".
- **P3 Sound**: output list (wpctl status sinks incl. bluez, `wpctl set-default ID`); input
  list + microphone slider (`wpctl set-volume @DEFAULT_AUDIO_SOURCE@`); mute toggles;
  detail opened from the Sound slider's chevron.
- **P4 Display & lights**: Display detail from the brightness slider: Dark Mode, Night Shift
  (compositor: colour temperature in the final pass, `night_shift = on`, `night_temp`, with
  a warmth slider; sunset schedule later), Keyboard Brightness slider (logind SetBrightness
  on leds/asus::kbd_backlight), True Tone n/a.
- **P5 Energy**: Energy detail: three choices with checkmark; battery %, state, time left
  (UPower via `upower -i`); "Battery Settings…".
- **P6 Small modules + system row**: round buttons Airplane Mode (`rfkill block/unblock all`;
  state from rfkill), Night Shift, Screen Recording (starts it: `lumen-ctl record` via the
  flag-file contract below), Screenshot (region), Keyboard light. Bottom row: battery,
  Settings (lumen-settings), Lock (Super+L path), Power (detail: Sleep, Restart, Shut Down,
  Log Out — the last three confirm with a second click, as macOS's dialog would).
- **P7 Timers**: "Timers" detail: Media Sleep Timer (15/30/45/60/90 min, or end of track;
  pauses every MPRIS player) and Shutdown Timer (Sleep / Shut Down after N); a small daemon
  role in lumen-control? No — `lumen-timer` binary (systemd-run --user transient unit)
  so it survives Control Center closing; menu bar shows a timer glyph with minutes left.
- **P8 Background apps** (optional): apps with tray items or MPRIS but no window, with Quit.

## Compositor contracts
- Screen recording/screenshot from a client: the compositor watches
  `$XDG_RUNTIME_DIR/lumen-request` (one word: `record`, `screenshot-region`, `lock`) like the
  recording flag; removed after reading.
- Night Shift: settings.conf `night_shift`, `night_temp` (K), read by reload_settings; the
  final output pass multiplies by the white point of that temperature (cheap, all backends).

## Testing
Headless with `LUMEN_CC_DRY=1` (no system changes) + `LUMEN_CC_OPEN=wifi|bt|sound|display|
energy|power|timers` to open a detail directly; fake data via `LUMEN_CC_FAKE=1` for lists that
would otherwise need hardware state (Wi-Fi scan, BT devices). Real nmcli/bluetoothctl/wpctl
calls only read in tests.

## Progress (2026-12-06)
- [x] P0 structure: bin/control/{main,data,detail}.rs; morph spring (tile → panel, grid fades
  via Canvas::fade); rows (section, item, slider, chips, password).
- [x] P1 Wi-Fi: known/other lists, signal + lock, connect known/open, password field + Join,
  disconnect current, Wired row, header switch, "Wi-Fi Settings…".
- [x] P2 Bluetooth: paired devices with kind glyph, connected first, battery %, connect toggle.
- [x] P3 Sound: outputs + inputs (wpctl set-default), microphone slider.
- [x] P4 Display: Dark Mode, Night Shift (+ warmth slider; compositor sets CRTC gamma, udev
  only, neutral again on exit/VT switch), keyboard brightness (logind leds).
- [x] P5 Energy: battery %, state, time; three modes with check.
- [x] P6 round buttons (Dark, Night Shift, Airplane, Record, Screenshot) + bottom row (battery,
  Settings, Lock, Power detail with confirm-by-second-click). Compositor reads
  `$XDG_RUNTIME_DIR/lumen-request` (record, screenshot, screenshot-region, lock, logout).
- [x] P7 Timers: Pause Media / Sleep / Shut Down after 15–90 min (systemd-run --user transient
  timers, end time in `$XDG_RUNTIME_DIR/lumen-timer-KIND`); menu bar shows a stopwatch + minutes.
- [x] Scrolling long lists (Widget::scroll), "Connecting…" spinner, Night Shift schedule
  (`night_shift = auto`, 21:00–07:00; "Turn On Every Night" in Display).
- [x] P8 background apps (Energy panel: "Running in the Background", tray items + MPRIS players without a window, Quit = MPRIS Quit or SIGTERM to the bus owner); [ ] real sunset times (needs location); "end of track" media timer.
- Untested on hardware: clicks in detail rows, password entry, gamma, real timers.
