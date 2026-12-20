#!/bin/sh
# Builds Neon.app and a disk image to install it from, for this Mac's processor.
#
#   packaging/mac.sh [output folder]      # default: target/mac
#
# Needs Rust and Apple's Command Line Tools, not Xcode. The app is signed for
# this computer only: a copy that someone downloads is stopped by Gatekeeper
# until it is signed with a Developer ID and notarized.
set -eu

cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
out=${1:-$target/mac}
app=$out/Neon.app

cargo build --release --locked -p neon -p neon-mcp

version=$("$target/release/neon" --version | cut -d' ' -f2)
minimum=$(otool -l "$target/release/neon" | awk '$1 == "minos" { print $2; exit }')
image=$out/Neon-$version-$(uname -m).dmg
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/Neon.iconset"
cp "$target/release/neon" "$target/release/neon-mcp" "$app/Contents/MacOS/"
sed -e "s/VERSION/$version/" -e "s/MINIMUM/$minimum/" packaging/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

for size in 16 32 128 256 512; do
    for scale in 1 2; do
        pixels=$((size * scale))
        name=icon_${size}x$size
        [ $scale = 2 ] && name=$name@2x
        sips -s format png -z $pixels $pixels etc/branding/icon.svg \
            --out "$work/Neon.iconset/$name.png" >/dev/null
    done
done
iconutil -c icns "$work/Neon.iconset" -o "$app/Contents/Resources/Neon.icns"

codesign --force --sign - "$app/Contents/MacOS/neon-mcp"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

mkdir "$work/image"
cp -R "$app" "$work/image/"
ln -s /Applications "$work/image/Applications"
hdiutil create -quiet -ov -format UDZO -volname Neon -srcfolder "$work/image" "$image"
hdiutil verify -quiet "$image"

echo "$app"
echo "$image"
