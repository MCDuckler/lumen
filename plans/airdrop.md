# AirDrop for Lumen ("Drop")

Goal: send and receive files between the laptop and nearby devices as easily as AirDrop on a
Mac: a Share item anywhere, a glass sheet of nearby devices, a banner with Accept / Decline on
the receiving side, files landing in ~/Downloads with a notification that opens them.

## 0. What "AirDrop" can mean here (decision)

| Option | Works with | Needs | Verdict |
|---|---|---|---|
| Real AirDrop (OpenDrop + OWL/AWDL) | iPhone share sheet natively | Wi-Fi card with active monitor + frame injection on AWDL channels; the laptop's Intel CNVi (Meteor Lake, iwlwifi) does monitor mode but injection/channel hopping for AWDL is unreliable; Apple-ID-signed records for "Contacts only", so only "Everyone for 10 minutes" works | Experimental phase only (§6), ideally on a USB dongle (MT7612U / AR9271) |
| **LocalSend protocol v2** | LocalSend apps on iOS, Android, Windows, macOS, Linux (open source, App Store) | LAN multicast + HTTP(S) on port 53317 | **Phase 1: the base.** Same network only |
| KDE Connect | Android well, iOS weak | pairing, own protocol | Not chosen |
| Bluetooth OBEX | Android, not iPhone | bluez obexd | Maybe later for Android without Wi-Fi |

So Lumen's "AirDrop" = **LocalSend-compatible** (interop with the iPhone through the LocalSend
app; with any LocalSend desktop), with the Mac look, and an experimental real-AirDrop
transport later behind the same UI.

## 1. Architecture

```
lumen-drop (daemon, user session, started by --shell)
  ├─ discovery: UDP multicast 224.0.0.167:53317 (announce + answer), HTTP /register
  ├─ server: HTTP on :53317  /api/localsend/v2/{info,register,prepare-upload,upload,cancel}
  ├─ client: send files to a peer (prepare-upload → upload per file)
  ├─ state file  $XDG_RUNTIME_DIR/lumen-drop-<display>.json  (peers, transfers) for the UI
  └─ control socket $XDG_RUNTIME_DIR/lumen-drop-<display>.sock  (accept/decline/send/cancel)
lumen-share (glass sheet, layer client): nearby devices as round avatars, progress rings
notifyd: incoming request banner with Accept / Decline actions; "Received N files" banner
Control Center: AirDrop tile (Off / Contacts only* / Everyone) — *= trusted fingerprints
Dock / Activities / title bar: drop files on a device in the sheet
```

Protocol notes (LocalSend v2): announce JSON {alias, version "2.1", deviceModel, deviceType
"desktop", fingerprint, port 53317, protocol "http"|"https", download false, announce true};
answer by POST /register or a multicast reply with announce false. Upload: POST
prepare-upload {info, files{id:{id,fileName,size,fileType,sha256?,preview?}}} → 200
{sessionId, files{id:token}} or 403 declined / 204 nothing wanted / 409 busy; then
POST upload?sessionId&fileId&token with the raw bytes. PIN optional.

TLS: phase 1 speaks **http** (LocalSend's "encryption off"); peers send to us over http.
Phase 3 adds https with a self-signed cert whose sha256 is our fingerprint (as LocalSend does).

## 2. Phases

Status 2026-12-06 (later): P2 built too — lumen-share sheet sends via curl (LocalSend peers use self-signed https), peers in $XDG_RUNTIME_DIR/lumen-drop-peers.json from multicast + /register, CC AirDrop tile toggles `airdrop` live (lumen-drop keeps running, goes quiet). Headless: sheet → pretend phone got both files byte-identical.
Status 2026-12-06: P1 built (`crates/lumen-shell/src/bin/drop.rs`), headless loopback test with a replayed
LocalSend client: info, prepare → Accept banner → 2 uploads into a scratch Downloads, `../` stripped from names,
bad token 403. Started by `lumen-comp --shell` only with `--backend udev`. Not yet tried with a real phone;
visibility setting is just `airdrop = off` in settings.conf so far.

### P1 Receive (MVP)
- [x] `lumen-drop` daemon in lumen-shell (Rust, std + serde_json + tiny HTTP): announce on
      start and every 30 s while "Everyone"; answer announces; /info, /register.
- [x] prepare-upload → banner "iPhone (LocalSend) wants to send 3 photos (12 MB)"
      [Accept] [Decline]; 30 s timeout = decline. Accept → tokens.
- [x] upload → streaming to `~/Downloads/<name>` (unique names, partial `.part`, size check),
      progress into the state file.
- [x] done → banner "Received 3 files" with [Show] (opens folder / file) and, for ARW/JPG,
      [Import to Photoshopper] (see photoshopper.md P3).
- [x] Visibility setting: Off / Everyone for 10 Minutes / Everyone; settings.conf
      `airdrop = off|on|until:<unix secs>`; the CC tile cycles them and shows minutes left.
- Test: headless with a scripted LocalSend client (python, protocol replay) on a private
  netns or loopback; real iPhone with the LocalSend app on the same Wi-Fi.

### P2 Send + Share sheet
- [x] Peer list from discovery (+ manual IP), avatars by deviceType (phone/desktop/web).
- [x] `lumen-share FILE…` glass sheet: devices in a row like the macOS share sheet's AirDrop
      row; click = send; progress ring around the avatar; "Sent" check.
- [~] (done: Files "Open With → AirDrop" via session/lumen-share.desktop, screenshot banner [Share]; todo: Activities, drag onto sheet) Entry points: Activities search result "Share…", Nautilus script / .desktop action
      `lumen-share %F`, screenshot banner [Share], drag a file onto the sheet.
- [x] Control Center tile with the visibility; long-press → device list.

### P3 Polish and trust
- [x] https (self-signed P-256 cert made by `openssl req` once, system OpenSSL via the
      `openssl` crate; fingerprint = cert sha256; first byte 0x16 → TLS, else plain HTTP on the
      same port); known HTTPS peers never downgraded. Tested in a netns: TLS 1.3 upload.
- [ ] "Contacts only" = remembered peers (fingerprint list) auto-shown, others need the
      Everyone window; optional auto-accept from my own devices (the iPhone).
- [x] Text/URL drops (banner + Copy; Open for URLs still to do) (LocalSend "message"): banner with Copy / Open.
- [x] Firewall hint: ufw enabled + DROP policy + no 53317 rule → banner with the `ufw allow`
      command (Copy). (This laptop: ufw ENABLED=no, so nothing blocks.)
- [ ] Resume / cancel both ways.

### P4 Phone side
- [ ] Document "send from iPhone": LocalSend app (share sheet → LocalSend → this laptop).
- [ ] Photoshopper iOS app: "Send to Laptop" using the same protocol (it already has the
      P3K server path; a LocalSend sender is ~150 lines of Swift) — see photoshopper.md.

### P5 Real AirDrop (experimental, optional)
- [ ] OpenDrop (Python) + OWL (AWDL) on a USB dongle with injection; `lumen-drop` gains a
      second transport; the UI stays the same. Receive "Everyone for 10 minutes" only.
- [ ] Measure: iPhone sees "cachyos" in its AirDrop row; send a photo.
- Risk: OWL is unmaintained; Apple changes (iOS 17+ AirDrop over the internet, iOS 26) may
  break it. Kept separate so P1–P4 never depend on it.

## 3. Open questions for the user
- Where should received files go: ~/Downloads (default) or ask each time?
- Auto-accept from your own iPhone once paired?
- Is buying a USB Wi-Fi dongle for real AirDrop (P5) worth it?

## Apple AirDrop (owly) — 2026-12-07
Via owly 0.5 (AUR `owly`: owlyd lends the Wi-Fi card to AWDL; polkit lets the active seat).
Intel AX211 8086:7e40 = Exclusive mode: Wi-Fi pauses while the radio is up.
- [x] Receive: lumen-drop holds `owly radio up` + `owly receive` only while AirDrop is
  "Everyone for 10 Minutes"; Accept/Decline banner (owly declines itself after 15 s); files in
  ~/Downloads with the usual Received banner; links get Open/Copy. Off → Wi-Fi back.
- [x] Send: share sheet cell "iPhone & Mac" (pauses Wi-Fi while the sheet is open, or uses the
  link lumen-drop already holds); found devices listed, progress ring from owly's byte count.
- [x] owly children get PDEATHSIG, so a crash never leaves Wi-Fi paused.
- [x] Control Center: Wi-Fi tile "Paused", AirDrop tile "iPhones too · N min" while the radio is up.
- [ ] USB Wi-Fi stick as a dedicated AWDL radio (Wi-Fi never pauses).
