#!/bin/bash
# Build "macOS RDP Server Passkeys.app" into target/passkeys, signed for this Mac by Xcode's account.
# Xcode registers the two App IDs and this Mac in the developer account when needed.
#   TEAM=<Apple team ID> packaging-kerberos/passkey-provider/build.sh      (TEAM= empty: compile only, unsigned)
set -euo pipefail
cd "$(dirname "$0")"
OUT="$(cd ../.. && pwd)/target/passkeys"
SIGN=(CODE_SIGNING_ALLOWED=NO)
[ -z "${TEAM:-}" ] || SIGN=(DEVELOPMENT_TEAM="$TEAM" -allowProvisioningUpdates -allowProvisioningDeviceRegistration)
DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}" xcodebuild -quiet \
    -project Passkeys.xcodeproj -target Passkeys -configuration Release SYMROOT="$OUT" OBJROOT="$OUT/obj" "${SIGN[@]}" build
echo "$OUT/Release/macOS RDP Server Passkeys.app"
