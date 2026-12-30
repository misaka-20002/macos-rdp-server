#!/bin/bash
# What GitHub's Linux machine can't check, on your own Mac: the tests, then the whole app as release.sh makes it but
# without a certificate. Installs nothing. The Mac's screens go black for a moment while the helper for that is tried.
set -euo pipefail
cd "$(dirname "$0")/.."
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
cargo test --locked --bin macrdp
# It isn't installed, so any App ID will do.
BUNDLE_ID="${BUNDLE_ID:-com.example.macos-rdp-server}" NOTARIZE=0 CODESIGN_IDENTITY=- packaging-kerberos/release.sh
packaging-kerberos/check-app.sh "target/macOS RDP Server.app" target/pictures
