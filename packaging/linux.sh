#!/bin/sh
# Builds Neon and a tarball with desktop integration for Linux.
#
#   packaging/linux.sh [output folder]      # default: target/linux
#
# Needs Rust and the development libraries for GTK 3, WebKitGTK 4.1, libsoup 3,
# OpenSSL, X11/XCB, libxkbcommon, fontconfig, and FreeType.
#
# On Ubuntu/Debian:
#   sudo apt install build-essential pkg-config libgtk-3-dev \
#     libwebkit2gtk-4.1-dev libsoup-3.0-dev libssl-dev libx11-dev \
#     libxcb-render0-dev libxcb-shm0-dev libxkbcommon-dev \
#     libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev libasound2-dev
set -eu

cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
out=${1:-$target/linux}

cargo build --release --locked -p neon -p neon-mcp

version=$("$target/release/neon" --version | cut -d' ' -f2)
arch=$(uname -m)
name=Neon-$version-linux-$arch
stage=$out/$name
archive=$out/$name.tar.gz

rm -rf "$stage" "$archive"
mkdir -p "$stage/bin" "$stage/share/applications" "$stage/share/icons/hicolor/scalable/apps"
cp "$target/release/neon" "$target/release/neon-mcp" "$stage/bin/"
cp packaging/neon.desktop "$stage/share/applications/neon.desktop"
cp etc/branding/icon.svg "$stage/share/icons/hicolor/scalable/apps/neon.svg"
cat >"$stage/install.sh" <<'EOF'
#!/bin/sh
set -eu
prefix=${1:-${HOME}/.local}
prefix=$(mkdir -p "$prefix" && CDPATH= cd -- "$prefix" && pwd)
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
install -Dm755 "$here/bin/neon" "$prefix/bin/neon"
install -Dm755 "$here/bin/neon-mcp" "$prefix/bin/neon-mcp"
mkdir -p "$prefix/share/applications"
sed "s|^Exec=neon %u$|Exec=$prefix/bin/neon %u|" \
    "$here/share/applications/neon.desktop" >"$prefix/share/applications/neon.desktop"
chmod 644 "$prefix/share/applications/neon.desktop"
install -Dm644 "$here/share/icons/hicolor/scalable/apps/neon.svg" "$prefix/share/icons/hicolor/scalable/apps/neon.svg"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "$prefix/share/icons/hicolor" >/dev/null 2>&1 || true
fi
case "$prefix" in
    "$HOME"|"$HOME"/*)
        if command -v xdg-mime >/dev/null 2>&1; then
            xdg-mime default neon.desktop x-scheme-handler/neon >/dev/null 2>&1 || true
        fi
        ;;
esac
echo "Installed Neon to $prefix"
EOF
chmod +x "$stage/install.sh"

tar -C "$out" -czf "$archive" "$name"

echo "$stage"
echo "$archive"
