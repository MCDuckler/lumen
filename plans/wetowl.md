# WetOwl in Lumen (Rust Desk) + plain playback

Goal: WetOwl Desk is Lumen's music app. Next to the booth it gets a plain **Listen** mode
(play / pause / next / seek / shuffle / repeat, like Music.app), and Lumen knows what is
playing: Now Playing in Control Center and the menu bar, media keys, the lock screen, all
through the standard MPRIS D-Bus interface (so Spotify, Firefox etc. work too).

Repo: ~/IdeaProjects/muse-desk (branch desk, Rust workspace desk/). Lumen: ~/IdeaProjects/lumen.

## 1. Current state (2026-12-06)
- Desk has PLAY IN ORDER (wo-deskcore/src/player.rs): a shelf played whole, record after
  record, 3 s crossfade, through the decks and the Auto DJ with its hands off. `play_shelf`,
  `play_list`, `stop_list`, `list_next`, `list_back`, `play_at`, `player() -> PlayerView`.
- Deck transport: `toggle_play(deck)`, `seek_to(deck, at)`, `master()`.
- No pause for the list as a whole, no shuffle/repeat, no MPRIS, no media keys.
- Desk window class `wetowl-desk`, desktop file io.wetowl.desk; tray via its own code.
- Lumen: no MPRIS client, no media-key routing, no tray (StatusNotifierItem) host.

## 2. Desk: Listen mode ("simple regular playback")
### L1 Transport for the list (desk core)
- [ ] `pause_list()/resume_list()`: pause = master deck stops, a waiting mix is held; resume
      continues. `toggle_list()`.
- [ ] `seek_list(secs)`: seek the master; if a crossfade was planned past that point, re-plan.
- [ ] Gapless option: crossfade 0 (FADE configurable: 0 / 3 / 6 s, prefs `listen.fade`).
- [ ] Shuffle (stable shuffled order, current kept first) and repeat (off / all / one).
- [ ] Plain gain: Auto Gain on, EQ/FX bypassed while Listen is on (the room hears records as
      they are).
- [ ] `PlayerView` gains `playing`, `position`, `length`, `shuffle`, `repeat`, cover path.
- Tests: unit tests on order/shuffle/repeat logic; offline render (wo-play --offline) of a
  3-record list with fade 0 and 3: boundaries where expected, no gap > 10 ms.

### L2 Listen page (desk UI)
- [x] (2026-12-06 apps/wetowl-desk/src/listen.rs, `--page listen`; headless-verified silent with WO_AUDIO=off; no volume yet) New page `listen` (beside Booth / Show / Kit / Board): big cover, title/artist,
      scrubber, ⏮ ⏯ ⏭, shuffle, repeat, volume; Up Next list (drag to reorder later).
- [ ] Any shelf row: "Play" (from here) / "Play Next" / "Add to Up Next".
- [x] (the top-bar strip from L1 serves; hidden on Listen) Mini player strip at the bottom of the Booth when a list plays.
- [x] (only on the Listen page; elsewhere Space stays "mix now") Keyboard: Space play/pause, ←/→ seek 10 s, Ctrl+←/→ prev/next.

### L3 MPRIS (desk)
- [ ] `org.mpris.MediaPlayer2.wetowl` via zbus (blocking) on a thread; commands go to the
      Desk over a channel polled each frame; properties pushed when PlayerView changes.
- [ ] Root: Identity "WetOwl", DesktopEntry "io.wetowl.desk", CanRaise (raise = focus).
- [ ] Player: PlaybackStatus, Metadata (mpris:trackid, xesam:title/artist/album,
      mpris:length µs, mpris:artUrl file://cover), Position (polled), Shuffle, LoopStatus,
      Volume; Play/Pause/PlayPause/Next/Previous/Seek/SetPosition/Stop.
- [ ] In Booth (DJ) mode: MPRIS shows the master deck's record; Next = Auto DJ's next mix
      now; Pause disabled (CanPause false) so media keys can't stop a set by accident.
- Test: `busctl --user introspect`, `playerctl -p wetowl status/metadata/next`.

## 3. Lumen side
### N1 Now Playing (Control Center)
- [ ] MPRIS client in lumen-shell (zbus): list players, pick the last active one.
- [ ] Control Center "Now Playing" tile (2×1, as macOS): cover art, title, artist,
      ⏮ ⏯ ⏭; click → raise the player (DesktopEntry → window via lumen_shell activate).
- [ ] Menu bar: optional small Now Playing item while something plays (setting).
### N2 Media keys
- [ ] XF86AudioPlay/Pause/Next/Prev in the compositor → MPRIS of the active player (via a
      small helper or lumen-control's MPRIS client over a socket); HUD shows the track.
### N3 Lock screen
- [x] (headless-verified with a pretend MPRIS player; buttons clickable, media keys already work while locked) Now Playing card on the lock screen with ⏯ (no unlock needed), like macOS/iOS.
### N4 Tray host (StatusNotifierItem)
- [x] (lumen_shell::sni: watcher in lumen-panel, icons left of Control Center, monochrome icons tinted as templates, `lumen-menu --sni` shows the DBusMenu flattened; headless-verified with a pretend item; real desk/P3K trays untested) Desk and the Photoshopper tray use SNI/AppIndicator; Lumen has no host → icons are
      lost. Host in lumen-panel: menu-bar extras on the right with their DBusMenu menus
      in Lumen's glass menu (shared with photoshopper.md).
### N5 Smoothness
- [ ] Desk launches into Listen when started from the dock while nothing is loaded (pref).
- [x] Dock icon shows a small play badge while playing; dock menu gets ⏯ / Next.
- [ ] Activities search finds records ("play <title>") through the Desk's library API
      (desk exposes a search over MPRIS-adjacent D-Bus `io.wetowl.Desk.Search`).

## 4. Order
L1 → L3 → N1 → N2 → L2 → N4 → N3 → N5. L1+L3+N1+N2 already make "play my playlist and
control it from the laptop like a Mac" work; L2 makes it pleasant.

## 5. Risks
- Desk is egui with its own frame loop; MPRIS commands must be applied on the UI thread.
- Engine keeps decks hot; pausing must not break the Auto DJ's state when switching back.
- Windows/macOS builds: MPRIS is Linux-only (cfg); Windows SMTC / macOS NowPlaying later.
