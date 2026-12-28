#!/bin/bash
# Build the passkey provider that make-app.sh puts inside "macOS RDP Server.app", and print the path of a stub app
# that holds it. macOS lists the provider only if the app itself has the AutoFill entitlement too, which needs a
# provisioning profile: make-app.sh takes both from the stub.
# Xcode registers the two App IDs and this Mac in the developer account when needed.
#   build.sh <Apple team ID> <app's bundle ID> <version>
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(cd ../.. && pwd)/target/passkeys"
DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}" xcodebuild -quiet \
    -project PasskeyProvider.xcodeproj -scheme AppStub -configuration Release -destination "platform=macOS,arch=$(uname -m)" -derivedDataPath "$OUT/dd" \
    -allowProvisioningUpdates -allowProvisioningDeviceRegistration \
    SYMROOT="$OUT" OBJROOT="$OUT/obj" DEVELOPMENT_TEAM="$1" APP_ID="$2" \
    MARKETING_VERSION="$3" CURRENT_PROJECT_VERSION="$3" build >&2
echo "$OUT/Release/AppStub.app"
