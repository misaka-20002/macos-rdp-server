#!/bin/bash
# Build a signed (+ optionally notarized) distribution DMG containing the given
# .app bundle(s) plus an /Applications drop-link for drag-to-install.
#
# The apps SHOULD already be signed + notarized + stapled, as server/trial.sh
# does. This wraps them, signs the DMG, and notarizes + staples the DMG itself
# so the download passes Gatekeeper offline.
#
# Usage:
#   packaging/make-dmg.sh App.app ...
#
# Env:
#   OUT_DIR=<dir>                    output dir.
#   DMG_NAME=<name.dmg>              output filename.
#   VOL_NAME=<name>                  mounted volume name.
#   CODESIGN_IDENTITY="-"            "-" = ad-hoc (won't pass Gatekeeper); or a
#                                    "Developer ID Application: …" identity.
#   NOTARIZE=1 + NOTARY_PROFILE=<p>  notarize + staple the DMG.
set -euo pipefail

PKG_DIR="$(cd "$(dirname "$0")" && pwd)"
IDENTITY="${CODESIGN_IDENTITY:--}"
: "${OUT_DIR:?}" "${DMG_NAME:?}" "${VOL_NAME:?}"

apps=("$@")
[ ${#apps[@]} -gt 0 ] || { echo "no .app bundles given" >&2; exit 1; }
for a in "${apps[@]}"; do [ -d "$a" ] || { echo "not a bundle: $a" >&2; exit 1; }; done

DMG="$OUT_DIR/$DMG_NAME"
mkdir -p "$OUT_DIR"

echo "==> $DMG_NAME (identity: $IDENTITY) including:"
for a in "${apps[@]}"; do echo "      - $(basename "$a")"; done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/dmg"
mkdir -p "$STAGE"
for a in "${apps[@]}"; do cp -R "$a" "$STAGE/"; done
ln -s /Applications "$STAGE/Applications"   # drag-to-install target

rm -f "$DMG"
# Build a read-write DMG, lay out the icons in Finder (best-effort — needs the
# build process to have Finder automation permission; falls back to an unstyled
# but functional layout if that's denied), then convert to compressed read-only.
RW="$WORK/rw.dmg"
echo "==> hdiutil create (rw)"
hdiutil create -volname "$VOL_NAME" -srcfolder "$STAGE" -ov -format UDRW "$RW" >/dev/null
MOUNT="$(hdiutil attach "$RW" -nobrowse -noverify -noautoopen 2>/dev/null | grep -o '/Volumes/.*' | head -1 || true)"
if [ -n "$MOUNT" ]; then
    echo "==> styling DMG window (best-effort)"
    osascript >/dev/null 2>&1 <<OSA || echo "   (Finder styling skipped — automation not permitted)"
tell application "Finder"
  tell disk "$VOL_NAME"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 120, 800, 520}
    set theViewOptions to the icon view options of container window
    set arrangement of theViewOptions to not arranged
    set icon size of theViewOptions to 96
    set position of item "Applications" of container window to {450, 230}
    update without registering applications
    delay 1
    close
  end tell
end tell
OSA
    sync
    hdiutil detach "$MOUNT" >/dev/null 2>&1 || hdiutil detach "$MOUNT" -force >/dev/null 2>&1 || true
fi
echo "==> hdiutil convert (compressed)"
hdiutil convert "$RW" -format UDZO -o "$DMG" >/dev/null

if [ "$IDENTITY" != "-" ]; then
    echo "==> codesign DMG (secure timestamp)"
    codesign --force --timestamp -s "$IDENTITY" "$DMG"
    codesign --verify --strict "$DMG"
fi

if [ "${NOTARIZE:-0}" = "1" ]; then
    [ "$IDENTITY" != "-" ] || { echo "NOTARIZE=1 needs a real CODESIGN_IDENTITY (not ad-hoc)" >&2; exit 1; }
    "$PKG_DIR/notarize.sh" "$DMG"
fi

echo
echo "DMG ready: $DMG"
ls -lh "$DMG" | awk '{print "    size: "$5}'
