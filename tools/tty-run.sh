#!/usr/bin/env bash
# First runs on real hardware: start Lumen on this text console with a safety timer.
# usage (from a free VT, e.g. Ctrl+Alt+F3, logged in): tools/tty-run.sh [seconds, default 60] [extra lumen args...]
# Quit: Ctrl+Alt+Backspace, or wait for the timer. Back to GNOME: Ctrl+Alt+F2.
# Log: out/tty-run.log
# Own session bus (dbus-run-session): GNOME on another VT keeps the user bus's notification
# server name, and notifications sent inside Lumen would end up there.
set -u
cd "$(dirname "$0")/.."
SECS="${1:-60}"; shift || true
mkdir -p out
export LIBSEAT_BACKEND=logind RUST_LOG="${RUST_LOG:-info}" LUMEN_SHELL_DEBUG=1
echo "lumen: quitting after ${SECS}s; Ctrl+Alt+Backspace quits now. Log: out/tty-run.log"
# Lumen's portal settings without installing anything: the system's portal files plus ours,
# and the Lumen portal config (xdg-desktop-portal reads both from XDG_DESKTOP_PORTAL_DIR).
mkdir -p out/portals
for f in /usr/share/xdg-desktop-portal/portals/*.portal; do ln -sf "$f" out/portals/; done
cp session/lumen.portal session/lumen-portals.conf out/portals/
export XDG_DESKTOP_PORTAL_DIR="$PWD/out/portals" XDG_CURRENT_DESKTOP=Lumen
LUMEN_DIR="$PWD" . session/lumen-env.sh
extra=(); command -v photoshopper >/dev/null && extra=(--spawn "photoshopper --watch")
LUMEN_PROFILE=1 LUMEN_DRAW_PROFILE=1 dbus-run-session -- ./target/debug/lumen-comp --backend udev --scale 1.25 --shell --spawn alacritty "${extra[@]}" --exit-after "$SECS" "$@" 2>&1 \
  | sed -u 's/\x1b\[[0-9;]*m//g' | tee out/tty-run.log | grep -E --line-buffered "ERROR|WARN|lumen_comp" 
echo "lumen exited ($?). Log: $(pwd)/out/tty-run.log"
