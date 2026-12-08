**Design rule (2026-12-09): glass sparingly, as Tahoe does.** Window, toolbar and content solid;
sidebar a lighter floating pane; glass for menus, popovers and floating controls only.

# Every daily app on the real Liquid Glass pipeline

Decided 2026-12-08 with the user: no per-app GTK forks. Glass can only come from the compositor
(an app cannot see behind itself), so the work goes into four layers, each helping many apps.

## L1 Compositor (lumen-comp)
- [x] window glass already sees the live windows below (scene split per glass window)
- [x] per-region materials on app windows: lumen_glass_v1 regions keep their material + alpha;
      GTK's ext-background-effect union is split into pieces (`background_effect::pieces`),
      a pane inside the window gets Material::SIDEBAR (lens, rim, border), the whole window
      Material::WINDOW
- [x] spawned clients reaped (zombie lumen-launcher processes piled up)
- [x] glass rule for apps that never ask: ~/.config/lumen/glass-apps.conf (app_glass.rs), whole-frame
      WINDOW glass, translucent pixels show it
- [x] frame clip cuts everything outside the rounded frame (client shadow margins)
- [~] exact Tahoe frame: radius 26 + Lumen shadow/clip on CSD windows too (done); hairline, traffic-light metrics; SSD for every
      app that accepts it

## L2 Toolkit patches (one each, not one per app)
- [x] gtk4-lumen (~/IdeaProjects/lumen-gtk, branch lumen; build.sh, GTK 4.24.2 source): gdk/wayland sends lumen_glass_v1
      regions with a material picked from the CSS (blur radius → material) next to
      ext-background-effect; popovers as SLAB. GSK already computes the region
      (gsk/gskblurutils.c, threshold blur >= 20 px).
- [ ] libadwaita-lumen: Lumen stylesheet compiled in, Tahoe sidebar + traffic lights
- [x] Flatpak apps (done 2026-12-08, undo: `flatpak override --user --reset`): `flatpak override --filesystem=xdg-config/gtk-4.0:ro` (+ gtk-3.0)

## L3 Own apps on one GPU toolkit (lumen-ui on GPUI, Apache-2.0)
- workspace ~/IdeaProjects/lumen-apps (own git, kept out of Lumen's build); gpui 0.2.2 from crates.io
- [ ] Files (Finder-like), Notes, Preview; native lumen_glass_v1 materials
- [ ] later: shell surfaces move from tiny-skia to the same toolkit

## L4 Replace / drop
- [x] Firefox kept: session/firefox, Safari look (solid toolbar, no window glass; 2026-12-09 user:
      glass toolbox was "too much glass"). install.sh with backups, --remove
- Discord flatpak → Vesktop only; Spotify → user decides (WetOwl Desk?)
- Electron, JetBrains: frame + matched theme only
