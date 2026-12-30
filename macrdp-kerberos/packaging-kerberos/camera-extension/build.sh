#!/bin/bash
# Build the camera extension that make-app.sh puts inside "macOS RDP Server.app", and print its path. It is
# macrdp's (gui/Sources/macrdpcamera), signed for a Mac registered in the developer account like the driver is.
# Xcode registers its App ID when needed.
#   build.sh <Apple team ID> <app's bundle ID>
# With SELFSIGNED as the team, it stays unsigned and needs no developer account: the caller signs it.
set -euo pipefail
cd "$(dirname "$0")"
SIGNING=(-allowProvisioningUpdates -allowProvisioningDeviceRegistration)
[ "$1" != SELFSIGNED ] || SIGNING=(CODE_SIGNING_ALLOWED=NO)
OUT="$(cd ../.. && pwd)/target/camera-extension"
# macOS replaces an installed extension when its version differs, which can need a restart, so the version changes
# only with the sources.
SUM="$(cat ../../gui/Sources/macrdpcamera/*.swift Info.plist Camera.entitlements | cksum | awk '{printf "%08d", $1 % 100000000}')"
VERSION="$((10#${SUM:0:4} + 1)).$((10#${SUM:4:2})).$((10#${SUM:6:2}))"
DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}" xcodebuild -quiet \
    -project CameraExtension.xcodeproj -target CameraExtension -configuration Release \
    "${SIGNING[@]}" \
    SYMROOT="$OUT" OBJROOT="$OUT/obj" DEVELOPMENT_TEAM="$1" APP_ID="$2" \
    MARKETING_VERSION="$VERSION" CURRENT_PROJECT_VERSION="$VERSION" build >&2
echo "$OUT/Release/$2.camera.systemextension"
