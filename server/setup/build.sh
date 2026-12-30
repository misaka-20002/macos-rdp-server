#!/bin/bash
# Builds the setup window, unsigned.
#   build.sh <app> <bundle ID>
set -euo pipefail
cd "$(dirname "$0")"
# SwiftUI needs all of Xcode, not only its command line tools.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
mkdir -p "$1/Contents/MacOS" "$1/Contents/Resources"
xcrun swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos14.0" -parse-as-library \
    App.swift Computer.swift Drivers.swift Service.swift SetupView.swift -o "$1/Contents/MacOS/Setup"
cat > "$1/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$2</string>
<key>CFBundleExecutable</key><string>Setup</string>
<key>CFBundleName</key><string>macOS RDP Setup</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleLocalizations</key><array><string>en</string><string>zh-Hans</string></array>
<key>LSMinimumSystemVersion</key><string>14.0</string>
</dict></plist>
PLIST
