#!/bin/sh
# Packs a built tuxwlink binary for a release:
#   tuxwlink-<version>-linux-x86_64.tar.gz   binary, install.sh, udev rule,
#                                            desktop entry, icon, README, LICENSE
#   TuxWLink-<version>-x86_64.AppImage       when appimagetool is available
# and a .sha256 file next to each.
#
# Usage: packaging/package.sh <binary> <version> <output dir>
# APPIMAGETOOL=/path/to/appimagetool selects the AppImage tool (default: the
# one in PATH; without it only the archive is made).
set -eu

BIN=$1
VERSION=$2
OUT=$3
ROOT=$(cd "$(dirname "$0")/.." && pwd)
APPIMAGETOOL=${APPIMAGETOOL:-$(command -v appimagetool || true)}

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Archive.
NAME=tuxwlink-$VERSION-linux-x86_64
DIR=$WORK/$NAME
mkdir -p "$DIR"
install -m755 "$BIN" "$DIR/tuxwlink"
install -m755 "$ROOT/packaging/install.sh" "$DIR/install.sh"
install -m644 "$ROOT/packaging/50-wch-link.rules" "$ROOT/packaging/io.github.tuxwlink.desktop" \
    "$ROOT/README.md" "$ROOT/LICENSE" "$DIR/"
install -m644 "$ROOT/assets/icons/app-icon.svg" "$DIR/io.github.tuxwlink.svg"
tar -C "$WORK" -czf "$OUT/$NAME.tar.gz" "$NAME"
(cd "$OUT" && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
echo "$OUT/$NAME.tar.gz"

# AppImage.
if [ -z "$APPIMAGETOOL" ]; then
    echo "appimagetool not found: no AppImage"
    exit 0
fi
APP=$WORK/TuxWLink.AppDir
mkdir -p "$APP/usr/bin" "$APP/usr/share/applications" \
    "$APP/usr/share/icons/hicolor/scalable/apps" "$APP/usr/share/tuxwlink"
install -m755 "$BIN" "$APP/usr/bin/tuxwlink"
install -m644 "$ROOT/packaging/io.github.tuxwlink.desktop" "$APP/"
install -m644 "$ROOT/packaging/io.github.tuxwlink.desktop" "$APP/usr/share/applications/"
install -m644 "$ROOT/assets/icons/app-icon.svg" "$APP/io.github.tuxwlink.svg"
install -m644 "$ROOT/assets/icons/app-icon.svg" \
    "$APP/usr/share/icons/hicolor/scalable/apps/io.github.tuxwlink.svg"
install -m644 "$ROOT/packaging/50-wch-link.rules" "$APP/usr/share/tuxwlink/"
ln -s io.github.tuxwlink.svg "$APP/.DirIcon"
cat > "$APP/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/tuxwlink" "$@"
EOF
chmod +x "$APP/AppRun"
IMAGE=TuxWLink-$VERSION-x86_64.AppImage
ARCH=x86_64 "$APPIMAGETOOL" --comp zstd "$APP" "$OUT/$IMAGE"
(cd "$OUT" && sha256sum "$IMAGE" > "$IMAGE.sha256")
echo "$OUT/$IMAGE"
