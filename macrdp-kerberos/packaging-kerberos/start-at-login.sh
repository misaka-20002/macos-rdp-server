#!/bin/bash
# Start "macOS RDP Server" at every login, with the settings in start.sh. Takes effect at the next login and
# leaves a running server alone. `start-at-login.sh off` undoes it.
# A copy of start.sh is run, because macOS keeps login items out of folders like Downloads.
set -euo pipefail
ID=io.github.misaka-20002.macos-rdp-server.login
PLIST="$HOME/Library/LaunchAgents/$ID.plist"
D="$HOME/Library/Application Support/macOS RDP Server"
if [ "${1:-on}" = off ]; then
    rm -f "$PLIST" "$D/start.sh"
    echo "macOS RDP Server no longer starts at login"
    exit 0
fi
mkdir -p "$D" "$HOME/Library/LaunchAgents"
install -m 755 "$(dirname "$0")/start.sh" "$D/start.sh"
cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>$ID</string>
    <key>ProgramArguments</key>
    <array><string>/bin/bash</string><string>$D/start.sh</string></array>
    <key>EnvironmentVariables</key><dict><key>WAIT</key><string>300</string></dict>
    <key>RunAtLoad</key><true/>
    <key>LimitLoadToSessionType</key><string>Aqua</string>
    <key>StandardErrorPath</key><string>$HOME/Library/Logs/macrdp-login.log</string>
    <key>StandardOutPath</key><string>$HOME/Library/Logs/macrdp-login.log</string>
</dict>
</plist>
EOF
plutil -lint -s "$PLIST"
echo "macOS RDP Server starts at the next login"
