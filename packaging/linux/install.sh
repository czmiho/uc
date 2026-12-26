#!/bin/bash
# Puts the program built in target/release into the menu of applications, for
# this user only. The desktop takes the icon of the windows from there too.
# install.sh remove takes it away again.
set -euo pipefail
cd "$(dirname "$0")"
id=win.miho.ultimatecommander
data="${XDG_DATA_HOME:-$HOME/.local/share}"
entry="$data/applications/$id.desktop"
icon="$data/icons/hicolor/scalable/apps/$id.svg"

if [ "${1:-}" = remove ]; then
    rm -f "$entry" "$icon"
else
    uc="$(cd ../.. && pwd)/target/release/uc"
    [ -x "$uc" ] || { echo "Build it first: cargo build --release -p uc-app"; exit 1; }
    install -Dm644 "$id.svg" "$icon"
    mkdir -p "${entry%/*}"
    # Another program stays the default one for directories.
    sed -e "s|^Exec=uc|Exec=\"$uc\"|" -e '/^MimeType=/d' "$id.desktop" >"$entry"
    echo "$entry"
fi
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
