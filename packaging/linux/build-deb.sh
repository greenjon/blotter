#!/usr/bin/env bash
# Builds a Debian/Ubuntu/Raspberry Pi OS package from a release binary.
#   packaging/linux/build-deb.sh <blotter binary> <output dir>
# Run from the repository root on the distribution the package is for:
# library dependencies are worked out from the binary with dpkg-shlibdeps.
# The version is the tag's (v1.2.3 -> 1.2.3) on a tag build, otherwise the
# workspace version with the commit added.
set -euo pipefail

BIN=${1:?usage: build-deb.sh <blotter binary> <output dir>}
OUT=${2:?usage: build-deb.sh <blotter binary> <output dir>}
ID=io.github.greenjon.blotter

if [[ "${GITHUB_REF_NAME:-}" == v* ]]; then
  VERSION=${GITHUB_REF_NAME#v}
else
  VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)+git$(git rev-parse --short HEAD)"
fi
ARCH=$(dpkg --print-architecture)

ROOT=$(mktemp -d)
WORK=$(mktemp -d)
trap 'rm -rf "$ROOT" "$WORK"' EXIT

install -Dm755 "$BIN" "$ROOT/usr/bin/blotter"
strip "$ROOT/usr/bin/blotter"
install -Dm644 "packaging/linux/$ID.desktop" "$ROOT/usr/share/applications/$ID.desktop"
install -Dm644 "packaging/linux/$ID.svg" "$ROOT/usr/share/icons/hicolor/scalable/apps/$ID.svg"
install -Dm644 README.md "$ROOT/usr/share/doc/blotter/README.md"
{
  echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
  echo "Upstream-Name: Blotter"
  echo "Source: https://github.com/greenjon/blotter"
  echo
  echo "Files: *"
  echo "License: GPL-3.0-or-later"
  echo " On Debian systems the full text is in /usr/share/common-licenses/GPL-3."
} > "$ROOT/usr/share/doc/blotter/copyright"

# Libraries the binary links to.
mkdir -p "$WORK/debian"
printf 'Source: blotter\n\nPackage: blotter\nArchitecture: any\n' > "$WORK/debian/control"
SHLIBS=$(cd "$WORK" && dpkg-shlibdeps -O -e "$ROOT/usr/bin/blotter" | sed -n 's/^shlibs:Depends=//p')
# Loaded at run time rather than linked: GL, windowing, and the GStreamer
# plugins for common video files.
RUNTIME="libegl1, libgl1 | libgles2, libxkbcommon-x11-0, libxcursor1, libxi6, libxrandr2, libwayland-client0, libwayland-egl1, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good"

mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<CONTROL
Package: blotter
Version: $VERSION
Architecture: $ARCH
Maintainer: Blotter <https://github.com/greenjon/blotter/issues>
Section: video
Priority: optional
Homepage: https://github.com/greenjon/blotter
Depends: $SHLIBS, $RUNTIME
Recommends: gstreamer1.0-libav, gstreamer1.0-plugins-bad, pipewire
Installed-Size: $(du -sk "$ROOT/usr" | cut -f1)
Description: Projection mapping for live and unattended shows
 Blotter maps video onto real objects with a projector: shape
 surfaces with corners, meshes and masks, show images, video files or
 live PipeWire sources on them, and switch scenes from the keyboard, MIDI
 or OSC. It resumes the last show by itself after a crash or reboot.
CONTROL

mkdir -p "$OUT"
DEB="$OUT/blotter_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$DEB"
echo "$DEB"
