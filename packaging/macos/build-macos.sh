#!/bin/sh
# Packs ToneStrand into dist/ToneStrand.app and dist/ToneStrand-<version>-macos.zip.
#   - builds a universal binary (Apple silicon + Intel) unless --native is given (this Mac's architecture only)
#   - Info.plist carries the local-network text and the Box's Bonjour service, which macOS 15 and later need before
#     an app may find or reach a ToneStrand Box on the Wi-Fi
#   - signed ad hoc (codesign -s -), enough to run on the Mac that built it; another Mac needs a Developer ID
#     signature and notarisation, or a right-click > Open the first time
# Usage: packaging/macos/build-macos.sh [--native] [version]   (the version defaults to Cargo.toml's)
set -eu
cd "$(dirname "$0")/../.."
NATIVE=0
if [ "${1:-}" = --native ]; then NATIVE=1; shift; fi
VERSION=${1:-$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)}
PK=packaging/macos
OUT=dist
APP="$OUT/ToneStrand.app"

if [ "$NATIVE" = 1 ]; then
    cargo build --release
    BIN=target/release/tonestrand
else
    rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
    cargo build --release --target aarch64-apple-darwin
    cargo build --release --target x86_64-apple-darwin
    mkdir -p target/universal
    lipo -create -output target/universal/tonestrand \
        target/aarch64-apple-darwin/release/tonestrand target/x86_64-apple-darwin/release/tonestrand
    BIN=target/universal/tonestrand
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 0755 "$BIN" "$APP/Contents/MacOS/tonestrand"
# A CFBundleVersion is numbers and dots only: 1.0.0-beta.27 becomes 1.0.0
sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUILD@/${VERSION%%-*}/g" "$PK/Info.plist" > "$APP/Contents/Info.plist"

# The icon, from the 2048-pixel square picture
ICONSET=$(mktemp -d)/ToneStrand.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -s format png -z $s $s assets/logos/AppIcon.jpg --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    d=$((s * 2))
    sips -s format png -z $d $d assets/logos/AppIcon.jpg --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns -o "$APP/Contents/Resources/ToneStrand.icns" "$ICONSET"
rm -rf "$(dirname "$ICONSET")"

codesign --force --deep -s - "$APP"
codesign --verify --strict "$APP"

ZIP="$OUT/ToneStrand-$VERSION-macos.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
echo "$APP"
echo "$ZIP"
