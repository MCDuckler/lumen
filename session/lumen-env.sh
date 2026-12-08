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
  # Kvantum with MacTahoe (its own palette, translucent with KDE blur) when installed; else
  # Fusion in Lumen's palette with Lumen's stylesheet.
  if [ -e /usr/lib/qt6/plugins/styles/libkvantum.so ]; then _st=kvantum _cu=false _qss=; else _st=Fusion _cu=true _qss="$_qtct/qss/lumen.qss"; fi
  sed -e "s|@COLORS@|$_qtct/colors/Lumen.conf|" -e "s|@QSS@|$_qss|" -e "s|@STYLE@|$_st|" -e "s|@CUSTOM@|$_cu|" "${LUMEN_DIR:-$HOME/IdeaProjects/lumen}/session/qt6ct/qt6ct.conf" > "$_qtct/qt6ct.conf"
  unset _st _cu _qss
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
# GTK 4 with Lumen's glass materials (~/IdeaProjects/lumen-gtk/build.sh), only while it matches
# the system GTK's exact version: after a GTK update apps fall back to the stock library (plain
# blur) until build.sh is run for the new version. GTK_LUMEN_GLASS_DISABLE=1 turns it off per app.
_gtkv="$(readlink /usr/lib/libgtk-4.so.1 2>/dev/null)"
_gtkv="${_gtkv#libgtk-4.so.1.}"
if [ -n "$_gtkv" ] && [ -e "$HOME/.local/lib/lumen-gtk/$_gtkv/libgtk-4.so.1" ]; then
  export LD_LIBRARY_PATH="$HOME/.local/lib/lumen-gtk/$_gtkv${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
unset _gtkv
