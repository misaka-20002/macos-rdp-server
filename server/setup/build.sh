#!/bin/bash
# Builds one of the two apps, unsigned.
#   build.sh console|person <app> <bundle ID>
set -euo pipefail
cd "$(dirname "$0")"
# SwiftUI needs all of Xcode, not only its command line tools.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
case "$1" in
    console) sources=(Console.swift ConsoleView.swift Administrator.swift Computer.swift Certificate.swift Local.swift Service.swift) program=Console ;;
    person) sources=(Person.swift) program=RDP ;;
    *) sed -n '3s/^# //p' "$0" >&2; exit 2 ;;
esac
mkdir -p "$2/Contents/MacOS" "$2/Contents/Resources"
xcrun swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos14.0" -parse-as-library \
    Shared.swift Drivers.swift "${sources[@]}" -o "$2/Contents/MacOS/$program"
../../macrdp-kerberos/packaging/make-icns.sh "icons/$1.png" "$2/Contents/Resources/AppIcon.icns" > /dev/null
name="${2##*/}"
cat > "$2/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$3</string>
<key>CFBundleExecutable</key><string>$program</string>
<key>CFBundleName</key><string>${name%.app}</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleLocalizations</key><array><string>en</string><string>zh-Hans</string></array>
<key>LSMinimumSystemVersion</key><string>14.0</string>
</dict></plist>
PLIST
