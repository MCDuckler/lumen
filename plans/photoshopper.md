# Photoshopper3000 in Lumen

Goal: Photoshopper (photo-edit: FastAPI server + PWA, tray, iOS/Android apps) feels like
Lumen's Photos app: a real app window in the dock, the server in the background without a
terminal or a separate tray, SD cards and dropped photos flow into it, and its renders flow
out through Share/AirDrop.

Repo: ~/IdeaProjects/photo-edit (server/, web PWA, photoedit_tray.py). Lumen: ~/IdeaProjects/lumen.

## 1. Current state (2026-12-06)
- Server: `server/.venv/bin/uvicorn app.main:app --port 8765`, started by the GTK tray
  (photoedit_tray.py, AppIndicator). Desktop entry `photo-edit.desktop` = the tray, not a window.
- UI: the PWA in a browser at http://127.0.0.1:8765 (token-auth; pairing QR for phones).
- SD cards: `app/sdcard.py` polls /run/media/$USER; the web UI shows a card banner; import
  pipeline `app/importer.py` (per-batch folders, sha256 verify, "Clear imported from card").
- Remote: p3k.89-58-49-140.nip.io via reverse tunnel + p3k-gate.
- Lumen: no SNI tray host (the tray icon is invisible in Lumen), no app wrapper.

## 2. Phases

### P1 An app, not a tab
- [x] (2026-12-06, `photo-edit/deploy/lumen/photoshopper`; install.sh links it) `lumen-app` style launcher `photoshopper`: starts the server as a systemd **user**
      service `p3k.service` if not running (health check /api/health), then opens a chromeless
      window: `chromium --app=http://127.0.0.1:8765 --class=Photoshopper --user-data-dir=~/.local/share/photoshopper/chromium`
      (own profile → token cookie kept; app_id "Photoshopper" → dock icon groups right).
- [x] (StartupWMClass = Chromium's `chrome-127.0.0.1__-Default`; window maps to the entry in Lumen, headless-verified) Desktop entry `dance.duckduck.Photoshopper.desktop` (Name Photoshopper, Icon, StartupWMClass),
      the tray entry renamed "Photoshopper Server" and hidden from the launcher (NoDisplay).
- [ ] Local auth: the launcher passes the token once (`/?token=` → cookie) so no pairing on
      the same machine.
- [ ] Menu bar: the PWA's top-level actions as app menus later (needs a small JS bridge; P5).

### P2 Server lifecycle without a tray
- [ ] `p3k.service` (user unit): ExecStart uvicorn, Restart=on-failure, MemoryHigh/Max (the
      box OOMs; see dev-box notes), Nice=5; the render worker as before.
- [ ] Lumen menu-bar extra via the SNI host (wetowl.md N4) — or, until then, the dock menu
      of Photoshopper gets "Restart server", "Pause renders", "Open log".
- [ ] Tray stays for GNOME/Windows; on Lumen it isn't started.

### P3 Things flow in
- [x] (`photoshopper --watch`, spawned by lumen-session/tty-run when photoshopper is on PATH; fake-server verified) SD card inserted → Lumen notification "SD card: 42 new photos" with [Import] [Open]
      (P3K already knows "new" = not in library by content hash; notifier = a tiny
      `p3k-notify` loop on /api/cards or a server push to org.freedesktop.Notifications).
- [x] (no live progress in the banner yet: a done banner with [Show]) [Import] starts the import with today's defaults (own batch folder) and shows progress
      in the banner; done → [Show] opens Photoshopper at that folder.
- [x] (`photoshopper --import FILE…`: own fingerprint = server's, chunked session API, done banner; untested against the live server) AirDrop (airdrop.md P1) received ARW/JPG → [Import to Photoshopper] action → POST the
      files to /api/import (same pipeline as browser uploads, dedupe included).
- [x] Drag ARW files onto the Photoshopper dock icon → import.

### P4 Things flow out
- [ ] Photoshopper "Share" (selection) → `lumen-share` with the rendered JPGs (export API
      `/api/photos/{id}/export`), so AirDrop/LocalSend to the iPhone is one click.
- [ ] Screenshot banner [Edit in Photoshopper]? (PNG — only if the pipeline accepts non-RAW).
- [ ] Slideshow renders → notification "Slideshow ready" with [Play] [Share].

### P5 Native feel
- [ ] Liquid-glass CSS theme variant for the PWA when opened in Lumen (`?shell=lumen`):
      translucent sidebar via backdrop-filter (Lumen's ext-background-effect makes it real
      blur for GTK; for Chromium only in-page blur), SF-like type, traffic lights left.
- [ ] Activities search provider: photos by date/folder/album ("photos from august").
- [ ] Quick Look: Space on an ARW in Nautilus → P3K preview (later).

### P6 Phone loop
- [ ] iPhone: Photoshopper iOS app + LocalSend → laptop → auto-import into "From iPhone".
- [ ] p3kcam (a7 III daemon) uploads land as an import batch with a notification.

## 3. Order
P1 → P2 → P3 (SD + AirDrop import) → P4 → P5 → P6.

## 4. Risks
- Chromium memory on the 15 GB box: one renderer for the app window; keep it lean.
- Token in the URL once: only on loopback, then cookie (the pair route already refuses
  tunnelled requests).
- The uncommitted P3K work tree: touch only new files (launcher, unit) until committed.
