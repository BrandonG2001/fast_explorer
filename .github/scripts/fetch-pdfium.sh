#!/usr/bin/env bash
# Download the PDFium library used for PDF previews into vendor/pdfium/,
# verifying its SHA-256 against the pinned value below.
#
# Usage: .github/scripts/fetch-pdfium.sh <win-x64|linux-x64|linux-arm64>
#
# PDFium prebuilt by https://github.com/bblanchon/pdfium-binaries (MIT; PDFium itself
# is BSD-3-Clause). The release must match the PDFium API version that the
# pdfium-render crate targets (its "pdfium_latest" feature: build 8125).
set -euo pipefail

RELEASE="chromium/8125"
case "${1:-}" in
  win-x64)     SHA256="9a964261760cff52570aabf038ab346d3a5034dd8b30d0d5fe8861235d356b8b"; LIB="bin/pdfium.dll" ;;
  linux-x64)   SHA256="e1c3ce6e270cb5e0c20816b379ad9f2c1309972697c505f508de92bf5e7d6659"; LIB="lib/libpdfium.so" ;;
  linux-arm64) SHA256="8b8818f2ec57d1b213d952ca6d7f0ffeca9d0110487d0e20ad83ba918bc92efa"; LIB="lib/libpdfium.so" ;;
  *) echo "usage: $0 <win-x64|linux-x64|linux-arm64>" >&2; exit 2 ;;
esac

DEST="vendor/pdfium"
ARCHIVE="$(mktemp -d)/pdfium.tgz"
curl --fail --silent --show-error --location --retry 3 --output "$ARCHIVE" \
  "https://github.com/bblanchon/pdfium-binaries/releases/download/${RELEASE}/pdfium-$1.tgz"
echo "${SHA256}  ${ARCHIVE}" | sha256sum --check --quiet
rm -rf "$DEST"
mkdir -p "$DEST"
# The library, plus every license: PDFium and the components built into it
# (freetype, libjpeg-turbo, ICU, zlib, ...), all of which must ship with the app.
tar -xzf "$ARCHIVE" -C "$DEST" "$LIB" LICENSE licenses
mv "$DEST/$LIB" "$DEST/"
mv "$DEST/LICENSE" "$DEST/licenses/pdfium-binaries.txt"
rm -rf "$DEST/bin" "$DEST/lib" "$(dirname "$ARCHIVE")"
echo "PDFium ${RELEASE} ($1) installed in ${DEST}"
