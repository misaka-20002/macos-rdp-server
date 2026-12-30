#!/bin/bash
# Prints the App ID to build with. An App ID belongs to one developer team, so everyone who builds the app chooses their
# own, such as com.example.macos-rdp-server. It comes from the first of these that there is:
#   1. BUNDLE_ID
#   2. the file app-id at the top of the repository, which git ignores
#   3. the installed service (server/) or app, so that an update keeps the permissions that macOS gave it
set -euo pipefail
FILE="$(cd "$(dirname "$0")/../.." && pwd)/app-id"
ID="${BUNDLE_ID:-}"
[ -n "$ID" ] || [ ! -f "$FILE" ] || ID="$(tr -d '[:space:]' < "$FILE")"
for APP in "/Library/Application Support/macrdp-main-service/Session Agent.app" "${APP_DIR:-/Applications}/macOS RDP Server.app"; do
    [ -n "$ID" ] || ID="$(plutil -extract CFBundleIdentifier raw "$APP/Contents/Info.plist" 2> /dev/null)" || ID=
done
[ -n "$ID" ] || { echo "choose an App ID of your own first, for example: echo com.example.macos-rdp-server > '$FILE'" >&2; exit 1; }
[[ "$ID" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]] || { echo "not an App ID: $ID" >&2; exit 1; }
echo "$ID"
