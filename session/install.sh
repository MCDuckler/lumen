#!/usr/bin/env bash
# Puts Lumen on the login screen. Needs root: run with sudo.
#   sudo ~/IdeaProjects/lumen/session/install.sh
# Undo: sudo rm /usr/local/bin/lumen-session /usr/share/wayland-sessions/lumen.desktop /etc/pam.d/lumen-lock /usr/share/xdg-desktop-portal/lumen-portals.conf /usr/share/xdg-desktop-portal/portals/lumen.portal /etc/xdg/xdg-desktop-portal-wlr/Lumen /usr/share/applications/lumen-share.desktop /usr/local/bin/lumen-share
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
user_home="$(getent passwd "${SUDO_USER:-$USER}" | cut -d: -f6)"
sed "s|\${LUMEN_DIR:-\$HOME/IdeaProjects/lumen}|\${LUMEN_DIR:-$user_home/IdeaProjects/lumen}|" "$here/lumen-session" > /usr/local/bin/lumen-session
chmod 755 /usr/local/bin/lumen-session
install -m 644 "$here/lumen.desktop" /usr/share/wayland-sessions/lumen.desktop
# The lock screen's PAM service (without it lumen-lock uses system-auth directly).
install -m 644 "$here/pam/lumen-lock" /etc/pam.d/lumen-lock
# Portals: screen sharing via xdg-desktop-portal-wlr (install it: pacman -S xdg-desktop-portal-wlr).
install -m 644 "$here/lumen-portals.conf" /usr/share/xdg-desktop-portal/lumen-portals.conf
install -m 644 "$here/lumen.portal" /usr/share/xdg-desktop-portal/portals/lumen.portal
install -D -m 644 "$here/xdpw-Lumen" /etc/xdg/xdg-desktop-portal-wlr/Lumen
pacman -Q xdg-desktop-portal-wlr >/dev/null 2>&1 || echo "Note: screen sharing needs xdg-desktop-portal-wlr (pacman -S xdg-desktop-portal-wlr)."
# AirDrop in Files' "Open With" (Lumen only).
install -m 644 "$here/lumen-share.desktop" /usr/share/applications/lumen-share.desktop
ln -sf "$user_home/IdeaProjects/lumen/target/debug/lumen-share" /usr/local/bin/lumen-share
echo "Lumen added to the login screen (gear menu on GDM)."
