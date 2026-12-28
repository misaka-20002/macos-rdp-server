#!/bin/bash
# Build the passkey provider that make-app.sh puts inside "macOS RDP Server.app", and print its path.
# Xcode registers its App ID and this Mac in the developer account when needed.
#   build.sh <Apple team ID> <app's bundle ID> <version>
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(cd ../.. && pwd)/target/passkeys"
DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}" xcodebuild -quiet \
    -project PasskeyProvider.xcodeproj -scheme PasskeyProvider -configuration Release -destination "platform=macOS,arch=$(uname -m)" -derivedDataPath "$OUT/dd" \
    -allowProvisioningUpdates -allowProvisioningDeviceRegistration \
    SYMROOT="$OUT" OBJROOT="$OUT/obj" DEVELOPMENT_TEAM="$1" PRODUCT_BUNDLE_IDENTIFIER="$2.passkeys" \
    MARKETING_VERSION="$3" CURRENT_PROJECT_VERSION="$3" build >&2
echo "$OUT/Release/PasskeyProvider.appex"
