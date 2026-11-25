#!/usr/bin/env bash
# Build a Debian package (.deb) from a release build, for the machine's own
# architecture (amd64 or arm64).
#
# Usage: packaging/linux/package-deb.sh <version> [output-dir]
#   Run from the repository root after `cargo build --release` and
#   `.github/scripts/fetch-pdfium.sh`. <version> may carry a leading "v".
#
# Layout: the executable and libpdfium.so live together in /usr/lib/fast-explorer
# (the app loads PDFium from beside its real path), /usr/bin/fast-explorer links to
# the executable, and a desktop entry and icon put it in the application menu.
set -euo pipefail

version="${1#v}"
output="${2:-.}"
if [ -z "$version" ]; then
  echo "usage: $0 <version> [output-dir]" >&2
  exit 2
fi

package=fast-explorer
arch="$(dpkg --print-architecture)"
staging="$(mktemp -d)"
root="$staging/${package}_${version}_${arch}"
trap 'rm -rf "$staging"' EXIT

install -Dm755 target/release/fast_explorer "$root/usr/lib/$package/fast_explorer"
install -Dm644 vendor/pdfium/libpdfium.so "$root/usr/lib/$package/libpdfium.so"
mkdir -p "$root/usr/bin"
ln -s "../lib/$package/fast_explorer" "$root/usr/bin/$package"
install -Dm644 packaging/linux/fast-explorer.desktop \
  "$root/usr/share/applications/$package.desktop"
install -Dm644 assets/icon.png "$root/usr/share/icons/hicolor/256x256/apps/$package.png"

docs="$root/usr/share/doc/$package"
install -Dm644 LICENSE "$docs/copyright"
install -Dm644 README.md "$docs/README.md"
install -Dm644 CHANGELOG.md "$docs/CHANGELOG.md"
# PDFium and every component built into it ship under their own licenses.
cp -r vendor/pdfium/licenses "$docs/licenses-pdfium"
find "$docs/licenses-pdfium" -type f -exec chmod 644 {} +

# The libraries the executable links against (libc, libgcc, ...), as package
# dependencies with minimum versions. dpkg-shlibdeps insists on a debian/control.
mkdir "$staging/debian"
touch "$staging/debian/control"
shlibs="$(cd "$staging" && dpkg-shlibdeps -O -e "$root/usr/lib/$package/fast_explorer" \
  | sed -n 's/^shlibs:Depends=//p')"

# The window system and OpenGL libraries are loaded at run time rather than
# linked, so dpkg-shlibdeps cannot see them; they are named here instead.
mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<EOF
Package: $package
Version: $version
Architecture: $arch
Maintainer: BrandonG2001 <BrandonG2001@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $shlibs, libxkbcommon0, libegl1 | libgl1
Recommends: libwayland-client0, libwayland-cursor0, libwayland-egl1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libxkbcommon-x11-0
Section: utils
Priority: optional
Homepage: https://github.com/BrandonG2001/fast_explorer
Description: Fast, dual-pane file manager inspired by Directory Opus
 Fast Explorer is a keyboard-friendly file manager with two listers, tabs,
 thumbnails, previews (images, PDFs, text), zip browsing, search, batch rename
 and background copy/move with conflict handling.
EOF

mkdir -p "$output"
dpkg-deb --build --root-owner-group "$root" "$output/${package}_${version}_${arch}.deb"
