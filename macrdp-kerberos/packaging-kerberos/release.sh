#!/bin/bash
# Build what people download: a signed and notarized "macOS RDP Server.app" in a disk image, its SHA-256 and
# a Homebrew cask, all in target/release-files. For Macs like the one it runs on (Apple silicon or Intel).
# It has no passkey provider, security key, camera or microphone (see make-app.sh).
#   NOTARY_PROFILE=<profile> [CODESIGN_IDENTITY="Developer ID Application: …"] [SKIP_BUILD=1] packaging-kerberos/release.sh
# Make the profile once: xcrun notarytool store-credentials <profile>
# NOTARIZE=0 CODESIGN_IDENTITY=- tries it without a certificate; other Macs refuse the result.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export CODESIGN_IDENTITY="${CODESIGN_IDENTITY:-$(security find-identity -v -p codesigning |
    awk '/Developer ID Application/ {print $2; exit}')}" NOTARIZE="${NOTARIZE:-1}"
[ -n "$CODESIGN_IDENTITY" ] || { echo "no Developer ID Application certificate" >&2; exit 1; }
[ "$NOTARIZE" = 0 ] || : "${NOTARY_PROFILE:?}"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | cut -d'"' -f2)"
ARCH="$(uname -m)"
OUT="$ROOT/target/release-files"
NAME="macos-rdp-server-$VERSION-$ARCH.dmg"
ID="$("$ROOT/packaging-kerberos/app-id.sh")"
export BUNDLE_ID="$ID"

RELEASE=1 PASSKEYS=0 STAGE_ONLY=1 "$ROOT/packaging-kerberos/make-app.sh"
APP="$ROOT/target/macOS RDP Server.app"
[ "$NOTARIZE" = 0 ] || "$ROOT/packaging/notarize.sh" "$APP"
rm -rf "$OUT"
OUT_DIR="$OUT" DMG_NAME="$NAME" VOL_NAME="macOS RDP Server" "$ROOT/packaging/make-dmg.sh" "$APP"
( cd "$OUT" && shasum -a 256 "$NAME" > "$NAME.sha256" )

CPU=arm64; [ "$ARCH" = arm64 ] || CPU=x86_64
cat > "$OUT/macos-rdp-server.rb" <<EOF
cask "macos-rdp-server" do
  version "$VERSION"
  sha256 "$(cut -d' ' -f1 "$OUT/$NAME.sha256")"

  url "https://github.com/misaka-20002/macos-rdp-server/releases/download/v#{version}/macos-rdp-server-#{version}-$ARCH.dmg"
  name "macOS RDP Server"
  desc "RDP server"
  homepage "https://github.com/misaka-20002/macos-rdp-server"

  depends_on arch: :$CPU
  depends_on macos: ">= :sonoma"

  app "macOS RDP Server.app"

  uninstall quit: "$ID"

  zap trash: "~/Library/Application Support/macOS RDP Server"
end
EOF
ls -l "$OUT"
