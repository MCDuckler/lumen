# Sourced by lumen-session and tools/tty-run.sh: what apps get in a Lumen session only (GNOME's
# own settings stay as they are).
# Qt: Lumen's palette and macOS icons through qt6ct (GNOME uses QGnomePlatform). The config is
# put in place once, never over the user's own.
_qtct="${XDG_CONFIG_HOME:-$HOME/.config}/qt6ct"
if [ ! -e "$_qtct/qt6ct.conf" ] && [ -d "${LUMEN_DIR:-$HOME/IdeaProjects/lumen}/session/qt6ct" ]; then
  mkdir -p "$_qtct/colors"
  mkdir -p "$_qtct/qss"
  cp "${LUMEN_DIR:-$HOME/IdeaProjects/lumen}/session/qt6ct/colors/Lumen.conf" "$_qtct/colors/Lumen.conf"
  cp "${LUMEN_DIR:-$HOME/IdeaProjects/lumen}/session/qt6ct/qss/lumen.qss" "$_qtct/qss/lumen.qss"
  sed -e "s|@COLORS@|$_qtct/colors/Lumen.conf|" -e "s|@QSS@|$_qtct/qss/lumen.qss|" "${LUMEN_DIR:-$HOME/IdeaProjects/lumen}/session/qt6ct/qt6ct.conf" > "$_qtct/qt6ct.conf"
fi
command -v qt6ct >/dev/null && export QT_QPA_PLATFORMTHEME=qt6ct
# The pointer apps draw (X11 apps, Qt) matches the one Lumen draws.
_cur="$(gsettings get org.gnome.desktop.interface cursor-theme 2>/dev/null | tr -d "'")"
[ -n "$_cur" ] && export XCURSOR_THEME="$_cur"
export XCURSOR_SIZE="${XCURSOR_SIZE:-24}"
# Wayland everywhere: Firefox, Qt, Electron/Chromium (then they use Lumen's title bars when the
# app asks for a native frame), Java.
export MOZ_ENABLE_WAYLAND=1
export QT_QPA_PLATFORM="wayland;xcb"
export ELECTRON_OZONE_PLATFORM_HINT=auto
export _JAVA_AWT_WM_NONREPARENTING=1
unset _qtct _cur
