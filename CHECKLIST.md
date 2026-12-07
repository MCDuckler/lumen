# Lumen hardware checklist

One console run covers everything below that has only been tested headless or nested.

    Ctrl+Alt+F3, log in, then:
    ~/IdeaProjects/lumen/tools/tty-run.sh 300

Ctrl+Alt+Backspace quits early. Afterwards `out/tty-run.log` has the details
(including `profile: N frames/s` lines every 5 s).

## Activities (Super)
- [ ] Tap Super: windows glide into a grid, search pill appears.
- [ ] Type: results drop down; Return launches; Escape clears, Escape again closes.
- [ ] Click a window: it comes forward, Activities closes.
- [ ] Push the pointer into the top-left corner: opens once; again only after leaving the corner.
- [ ] Double-tap Super quickly: reverses smoothly.
- [ ] Three-finger swipe up / down.

## App switcher (Super+Tab)
- [ ] Super+Tab, let go fast: switches to the previous app without the panel showing.
- [ ] Hold Super, Tab several times: panel shows, selection moves; Shift+Tab goes back.
- [ ] Q while holding: quits the selected app. Escape cancels.

## Menu bar
- [ ] Click File / Edit / Window / the app name: glass menu under the title.
- [ ] With a menu open, slide across the bar: menus switch.
- [ ] Edit › Copy / Paste in a text field; in Alacritty (should not interrupt).
- [ ] Window › Zoom; Window › Minimize.
- [ ] Super+C / Super+V / Super+Z in an app.
- [ ] Over a light window under the bar: bar text turns dark.

## Dock
- [ ] Press an icon: sinks; release elsewhere: nothing.
- [ ] Right-click an icon: menu with its windows, New Window, Keep in Dock, Hide, Quit.
- [ ] Untick Keep in Dock: icon leaves the dock within a second (list now in ~/.config/lumen/dock.conf).
- [ ] Minimise (Super+M): window shrinks into its own icon; click the icon: grows back.

## Windows
- [ ] Alacritty has Lumen's title bar; drag, close, minimise, zoom buttons work.
- [ ] Drag a window to the left / right edge: glass preview, let go: half screen.
- [ ] Drag it to the menu bar: fills the screen.
- [ ] Drag a tiled window away: old size back, under the pointer.
- [ ] Close a window: quick fade.
- [ ] Nautilus sidebar shows the blurred wallpaper.

## Keys and HUD
- [ ] Volume up/down/mute keys: glass HUD top right, level moves, fades out.
- [ ] Brightness keys: screen changes, HUD shows.
- [ ] Keyboard backlight keys (if the laptop has them).

## Control Center, notifications, calendar
- [ ] Control Center opens on every click, sliders follow the finger, no snap-back.
- [ ] `notify-send hi`: banner; hover shows the ×.
- [ ] Click the clock: calendar with Notifications below; Clear empties it.

## Settings
- [ ] Lumen Settings: tap-to-click, natural scrolling, pointer speed change the touchpad.

## Lock
- [ ] Super+L locks; password unlocks.
- [ ] Music playing while locked: Now Playing card under the clock; its ⏮ ⏯ ⏭ work; media keys too.

## AirDrop (LocalSend on the phone, same Wi-Fi; port 53317 open if a firewall runs)
- [ ] Phone's LocalSend lists this laptop; send a photo: Accept / Decline banner; Accept: in ~/Downloads, banner with Show.
- [ ] Send a text from the phone: banner with Copy.
- [ ] `lumen-share ~/Pictures/some.jpg`: sheet lists the phone; click: ring fills, "Sent", phone has it.
- [ ] Super+Shift+3 screenshot: banner has Share; opens the sheet.
- [ ] Control Center › AirDrop off: phone no longer sees the laptop; on again: it does.

## Tray and media
- [ ] An app with a tray icon (Desk, Photoshopper tray, Discord…): icon left of Control Center; click: its menu; an entry works.
- [ ] Control Center Now Playing tile; media keys play/pause/next.

## Photoshopper (after photo-edit/deploy/lumen/install.sh)
- [ ] Activities › Photoshopper: own window, "Photoshopper" in the menu bar and dock.
- [ ] Camera SD card in: "N new photos" banner; Import imports; Open opens the import page.

## WetOwl desk
- [ ] Listen tab: Play the shelf; scrubber drag; Space / ← → / ⌘← ⌘→; click an Up next row.

## Still needs you at the hardware
- HDMI monitor on the NVIDIA GPU.
- Screen sharing (needs xdg-desktop-portal-wlr + session/install.sh).

## Activities files
- [ ] Type part of a file name: files listed with their folder; picture files show a preview pane on
      the right (kind, size, date). Enter opens; Ctrl+Enter shows it in Files.

## Dock music
- [ ] While music plays (Spotify, the Desk): ▶ badge on its dock icon; right-click it shows the
      track with Pause / Next.
- [ ] Clicking the app in front with 2+ windows cycles them.
- [ ] Drag a file from Files onto a dock icon (e.g. a picture onto GIMP): the icon lights while
      over it, the app opens the file. RAW files onto Photoshopper (once installed) import.

## Screen recording
- [ ] Super+Shift+5 starts recording; a stop button (square in a circle) shows in the menu bar.
      Click it: banner "Screen recording saved" (Show / Share); video in ~/Videos plays smoothly.
- [ ] Log: does drawing stay smooth while recording (2560x1600 read back 30×/s)?

## Focus
- [ ] Control Center › Focus on: moon in the menu bar; `notify-send hi` shows no banner but is in
      the clock's list; `notify-send -u critical hi` still shows. Dark Mode tile has a half-circle.

## Apps
- [ ] `serein` from Alacritty: window opens (log shows "[Serein] GPU adapter: …"). If it says
      "no GPU adapter can draw this window", send me the log; `WGPU_BACKEND=gl serein` works meanwhile.

## Control Center (rework)
- [ ] Wi-Fi chevron → list; click a known network connects; secured unknown → password, Enter joins.
- [ ] Bluetooth list: connect/disconnect a device; battery % shows.
- [ ] Sound chevron: switch output (e.g. headphones), mic slider.
- [ ] Display chevron: Night Shift on → screen warms; warmth slider; keyboard light slider.
- [ ] Round buttons: Airplane (all radios off/on), Record (starts, stop in menu bar), Screenshot (region).
- [ ] Timers: Pause Media 15 → menu bar shows stopwatch; Off cancels.
- [ ] Power: Restart/Shut Down need a second click (don't actually confirm unless you mean it).
- [ ] Lock button locks.

## Displays (hotplug, refactored startup)
- [ ] Settings › Displays: changing the built-in scale (e.g. 125% ↔ 150%) applies within a second; with a monitor, Arrangement Left/Right/Above/Below moves it (pointer crosses at that edge).
- [ ] An external monitor gets its own menu bar within a second; Control Center / calendar opened from it appear on that monitor; unplugging removes it (log: `menu bar on … stopped`).
- [ ] Lumen still starts on the built-in panel (output setup moved into `rescan`).
- [ ] USB-C/DisplayPort monitor (Intel ports DP-1..4): plug in → it lights up to the right of the panel, windows can move there; unplug → its windows come back. (HDMI is on the NVIDIA GPU: not yet.)

## Dock animations + faster drawing (2026-12-07)
- [ ] Moving along the dock magnifies icons smoothly (Settings › Dock › Magnification turns it off).
- [ ] Opening an app that isn't kept in the dock grows its icon in; quitting it shrinks it away (separator fades with it).
- [ ] Running dots fade in/out; the name label swells in above the hovered icon and fades.
- [ ] Control Center sliders, the Wi-Fi panel and dock magnification run at the panel's 240 Hz: `grep 'draw lumen-' out/tty-run.log` shows ~240 fps while dragging/hovering.
- [ ] Dock: stays centred while magnifying (no sliding left/right), no jump when the pointer first enters.
- [ ] Control Center: tile → detail panel morph is smooth (Wi-Fi, Bluetooth, Sound).
- [ ] Menus (dock right-click, menu bar, tray) open at once, fade in, no lag; a click outside closes them.
- [ ] Zoomed (green button / Super+Ctrl+Return) windows keep title bar, corners, shadow.
- [ ] Full screen (Super+Ctrl+F): pointer at top edge shows menu bar, at bottom edge the dock; hidden dock not clickable.

## Apple AirDrop (owly)
- [ ] Control Center › AirDrop → "Everyone for 10 Minutes": banner "AirDrop is on for everyone", Wi-Fi drops.
- [ ] iPhone share sheet shows this computer; send a photo → Accept banner → file in ~/Downloads + Received banner.
- [ ] AirDrop off (or 10 minutes over): Wi-Fi reconnects by itself.
- [ ] `lumen-share photo.jpg` → click "iPhone & Mac" → Wi-Fi pauses, iPhone appears, click it → iPhone asks, ring fills, "Sent"; closing the sheet brings Wi-Fi back.

## Settings (window, 2026-12-07)
- [ ] Opens as a normal window: in the dock and Alt+Tab, moves by dragging the sidebar or title strip; red closes, yellow minimises.
- [ ] Sidebar pages switch; ↑/↓ keys too; long pages scroll.
- [ ] Displays: "Larger Text … More Space" changes scale at once; refresh 60/240 Hz switches the panel (watch for a black flash only); brightness slider moves the backlight.
- [ ] With a monitor: drag it on the map, it snaps to an edge and the real layout follows; resolution choices switch it.
- [ ] Night Shift switches + colour temperature; AirDrop visibility.

## App theming (2026-12-07)
- [ ] A Qt app (qt6ct, or any you install) is dark with Lumen blue, rounded buttons/fields/tabs/menus, macOS icons; GNOME's Qt look unchanged.
- [ ] Pointer looks the same over X11/Qt apps as over the desktop.
- [ ] An Electron app (VS Code, Vesktop) runs native Wayland; with "native title bar" it gets Lumen's traffic lights.
- [ ] Control Center › Energy Mode: an app with only a tray icon (or music player without window) is listed under "Running in the Background"; Quit closes it.
- [ ] GTK app (Nautilus, Calculator) over another window: that window shows through frosted, glass rim along the edge; menus/popovers are glass over the app.

## Displays (2026-12-07)
- [ ] LG UltraFine 5K plugged in: ONE display "LG UltraFine" 5120x2880 (scale 2), not two halves; both halves show one picture, no seam/tear between them. Log: `tiled 5120x2880 from 2 streams`.
- [ ] Settings › Displays › pick a display › Use This Display off: it goes dark, its windows move to the other display; listed as "(Off)"; switch on brings it back. The last display in use has no switch.
- [ ] Zoom a window (green button / double-click title): dock hides, window reaches the bottom; pointer at the very bottom edge brings the dock up over it.
- [ ] Super with a minimized window: it shows in Activities too (grows out of the dock); clicking its tile restores it in front.
- [ ] Menu bar reads like macOS: Inter (SF Pro stand-in), bold app name, Wi-Fi arcs follow signal, magnifier opens Activities, Wi-Fi icon opens Control Center.
- [ ] Window titles (GTK and Lumen's own bars) 13 px bold, dimmed when the window is inactive.
