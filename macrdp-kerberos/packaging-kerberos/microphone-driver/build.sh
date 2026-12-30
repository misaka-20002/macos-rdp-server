#!/bin/bash
# Build the driver of the microphone and the speaker that make-app.sh puts inside "macOS RDP Server.app", and print its path.
# Xcode registers its App ID in the developer account when needed. The entitlements are the development ones,
# which Apple grants to every paid account, so the driver only runs on Macs registered in that account.
#   build.sh <Apple team ID> <app's bundle ID>
# With SELFSIGNED as the team, it stays unsigned and needs no developer account: the caller signs it.
set -euo pipefail
cd "$(dirname "$0")"
SIGNING=(-allowProvisioningUpdates -allowProvisioningDeviceRegistration)
[ "$1" != SELFSIGNED ] || SIGNING=(CODE_SIGNING_ALLOWED=NO)
OUT="$(cd ../.. && pwd)/target/microphone-driver"
# macOS replaces an installed driver when its version differs, which can need a restart, so the version changes
# only with the sources. Drivers allow at most 4, 2 and 2 digits.
SUM="$(cat ./*.iig ./*.cpp ./*.h Info.plist Driver.entitlements | cksum | awk '{printf "%08d", $1 % 100000000}')"
VERSION="$((10#${SUM:0:4} + 1)).$((10#${SUM:4:2})).$((10#${SUM:6:2}))"
mkdir -p "$OUT"
clang++ -std=c++20 test/feed_test.cpp -o "$OUT/feed_test"
"$OUT/feed_test" >&2
clang++ -std=c++20 test/speaker_test.cpp -o "$OUT/speaker_test"
"$OUT/speaker_test" >&2
DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}" xcodebuild -quiet \
    -project MicrophoneDriver.xcodeproj -target MicrophoneDriver -configuration Release \
    "${SIGNING[@]}" \
    SYMROOT="$OUT" OBJROOT="$OUT/obj" DEVELOPMENT_TEAM="$1" APP_ID="$2" \
    MARKETING_VERSION="$VERSION" CURRENT_PROJECT_VERSION="$VERSION" build >&2
echo "$OUT/Release-driverkit/$2.microphone.dext"
