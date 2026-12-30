#!/bin/bash
# Write a configuration profile for MDM (Intune, Jamf and the like) that fixes settings of "macOS RDP Server" and
# allows it to use the keyboard and mouse. Nothing can allow it to see the screen except someone at the Mac.
# The app's ID is as for make-app.sh: see app-id.sh.
#   [BUNDLE_ID=…] make-profile.sh <team ID of the app's certificate> [<key>=<value> …] > macos-rdp-server.mobileconfig
# Keys: Mode (control, extend, mirror), SignIn (kerberos, password), AllowedUser, OtherNames, DomainController,
# UserName, IdleLimit and SessionLimit (minutes), and with true or false: LockOnDisconnect (with Mode=control), MultipleMonitors, Clipboard, Drives, Printers, Camera, Microphone, SecurityKeys, Touch.
# What isn't named stays the user's choice. It is the same profile at every run, so MDM replaces the one before.
set -euo pipefail
ID="$("$(dirname "$0")/app-id.sh")"
exec python3 -I - "$ID" "$@" <<'P'
import plistlib, re, sys, uuid

app, team, *settings = sys.argv[1:] if len(sys.argv) > 2 else sys.exit("which team ID?")
if not re.fullmatch(r"[A-Z0-9]{10}", team):
    sys.exit(f"{team} is not a team ID, which has 10 letters and digits")
choices = {"Mode": ("control", "extend", "mirror"), "SignIn": ("kerberos", "password")}
texts = ("AllowedUser", "OtherNames", "DomainController", "UserName", "IdleLimit", "SessionLimit")
switches = ("LockOnDisconnect", "MultipleMonitors", "Clipboard", "Drives", "Printers", "Camera", "Microphone", "SecurityKeys", "Touch")
values = {}
for setting in settings:
    key, equals, value = setting.partition("=")
    if not equals or key not in (*choices, *texts, *switches):
        sys.exit(f"{setting} is not a setting")
    if key in choices and value not in choices[key]:
        sys.exit(f"{key} is one of {', '.join(choices[key])}")
    if key in ("IdleLimit", "SessionLimit") and not re.fullmatch(r"[1-9][0-9]{0,3}", value):
        sys.exit(f"{key} is a number of minutes")
    if key in switches:
        if value not in ("true", "false"):
            sys.exit(f"{key} is true or false")
        value = value == "true"
    values[key] = value

def payload(kind, name, **content):
    identifier = f"{app}.profile.{name}"
    return {"PayloadType": kind, "PayloadIdentifier": identifier, "PayloadVersion": 1,
            "PayloadUUID": str(uuid.uuid5(uuid.NAMESPACE_DNS, identifier)).upper(), **content}

# As make-app.sh signs it.
requirement = f'anchor apple generic and identifier "{app}" and certificate leaf[subject.OU] = "{team}"'
allow = [{"Identifier": app, "IdentifierType": "bundleID", "CodeRequirement": requirement, "Authorization": "Allow"}]
ask = [{**allow[0], "Authorization": "AllowStandardUserToSetSystemService"}]
payloads = [
    payload("com.apple.TCC.configuration-profile-policy", "privacy",
            Services={"Accessibility": allow, "PostEvent": allow, "ScreenCapture": ask}),
    payload("com.apple.servicemanagement", "login",
            Rules=[{"RuleType": "TeamIdentifier", "RuleValue": team}]),
]
if values:
    payloads.append(payload(app, "settings", **values))
plistlib.dump(payload("Configuration", "all", PayloadDisplayName="macOS RDP Server", PayloadScope="System",
                      PayloadContent=payloads), sys.stdout.buffer)
P
