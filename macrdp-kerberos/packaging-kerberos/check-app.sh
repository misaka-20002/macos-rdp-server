#!/bin/bash
# Try a built app without permissions, a session or a certificate: its programs start, the settings window
# draws, and the helper for the black screens answers. Pictures of the settings window go to a folder.
#   check-app.sh <app> <folder>
set -euo pipefail
APP="$1"
mkdir -p "$2"
codesign --verify --deep --strict "$APP"
"$APP/Contents/MacOS/macrdp" --version
SETTINGS="$APP/Contents/Helpers/Settings.app/Contents/MacOS/Settings"
"$SETTINGS" --render "$2/kerberos.png"
"$SETTINGS" --render "$2/password.png" --password
# As the server does: NOTE, SHOW without the session's display 0xFFFFFFFF, HIDE; then end of file ends the helper.
python3 - "$APP/Contents/Resources/macrdpshield" <<'P'
import socket, struct, subprocess, sys
ours, theirs = socket.socketpair()
ours.settimeout(20)
helper = subprocess.Popen([sys.argv[1]], stdin=theirs.fileno())
theirs.close()
def ask(frame):
    ours.sendall(frame)
    status, count = struct.unpack(">BH", ours.recv(3, socket.MSG_WAITALL))
    assert status == 0, status
    return count
assert ask(bytes([4, 2])) == 0
screens = ask(struct.pack(">BHI", 1, 1, 0xFFFFFFFF))
assert ask(struct.pack(">BHI", 1, 1, 0xFFFFFFFF)) == screens
assert ask(bytes([4, 3])) == screens
assert ask(bytes([3])) == 0
ours.close()
assert helper.wait(10) == 0
print("shield helper: ok,", screens, "screen(s) covered")
P
