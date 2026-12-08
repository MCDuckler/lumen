#!/bin/bash
# Installs Lumen's Firefox look into the default Firefox profile(s): chrome/userChrome.css and
# the prefs in user.js (appended once). Files it replaces are kept as *.bak-lumen-DATE.
# Firefox picks it up at its next start. Undo: ./install.sh --remove
set -e
here="$(cd "$(dirname "$0")" && pwd)"
ini="$HOME/.mozilla/firefox/profiles.ini"
[ -f "$ini" ] || { echo "no Firefox profiles ($ini)"; exit 1; }
stamp=$(date +%Y%m%d-%H%M%S)
# Profiles in use: the Install sections' Default= paths (else every Default=1 profile).
mapfile -t profiles < <(awk -F= '/^\[Install/{i=1;next} /^\[/{i=0} i&&$1=="Default"{print $2}' "$ini")
[ ${#profiles[@]} -gt 0 ] || mapfile -t profiles < <(awk -F= '/^Path=/{p=$2} /^Default=1/{print p}' "$ini")
for rel in "${profiles[@]}"; do
  dir="$HOME/.mozilla/firefox/$rel"
  [ -d "$dir" ] || continue
  if [ "$1" = "--remove" ]; then
    rm -f "$dir/chrome/userChrome.css"
    [ -f "$dir/user.js" ] && sed -i '/^\/\/ Lumen:/,/^\/\/ end Lumen$/d' "$dir/user.js"
    echo "removed from $dir (prefs already applied stay until reset in about:config)"
    continue
  fi
  mkdir -p "$dir/chrome"
  if [ -f "$dir/chrome/userChrome.css" ] && ! cmp -s "$here/userChrome.css" "$dir/chrome/userChrome.css"; then
    cp "$dir/chrome/userChrome.css" "$dir/chrome/userChrome.css.bak-lumen-$stamp"
  fi
  cp "$here/userChrome.css" "$dir/chrome/userChrome.css"
  if ! grep -q '^// end Lumen$' "$dir/user.js" 2>/dev/null; then
    [ -f "$dir/user.js" ] && cp "$dir/user.js" "$dir/user.js.bak-lumen-$stamp"
    { cat "$here/user.js"; echo "// end Lumen"; } >> "$dir/user.js"
  fi
  echo "installed in $dir"
done
