# Apps in the Lumen look

Goal: as many apps as possible look at home: the frame (title bar, corners, shadow, blur)
from Lumen, and the inside as close to macOS Tahoe as each toolkit allows, **without
changing the GNOME session** (dconf is shared: Lumen-only settings go through Lumen's own
portal backend and session environment).

## App kinds

| Kind | Examples | Frame | Inside | Reach |
|---|---|---|---|---|
| GTK4 / libadwaita | Nautilus, Calculator, Text Editor | client (CSD) | gtk.css (~/.config/gtk-4.0), portal settings (dark, accent, fonts, button layout), ext-background-effect blur | ~80% |
| GTK3 | GIMP, Thunar, Inkscape 1.x | CSD or ours | a GTK3 theme in Lumen colours | ~75% |
| Qt5/6, KDE | Dolphin, Konsole, OBS, VLC | ours (xdg-decoration) | Kvantum + qt6ct, KDE blur protocol | ~70% |
| Firefox, Thunderbird | | own tab strip | userChrome.css | ~80% |
| Electron / Chromium | VS Code, Vesktop, Spotify, Obsidian | ours when the app uses a native frame | per-app themes only | 40-60% |
| JetBrains (JBR) | IDEA | own | IDE theme | ~50% |
| winit / egui / Flutter (ours) | WetOwl desk, Photoshopper | ours | shared Lumen style | 100% |
| X11 legacy, Wine | xterm, Tk | ours | none | frame only |
| Terminals | Alacritty, kitty | ours | colours, font, KDE blur | high |

## Phases
- **T1 KDE blur** (`org_kde_kwin_blur_manager`): Alacritty (`window.blur`), kitty, Konsole,
  Kvantum-translucent Qt apps ask for blur behind them; map onto the ext-background-effect
  path already used for GTK.
- **T2 Lumen settings portal** (`org.freedesktop.impl.portal.Settings`, backend `lumen`,
  chosen by `lumen-portals.conf` for XDG_CURRENT_DESKTOP=Lumen): color-scheme and accent from
  Lumen settings, `org.gnome.desktop.wm.preferences button-layout = close,minimize,maximize:`
  (traffic lights on the left in GTK/libadwaita header bars), interface fonts, icon and cursor
  themes. GNOME keeps its own values.
- **T3 Theme packs** generated in Lumen colours: GTK4 additions (traffic-light header buttons,
  sidebar glass), GTK3 theme, Kvantum theme, Firefox userChrome; installed per user, applied
  only in Lumen sessions where the toolkit allows (GTK_THEME / QT_STYLE_OVERRIDE env).
- **T4 Session environment**: cursor theme for clients (XCURSOR_THEME), Qt platform theme
  (qt6ct), Electron/Chromium on Wayland with native frames
  (`--ozone-platform-hint=auto`), font config.
- **T5 Global menu**: KDE's `org_kde_kwin_appmenu` + `com.canonical.AppMenu.Registrar` so Qt
  (with plasma-integration) and XWayland apps (Electron, JetBrains, LibreOffice) put their real
  menus into the menu bar. Research which apps export on Wayland before building.

## Progress
- [x] T1 (org_kde_kwin_blur, verified with alacritty -o window.blur=true)  - [x] T2 (lumen-portal: button-layout + accent; tty-run uses XDG_DESKTOP_PORTAL_DIR, session via install.sh)  - [~] T3 (Qt: qt6ct + Lumen palette + lumen.qss, Fusion; GTK3 already MacTahoe; Kvantum + MacTahoeDark (from vinceliuice/MacTahoe-kde, copied to ~/.config/Kvantum) preferred when installed, Fusion+qss fallback; Firefox userChrome not done: the profile is shared with GNOME)  - [x] T4 (session/lumen-env.sh: QT_QPA_PLATFORMTHEME=qt6ct, XCURSOR_THEME from GNOME, Wayland env for Firefox/Qt/Electron/Java; sourced by lumen-session and tty-run)  - [ ] T5
