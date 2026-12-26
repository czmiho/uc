#!/bin/bash
# Builds "Ultimate Commander.app" on a Mac: bundle.sh [DIRECTORY], by default
# target/dist. The signature is a local one: this Mac runs the program, others
# want a signed and notarized one.
set -euo pipefail
cd "$(dirname "$0")/../.."
out=$(mkdir -p "${1:-target/dist}" && cd "${1:-target/dist}" && pwd)
app="$out/Ultimate Commander.app"

cargo build --profile dist --locked -p uc-app
bin=target/dist/uc
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

new="$work/new.app/Contents"
mkdir -p "$new/MacOS" "$new/Resources"
cp "$bin" "$new/MacOS/uc"
cp -R target/dist/manual "$new/Resources/manual"
cp LICENSE LICENSE-GPL-3.0 "$new/Resources/"
packaging/third-party.py "$(rustc -vV | sed -n 's/^host: //p')" >"$new/Resources/THIRD-PARTY"

# The icon in all sizes that the system wants.
mkdir "$work/icon.iconset"
sips -s format png packaging/icon.svg --out "$work/icon.png" >/dev/null
for n in 16 32 128 256 512; do
    sips -z $n $n "$work/icon.png" --out "$work/icon.iconset/icon_${n}x$n.png" >/dev/null
    sips -z $((n * 2)) $((n * 2)) "$work/icon.png" --out "$work/icon.iconset/icon_${n}x$n@2x.png" >/dev/null
done
iconutil -c icns "$work/icon.iconset" -o "$new/Resources/icon.icns"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
system=$(otool -l "$bin" | awk '$1 == "minos" { print $2; exit }')
sed -e "s/@VERSION@/$version/" -e "s/@SYSTEM@/$system/" packaging/macos/Info.plist >"$new/Info.plist"
plutil -lint -s "$new/Info.plist"

codesign --force --sign - "$work/new.app"
codesign --verify --strict "$work/new.app"
rm -rf "$app"
mv "$work/new.app" "$app"
echo "$app ($version, macOS $system and later)"
