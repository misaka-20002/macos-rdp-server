#!/bin/bash
# Build the settings app that make-app.sh puts inside "macOS RDP Server.app", unsigned, and print its path.
#   build.sh <app's bundle ID> <version> <icon .icns>
set -euo pipefail
cd "$(dirname "$0")"
# SwiftUI needs all of Xcode, not only its command line tools.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
OUT="$(cd ../.. && pwd)/target/settings-app"
APP="$OUT/Settings.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
xcrun swiftc -parse-as-library Settings.swift test.swift -o "$OUT/test"
"$OUT/test" default-arguments >&2
xcrun swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos14.0" -parse-as-library \
    App.swift Server.swift Settings.swift SettingsView.swift -o "$APP/Contents/MacOS/Settings"
cp "$3" "$APP/Contents/Resources/AppIcon.icns"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
    <key>CFBundleIdentifier</key><string>$1.settings</string>
    <key>CFBundleExecutable</key><string>Settings</string>
    <key>CFBundleName</key><string>macOS RDP Server</string>
    <key>CFBundleDisplayName</key><string>macOS RDP Server</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$2</string>
    <key>CFBundleVersion</key><string>$2</string>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleLocalizations</key><array><string>en</string><string>zh-Hans</string></array>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSUIElement</key><true/>
</dict></plist>
EOF
echo "$APP"
